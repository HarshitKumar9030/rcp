//! Foreground runtime: newline-delimited JSON-RPC 2.0 over a private Unix socket.

use crate::error::{code, RpcError};
use crate::sink::{MockPier, Sink};
use crate::store::{Role, Store};
use crate::time::Clock;
use crate::PROTOCOL_VERSION;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;

pub struct Config {
    pub home: PathBuf,
    pub socket: PathBuf,
    pub clock: Clock,
    pub mock_pier_dir: Option<PathBuf>,
    /// Test hook: exit right after committing (before replying to) this method.
    pub crash_after_commit: Option<String>,
    pub verbose: bool,
}

/// Read or create the 0600 user token that grants the `user` role.
pub fn ensure_user_token(home: &Path) -> std::io::Result<String> {
    let p = home.join("user.token");
    match fs::read_to_string(&p) {
        Ok(t) => Ok(t.trim().to_string()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let t = crate::ids::new_secret();
            let mut f = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&p)?;
            f.write_all(t.as_bytes())?;
            f.sync_all()?;
            Ok(t)
        }
        Err(e) => Err(e),
    }
}

fn peer_uid(s: &UnixStream) -> Option<u32> {
    #[cfg(any(target_os = "macos", target_os = "freebsd", target_os = "openbsd", target_os = "netbsd"))]
    {
        let mut uid: libc::uid_t = 0;
        let mut gid: libc::gid_t = 0;
        // SAFETY: valid fd and out-pointers.
        let rc = unsafe { libc::getpeereid(s.as_raw_fd(), &mut uid, &mut gid) };
        if rc == 0 { Some(uid) } else { None }
    }
    #[cfg(target_os = "linux")]
    {
        let mut cred: libc::ucred = unsafe { std::mem::zeroed() };
        let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        // SAFETY: valid fd and correctly sized out-buffer.
        let rc = unsafe {
            libc::getsockopt(s.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PEERCRED, &mut cred as *mut _ as *mut libc::c_void, &mut len)
        };
        if rc == 0 { Some(cred.uid) } else { None }
    }
}

fn ct_eq(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

struct Shared {
    store: Mutex<Store>,
    sending: Mutex<HashSet<String>>,
    user_token: String,
    crash_after_commit: Option<String>,
    verbose: bool,
}

pub fn run(cfg: Config) -> std::io::Result<()> {
    // SAFETY: umask is process-wide and only tightens permissions.
    unsafe { libc::umask(0o077) };
    fs::create_dir_all(&cfg.home)?;
    fs::set_permissions(&cfg.home, fs::Permissions::from_mode(0o700))?;

    // Single instance per home.
    let lock = OpenOptions::new().create(true).truncate(false).write(true).mode(0o600).open(cfg.home.join("rcpd.lock"))?;
    // SAFETY: valid fd.
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err(std::io::Error::other(format!("another rcpd is already running for {}", cfg.home.display())));
    }

    let user_token = ensure_user_token(&cfg.home)?;
    // The mock (tests) when asked for; otherwise the real Pier sink, which stays absent until
    // the user signs in with `rcp pier login` and delivers only projects with sync on.
    let sink = match &cfg.mock_pier_dir {
        Some(d) => Sink::Mock(MockPier::new(d.clone())?),
        None => Sink::Pier { home: cfg.home.clone() },
    };
    let sink_kind = sink.kind();
    let store = Store::open(&cfg.home.join("rcp.db"), cfg.clock.clone(), Some(sink))
        .map_err(|e| std::io::Error::other(e.to_string()))?;

    if cfg.socket.exists() {
        fs::remove_file(&cfg.socket)?; // we hold the lock, so it is stale
    }
    let listener = UnixListener::bind(&cfg.socket)?;
    fs::set_permissions(&cfg.socket, fs::Permissions::from_mode(0o600))?;

    let shared = Arc::new(Shared {
        store: Mutex::new(store),
        sending: Mutex::default(),
        user_token,
        crash_after_commit: cfg.crash_after_commit,
        verbose: cfg.verbose,
    });
    eprintln!(
        "rcpd {} ready: protocol {PROTOCOL_VERSION}, socket {}, db {}, pier sink {}",
        env!("CARGO_PKG_VERSION"),
        cfg.socket.display(),
        cfg.home.join("rcp.db").display(),
        if sink_kind == "absent" { "absent (run `rcp pier login`)" } else { sink_kind }
    );
    let me = unsafe { libc::geteuid() };
    for conn in listener.incoming() {
        let Ok(stream) = conn else { continue };
        if peer_uid(&stream) != Some(me) {
            eprintln!("rcpd: rejected connection from another user");
            continue;
        }
        let shared = shared.clone();
        std::thread::spawn(move || {
            if let Err(e) = serve(stream, &shared) {
                if shared.verbose {
                    eprintln!("rcpd: connection ended: {e}");
                }
            }
        });
    }
    drop(lock);
    Ok(())
}

