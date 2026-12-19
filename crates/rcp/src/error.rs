use serde_json::{json, Value};
use std::fmt;

/// JSON-RPC error codes. Standard codes plus the RCP range documented in SPEC.md.
pub mod code {
    pub const PARSE: i64 = -32700;
    pub const INVALID_REQUEST: i64 = -32600;
    pub const METHOD_NOT_FOUND: i64 = -32601;
    pub const INVALID_PARAMS: i64 = -32602;
    pub const INTERNAL: i64 = -32603;
    pub const NOT_FOUND: i64 = -32001;
    pub const CONFLICT: i64 = -32002;
    pub const FORBIDDEN: i64 = -32003;
    pub const REVOKED: i64 = -32004;
    pub const UNBOUND: i64 = -32005;
    pub const IDEMPOTENCY_MISMATCH: i64 = -32006;
    pub const LINEAGE_UNKNOWN: i64 = -32007;
    pub const UNSUPPORTED_VERSION: i64 = -32010;
}

#[derive(Debug, Clone, PartialEq)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
    pub data: Option<Value>,
}

impl RpcError {
    pub fn new(code: i64, message: impl Into<String>) -> Self {
        RpcError { code, message: message.into(), data: None }
    }
    pub fn with_data(mut self, data: Value) -> Self {
        self.data = Some(data);
        self
    }
    pub fn kind(&self) -> &'static str {
        match self.code {
            code::PARSE => "parse_error",
            code::INVALID_REQUEST => "invalid_request",
            code::METHOD_NOT_FOUND => "method_not_found",
            code::INVALID_PARAMS => "invalid_params",
            code::NOT_FOUND => "not_found",
            code::CONFLICT => "conflict",
            code::FORBIDDEN => "forbidden",
            code::REVOKED => "revoked",
            code::UNBOUND => "unbound",
            code::IDEMPOTENCY_MISMATCH => "idempotency_mismatch",
            code::LINEAGE_UNKNOWN => "lineage_unknown",
            code::UNSUPPORTED_VERSION => "unsupported_version",
            _ => "internal",
        }
    }
    pub fn invalid_params(m: impl Into<String>) -> Self {
        Self::new(code::INVALID_PARAMS, m)
    }
    pub fn not_found(what: &str, id: &str) -> Self {
        Self::new(code::NOT_FOUND, format!("{what} not found: {id}")).with_data(json!({"id": id}))
    }
    pub fn conflict(m: impl Into<String>, current_revision: i64) -> Self {
        Self::new(code::CONFLICT, m).with_data(json!({"current_revision": current_revision}))
    }
    pub fn forbidden(m: impl Into<String>) -> Self {
        Self::new(code::FORBIDDEN, m)
    }
    pub fn revoked(id: &str, revision: i64) -> Self {
        Self::new(code::REVOKED, format!("memory {id} is revoked; it cannot be changed or restored"))
            .with_data(json!({"id": id, "current_revision": revision}))
    }
    pub fn internal(m: impl Into<String>) -> Self {
        Self::new(code::INTERNAL, m)
    }
    pub fn to_json(&self) -> Value {
        let mut data = self.data.clone().unwrap_or_else(|| json!({}));
        if let Some(o) = data.as_object_mut() {
            o.insert("kind".into(), json!(self.kind()));
        }
        json!({"code": self.code, "message": self.message, "data": data})
    }
    pub fn from_json(v: &Value) -> Self {
        RpcError {
            code: v.get("code").and_then(Value::as_i64).unwrap_or(code::INTERNAL),
            message: v.get("message").and_then(Value::as_str).unwrap_or("").to_string(),
            data: v.get("data").cloned(),
        }
    }
}

impl fmt::Display for RpcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ({}): {}", self.kind(), self.code, self.message)
    }
}

impl std::error::Error for RpcError {}

impl From<rusqlite::Error> for RpcError {
    fn from(e: rusqlite::Error) -> Self {
        RpcError::internal(format!("storage: {e}"))
    }
}

impl From<serde_json::Error> for RpcError {
    fn from(e: serde_json::Error) -> Self {
        RpcError::internal(format!("json: {e}"))
    }
}
