//! Blocking JSON-RPC client over the runtime's Unix socket.

use crate::error::RpcError;
use serde_json::{json, Value};
use std::fmt;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// `$RCP_HOME`, else `~/.rcp`.
pub fn default_home() -> PathBuf {
    if let Some(h) = std::env::var_os("RCP_HOME") {
        return PathBuf::from(h);
    }
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
    home.join(".rcp")
}

/// `$RCP_SOCKET`, else `<home>/rcp.sock`.
pub fn socket_path(home: &Path) -> PathBuf {
    std::env::var_os("RCP_SOCKET").map(PathBuf::from).unwrap_or_else(|| home.join("rcp.sock"))
}

#[derive(Debug)]
pub enum ClientError {
    Io(std::io::Error),
    Rpc(RpcError),
    Protocol(String),
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ClientError::Io(e) => write!(f, "rcp runtime unreachable: {e}"),
            ClientError::Rpc(e) => write!(f, "{e}"),
            ClientError::Protocol(m) => write!(f, "protocol error: {m}"),
        }
    }
}

impl std::error::Error for ClientError {}

impl From<std::io::Error> for ClientError {
    fn from(e: std::io::Error) -> Self {
        ClientError::Io(e)
    }
}

impl ClientError {
    pub fn rpc(&self) -> Option<&RpcError> {
        match self {
            ClientError::Rpc(e) => Some(e),
            _ => None,
        }
    }
}

pub struct Client {
    reader: BufReader<UnixStream>,
    writer: UnixStream,
    next_id: u64,
    line: String,
}

impl Client {
    pub fn connect(socket: &Path, timeout: Duration) -> Result<Self, ClientError> {
        let s = UnixStream::connect(socket)?;
        s.set_read_timeout(Some(timeout))?;
        s.set_write_timeout(Some(timeout))?;
        let writer = s.try_clone()?;
        Ok(Client { reader: BufReader::new(s), writer, next_id: 1, line: String::new() })
    }

    /// Connect and announce this client (`rcp/hello`). `user_token` selects the user role.
    pub fn open(socket: &Path, name: &str, user_token: Option<&str>, timeout: Duration) -> Result<Self, ClientError> {
        let mut c = Self::connect(socket, timeout)?;
        let mut p = json!({"version": crate::PROTOCOL_VERSION, "client": {"name": name, "version": env!("CARGO_PKG_VERSION")}});
        if let Some(t) = user_token {
            p["role"] = json!("user");
            p["user_token"] = json!(t);
        }
        c.call("rcp/hello", p)?;
        Ok(c)
    }

    pub fn call(&mut self, method: &str, params: Value) -> Result<Value, ClientError> {
        let id = self.next_id;
        self.next_id += 1;
        let mut req = serde_json::to_vec(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
            .map_err(|e| ClientError::Protocol(e.to_string()))?;
        req.push(b'\n');
        self.writer.write_all(&req)?;
        self.line.clear();
        let n = self.reader.read_line(&mut self.line)?;
        if n == 0 {
            return Err(ClientError::Io(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "runtime closed the connection before replying",
            )));
        }
        let v: Value = serde_json::from_str(&self.line).map_err(|e| ClientError::Protocol(e.to_string()))?;
        if v.get("id").and_then(Value::as_u64) != Some(id) {
            return Err(ClientError::Protocol(format!("response id mismatch: {v}")));
        }
        if let Some(e) = v.get("error") {
            return Err(ClientError::Rpc(RpcError::from_json(e)));
        }
        Ok(v.get("result").cloned().unwrap_or(Value::Null))
    }
}
