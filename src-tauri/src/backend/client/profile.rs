//! 账号身份信息解析。

use serde_json::{json, Value};

use super::super::utils::{py_int_or, py_json_dumps, py_truthy, str_or};

pub fn validate_nav_payload(payload: &Value) -> Result<(), String> {
    let code = payload.get("code").and_then(Value::as_f64);
    // 未登录是合法返回码，仍然能被后续流程用来判定登录失效。
    if code != Some(0.0) && code != Some(-101.0) {
        return Err(format!("登录状态异常: {}", py_json_dumps(payload)));
    }
    Ok(())
}

pub fn parse_self_info(payload: &Value) -> (Option<i64>, String) {
    let data = payload
        .get("data")
        .filter(|v| py_truthy(v))
        .cloned()
        .unwrap_or_else(|| json!({}));
    if !data.get("isLogin").is_some_and(py_truthy) {
        return (None, String::new());
    }
    let uid = py_int_or(data.get("mid"), 0);
    let uname = str_or(data.get("uname"), "");
    if uid <= 0 {
        return (None, uname);
    }
    (Some(uid), uname)
}
