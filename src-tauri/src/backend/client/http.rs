//! HTTP 请求封装与响应脱敏。

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use reqwest::Response;
use serde_json::Value;
use tokio::time::sleep;

use super::super::error::AppErr;
use super::super::sanitize::{sanitize_exception_text, sanitize_url};
use super::super::utils::{py_str, py_truthy};

/// 日志级别；sink 由接线层提供，缺省时丢弃日志。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogLevel {
    Debug,
    Info,
    Warning,
}

pub type LogSink = Arc<dyn Fn(LogLevel, &str) + Send + Sync>;

pub fn emit_log(log: Option<&LogSink>, level: LogLevel, message: &str) {
    if let Some(sink) = log {
        sink(level, message);
    }
}

// 按 reqwest 的错误语义映射出异常类名：连接失败/连接超时/读超时/协议错误四类
// 会出现在重试日志里，其余按一般 HTTP 错误标注。
pub fn reqwest_error_class(err: &reqwest::Error) -> &'static str {
    if err.is_connect() {
        if err.is_timeout() {
            "ConnectTimeout"
        } else {
            "ConnectError"
        }
    } else if err.is_timeout() {
        "ReadTimeout"
    } else if err.is_body() || err.is_decode() {
        "RemoteProtocolError"
    } else {
        "HTTPError"
    }
}

/// 请求头逐项转换；HeaderName/HeaderValue 构造失败说明调用方传入了非法字节。
pub fn to_header_map(headers: &[(String, String)]) -> Result<HeaderMap, AppErr> {
    let mut map = HeaderMap::with_capacity(headers.len());
    for (name, value) in headers {
        let key = HeaderName::from_bytes(name.as_bytes())
            .map_err(|err| AppErr::new("ValueError", format!("请求头名称无效: {name}，{err}")))?;
        let val = HeaderValue::from_str(value)
            .map_err(|err| AppErr::new("ValueError", format!("请求头值无效: {name}，{err}")))?;
        map.insert(key, val);
    }
    Ok(map)
}

/// 按 Python 的 str() 语义把参数/表单值转成字符串，保序（响应字段顺序参与签名）。
pub fn query_pairs(params: &Value) -> Vec<(String, String)> {
    params
        .as_object()
        .map(|map| {
            map.iter()
                .map(|(key, value)| (key.clone(), py_str(value)))
                .collect()
        })
        .unwrap_or_default()
}

/// 限频码与文案来自服务端，码用字符串比较，避免 0/false 与字符串的混用。
pub fn is_rate_limited_payload(payload: &Value) -> bool {
    let code = payload
        .get("code")
        .filter(|value| py_truthy(value))
        .map(py_str)
        .unwrap_or_default();
    let message = payload
        .get("message")
        .filter(|value| py_truthy(value))
        .map(py_str)
        .unwrap_or_default();
    code == "-702" || code == "-509" || message.contains("频率") || message.contains("频繁")
}

/// 限频需要留给调用方按退避策略处理，不能在刷新 WBI 时立即重复请求。
pub fn should_retry_with_fresh_wbi(payload: &Value, retry: usize, retry_on_wbi_miss: bool) -> bool {
    retry == 0 && retry_on_wbi_miss && !is_rate_limited_payload(payload)
}

/// 异常消息里的完整 URL 必须脱敏后再进入日志/前端。
pub fn raise_for_status_sanitized(response: &Response, method: &str) -> Result<(), AppErr> {
    let status = response.status();
    if status.is_success() {
        return Ok(());
    }
    let safe_url = sanitize_url(response.url().as_str());
    Err(AppErr::new(
        "HTTPStatusError",
        format!("{method} {safe_url} 返回 HTTP {}", status.as_u16()),
    ))
}

/// HTTP 200 但返回 HTML/空 body 时保留接口上下文；URL 同样先脱敏。
pub async fn parse_json_response(
    response: Response,
    method: &str,
    url: &str,
) -> Result<Value, AppErr> {
    response.json::<Value>().await.map_err(|_| {
        AppErr::new(
            "RuntimeError",
            format!("接口 {method} {} 返回非 JSON 响应", sanitize_url(url)),
        )
    })
}

/// 对瞬时网络异常做 0.35s/0.8s 短退避；POST 的重试口径更紧。
pub async fn request_with_transient_retry<F, Fut>(
    request: F,
    method: &str,
    url: &str,
    log: Option<&LogSink>,
) -> Result<Response, AppErr>
where
    F: Fn() -> Fut,
    Fut: Future<Output = Result<Response, reqwest::Error>>,
{
    const DELAYS: [f64; 2] = [0.35, 0.8];
    let attempt_total = DELAYS.len() + 1;
    let is_post = method.eq_ignore_ascii_case("POST");

    for attempt in 1..=attempt_total {
        match request().await {
            Ok(response) => return Ok(response),
            Err(err) => {
                let class = reqwest_error_class(&err);
                let transient = match class {
                    "ConnectTimeout" | "ConnectError" => true,
                    _ if !is_post => matches!(class, "ReadTimeout" | "RemoteProtocolError"),
                    _ => false,
                };
                if !transient || attempt >= attempt_total {
                    return Err(AppErr::new(class, sanitize_exception_text(err.to_string())));
                }
                let delay = DELAYS[attempt - 1];
                emit_log(
                    log,
                    LogLevel::Debug,
                    &format!(
                        "{} {} 网络瞬时异常({}/{})，{}，{:.2}s 后重试",
                        method,
                        sanitize_url(url),
                        attempt,
                        attempt_total,
                        class,
                        delay
                    ),
                );
                sleep(Duration::from_secs_f64(delay)).await;
            }
        }
    }
    // 每轮要么返回响应、要么返回错误，迭代次数固定非零。
    unreachable!("retry loop must return")
}
