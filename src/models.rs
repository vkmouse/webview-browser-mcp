use serde_json::{json, Value};

/// JSON-RPC 錯誤碼（只留 stdio 用到的；hub 專案另有自己的一份）。
pub const ERR_PARSE: i64 = -32700;
pub const ERR_INVALID_REQUEST: i64 = -32600;

/// 組一個 JSON-RPC error response。
pub fn rpc_error(id: &Value, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": code, "message": message }
    })
}

/// 訊息是「帶 id 的 request」（有 method 也有 id）。
pub fn is_request(msg: &Value) -> bool {
    msg.get("method").is_some() && msg.get("id").is_some()
}