fn serve(stream: UnixStream, sh: &Shared) -> std::io::Result<()> {
    let mut writer = stream.try_clone()?;
    let mut reader = BufReader::new(stream);
    let mut role = Role::Bridge;
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            return Ok(());
        }
        if line.trim().is_empty() {
            continue;
        }
        let started = Instant::now();
        let (id, method, result) = match serde_json::from_str::<Value>(&line) {
            Err(e) => (Value::Null, String::new(), Err(RpcError::new(code::PARSE, e.to_string()))),
            Ok(req) => {
                let id = req.get("id").cloned();
                let method = req.get("method").and_then(Value::as_str).map(str::to_string);
                let res = match (&method, req.get("jsonrpc").and_then(Value::as_str)) {
                    (Some(m), Some("2.0")) => {
                        let params = req.get("params").cloned().unwrap_or(Value::Null);
                        if m == "rcp/hello" {
                            hello(params, sh, &mut role)
                        } else if m == "sync/flush" || m == "sync/pull" {
                            network(m, params, sh)
                        } else {
                            sh.store.lock().unwrap_or_else(|p| p.into_inner()).handle(m, params, role)
                        }
                    }
                    _ => Err(RpcError::new(code::INVALID_REQUEST, "expected a JSON-RPC 2.0 request object")),
                };
                match id {
                    None => continue, // notification: no reply
                    Some(id) => (id, method.unwrap_or_default(), res),
                }
            }
        };
        if result.is_ok() && sh.crash_after_commit.as_deref() == Some(method.as_str()) {
            eprintln!("rcpd: test crash after committing {method}, before acknowledging");
            std::process::exit(86);
        }
        if sh.verbose {
            eprintln!("rcpd: {method} {:?} {}", started.elapsed(), if result.is_ok() { "ok" } else { "err" });
        }
        let resp = match result {
            Ok(v) => json!({"jsonrpc": "2.0", "id": id, "result": v}),
            Err(e) => json!({"jsonrpc": "2.0", "id": id, "error": e.to_json()}),
        };
        let mut out = serde_json::to_vec(&resp).unwrap_or_default();
        out.push(b'\n');
        writer.write_all(&out)?;
    }
}

/// Flush and pull reach the network, so the store is unlocked while they wait: plan under
/// the lock, talk to the sink without it, then record under the lock again.
fn network(method: &str, params: Value, sh: &Shared) -> Result<Value, RpcError> {
    let lock = || sh.store.lock().unwrap_or_else(|p| p.into_inner());
    if method == "sync/flush" {
        // Reserve checkpoint IDs while planning, including when a global
        // flush overlaps a project flush. No locks are held during HTTP.
        let (sink, items) = {
            let db = lock();
            let Some((sink, mut items)) = db.flush_plan(params)? else { return Ok(Store::no_sink()) };
            let mut busy = sh.sending.lock().unwrap_or_else(|p| p.into_inner());
            items.retain(|(id, _, _)| busy.insert(id.clone()));
            (sink, items)
        };
        let results = Store::deliver_all(&sink, items);
        let mut db = lock();
        let mut busy = sh.sending.lock().unwrap_or_else(|p| p.into_inner());
        for (id, _) in &results {
            busy.remove(id);
        }
        db.flush_record(sink.kind(), results)
    } else {
        let plan = lock().pull_plan(params)?;
        let Some((sink, pid, target)) = plan else {
            return Ok(json!({"pulled": false, "reason": "sync is off for this project, or no sink is configured"}));
        };
        let res = sink.pull(&target);
        lock().pull_record(&pid, res)
    }
}

fn hello(params: Value, sh: &Shared, role: &mut Role) -> Result<Value, RpcError> {
    let version = params.get("version").and_then(Value::as_str).unwrap_or(PROTOCOL_VERSION);
    if version != PROTOCOL_VERSION {
        return Err(RpcError::new(code::UNSUPPORTED_VERSION, format!("unsupported protocol version {version}"))
            .with_data(json!({"supported_versions": [PROTOCOL_VERSION]})));
    }
    match params.get("role").and_then(Value::as_str).unwrap_or("bridge") {
        "bridge" => *role = Role::Bridge,
        "user" => {
            let t = params.get("user_token").and_then(Value::as_str).unwrap_or("");
            if !ct_eq(t, &sh.user_token) {
                return Err(RpcError::forbidden("invalid user token"));
            }
            *role = Role::User;
        }
        r => return Err(RpcError::invalid_params(format!("unknown role {r:?}"))),
    }
    Ok(json!({"version": PROTOCOL_VERSION, "role": if *role == Role::User { "user" } else { "bridge" }}))
}
