//! 通知投递：各类 URL scheme 的原生实现与成功判定。

use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, RwLock};
use std::time::{Duration, Instant};

use reqwest::StatusCode;
use serde_json::{json, Value};
use url::Url;

use super::sanitize::sanitize_exception_text;

type WarningSink = dyn Fn(&str) + Send + Sync;
static WARNING_SINK: OnceLock<Box<WarningSink>> = OnceLock::new();

/// 注册警告出口。通知模块不直接构造前端事件，由接线方把文本送进日志流。
pub fn set_warning_sink(sink: Box<WarningSink>) -> Result<(), Box<WarningSink>> {
    WARNING_SINK.set(sink)
}

/// 警告先过统一脱敏：异常文本里的完整 URL 携带 token、key、corpsecret 等凭据。
pub fn emit_warning(message: impl AsRef<str>) {
    let text = sanitize_exception_text(message);
    if let Some(sink) = WARNING_SINK.get() {
        sink(&text);
    } else {
        eprintln!("{text}");
    }
}

static HTTP_CLIENT: OnceLock<reqwest::Client> = OnceLock::new();

fn http_client() -> &'static reqwest::Client {
    HTTP_CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .expect("构造通知客户端失败说明底层 HTTP 实现已变更")
    })
}

fn percent_decode(input: &str) -> String {
    fn hex_digit(byte: u8) -> Option<u8> {
        match byte {
            b'0'..=b'9' => Some(byte - b'0'),
            b'a'..=b'f' => Some(byte - b'a' + 10),
            b'A'..=b'F' => Some(byte - b'A' + 10),
            _ => None,
        }
    }

    let bytes = input.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            if let (Some(high), Some(low)) =
                (hex_digit(bytes[index + 1]), hex_digit(bytes[index + 2]))
            {
                decoded.push((high << 4) | low);
                index += 3;
                continue;
            }
        }
        decoded.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

// 查询串解析已经解码过一次，这里返回的是原值，调用方不能再解码。
fn query_first(url: &Url, key: &str) -> Option<String> {
    url.query_pairs()
        .find(|(name, value)| name == key && !value.is_empty())
        .map(|(_, value)| value.into_owned())
}

fn netloc(url: &Url) -> String {
    let mut result = String::new();
    if !url.username().is_empty() {
        result.push_str(url.username());
        if let Some(password) = url.password() {
            result.push(':');
            result.push_str(password);
        }
        result.push('@');
    }
    if let Some(host) = url.host_str() {
        result.push_str(host);
    }
    if let Some(port) = url.port() {
        result.push(':');
        result.push_str(&port.to_string());
    }
    result
}

fn is_wecombot_webhook(url: &Url, service_url: &str) -> bool {
    // 只对 authority 原文恰为 qyapi.weixin.qq.com 的 URL 生效：显式端口会让 netloc
    // 不再相等，而 URL 解析器会规范化掉默认端口，必须回到原始文本判断。
    let raw_authority = service_url
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(service_url)
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("");
    matches!(url.scheme(), "http" | "https")
        && url.username().is_empty()
        && url.password().is_none()
        && raw_authority.eq_ignore_ascii_case("qyapi.weixin.qq.com")
        && url.path().trim_end_matches('/') == "/cgi-bin/webhook/send"
}

fn format_content(title: &str, body: &str) -> String {
    if title.is_empty() {
        body.to_string()
    } else {
        format!("{}\n\n{}", title, body)
    }
}

fn json_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|number| number != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(items) => !items.is_empty(),
    }
}

fn py_str(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        Value::Bool(flag) => {
            if *flag {
                "True".to_string()
            } else {
                "False".to_string()
            }
        }
        Value::Null => "None".to_string(),
        _ => value.to_string(),
    }
}

fn json_to_f64(value: &Value) -> Option<f64> {
    match value {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.trim().parse::<f64>().ok(),
        Value::Bool(flag) => Some(if *flag { 1.0 } else { 0.0 }),
        _ => None,
    }
}

/// Python 的 str(dict)/repr：字符串优先用单引号，含单引号而不含双引号时改用双引号，
/// 控制字符用 \xHH / \n / \r / \t 转义，非 ASCII 可打印字符原样保留。
pub fn py_repr(value: &Value) -> String {
    match value {
        Value::Null => "None".to_string(),
        Value::Bool(flag) => {
            if *flag {
                "True".to_string()
            } else {
                "False".to_string()
            }
        }
        Value::Number(number) => number.to_string(),
        Value::String(text) => py_repr_string(text),
        Value::Array(items) => format!(
            "[{}]",
            items.iter().map(py_repr).collect::<Vec<_>>().join(", ")
        ),
        Value::Object(map) => format!(
            "{{{}}}",
            map.iter()
                .map(|(key, value)| format!("{}: {}", py_repr_string(key), py_repr(value)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

fn py_repr_string(text: &str) -> String {
    let quote = if text.contains('\'') && !text.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut result = String::new();
    result.push(quote);
    for ch in text.chars() {
        match ch {
            '\\' => result.push_str("\\\\"),
            '\n' => result.push_str("\\n"),
            '\r' => result.push_str("\\r"),
            '\t' => result.push_str("\\t"),
            value if value == quote => {
                result.push('\\');
                result.push(value);
            }
            value if (value as u32) < 0x20 || (value as u32) == 0x7f => {
                result.push_str(&format!("\\x{:02x}", value as u32));
            }
            value => result.push(value),
        }
    }
    result.push(quote);
    result
}

// 版本比较与企业微信 agentid 也要按 Python 的 isdigit() 识别全角数字。
pub(crate) fn fold_fullwidth_digits(text: &str) -> String {
    text.chars()
        .map(|ch| {
            let code = ch as u32;
            if (0xFF10..=0xFF19).contains(&code) {
                char::from(b'0' + (code - 0xFF10) as u8)
            } else {
                ch
            }
        })
        .collect()
}

fn errcode_is_40014(payload: &Value) -> bool {
    match payload.get("errcode") {
        Some(Value::String(text)) => text == "40014",
        Some(Value::Number(number)) => number.as_i64() == Some(40014),
        _ => false,
    }
}

fn is_success_response(status: StatusCode, body: &[u8]) -> bool {
    if !status.is_success() {
        emit_warning(format!("通知发送失败，HTTP 状态码 {}", status.as_u16()));
        return false;
    }
    let payload: Value = match serde_json::from_slice(body) {
        Ok(payload) => payload,
        Err(_) => return true,
    };
    // 键存在但值为空时改看另一个键；兼容字符串 "0"、浮点 0.0 后再比较，
    // 两个键都缺失时视为成功（例如不带状态码的 JSON 响应）。
    let raw = ["errcode", "code"]
        .iter()
        .find_map(|key| payload.get(*key).filter(|value| !value.is_null()));
    let Some(raw) = raw else {
        return true;
    };
    let Some(number) = json_to_f64(raw) else {
        emit_warning(format!(
            "通知发送失败，无法识别的状态码 {}",
            py_repr(&payload)
        ));
        return false;
    };
    if !number.is_finite() {
        emit_warning(format!(
            "通知发送失败，无法识别的状态码 {}",
            py_repr(&payload)
        ));
        return false;
    }
    if number as i64 != 0 {
        emit_warning(format!("通知发送失败，响应 {}", py_repr(&payload)));
        return false;
    }
    true
}

async fn send_result(response: reqwest::Response) -> Result<bool, String> {
    let status = response.status();
    let body = response
        .bytes()
        .await
        .map_err(|error| error.to_string())?
        .to_vec();
    Ok(is_success_response(status, &body))
}

#[derive(Debug, Default)]
struct WxworkCache {
    token: Option<String>,
    fetched_at: Option<Instant>,
}

fn lock_cache(cache: &Mutex<WxworkCache>) -> MutexGuard<'_, WxworkCache> {
    cache.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Debug)]
pub struct NativeNotifyTarget {
    service_url: String,
    parsed: Url,
    wxwork_cache: Arc<Mutex<WxworkCache>>,
}

impl NativeNotifyTarget {
    pub fn from_url(service_url: &str) -> Option<Self> {
        let parsed = Url::parse(service_url).ok()?;
        let native = matches!(
            parsed.scheme(),
            "gotify" | "gotifys" | "schan" | "wecombot" | "wxwork"
        ) || (is_wecombot_webhook(&parsed, service_url)
            && query_first(&parsed, "key").is_some());
        if !native {
            return None;
        }
        Some(Self {
            service_url: service_url.to_string(),
            parsed,
            wxwork_cache: Arc::new(Mutex::new(WxworkCache::default())),
        })
    }

    pub fn service_url(&self) -> &str {
        &self.service_url
    }

    pub async fn notify(&self, title: &str, body: &str) -> bool {
        let result: Result<bool, String> = match self.parsed.scheme() {
            "gotify" | "gotifys" => self.notify_gotify(title, body).await,
            "schan" => self.notify_serverchan(title, body).await,
            "wecombot" => self.notify_wecombot(title, body).await,
            "wxwork" => self.notify_wxwork(title, body).await,
            _ if is_wecombot_webhook(&self.parsed, &self.service_url) => {
                self.notify_wecombot(title, body).await
            }
            _ => Ok(false),
        };
        match result {
            Ok(sent) => sent,
            Err(error) => {
                emit_warning(format!("通知发送失败，{}", error));
                false
            }
        }
    }

    async fn notify_gotify(&self, title: &str, body: &str) -> Result<bool, String> {
        let path = self.parsed.path().trim_matches('/');
        let authority = netloc(&self.parsed);
        if authority.is_empty() || path.is_empty() {
            return Err("Gotify 通知 URL 缺少 host 或 token".to_string());
        }
        let (prefix, token) = match path.rsplit_once('/') {
            Some((prefix, token)) => (prefix, token),
            None => ("", path),
        };
        let endpoint_path = if prefix.is_empty() {
            "/message".to_string()
        } else {
            format!("/{}/message", prefix)
        };
        let scheme = if self.parsed.scheme() == "gotifys" {
            "https"
        } else {
            "http"
        };
        let endpoint = format!("{}://{}{}", scheme, authority, endpoint_path);
        let priority_text = fold_fullwidth_digits(
            &query_first(&self.parsed, "priority")
                .unwrap_or_else(|| "5".to_string())
                .to_lowercase(),
        );
        let priority =
            if !priority_text.is_empty() && priority_text.chars().all(|ch| ch.is_ascii_digit()) {
                priority_text.parse::<i64>().unwrap_or(5)
            } else {
                match priority_text.as_str() {
                    "low" => 1,
                    "moderate" => 4,
                    "normal" => 5,
                    "high" => 8,
                    _ => 5,
                }
            };
        let response = http_client()
            .post(&endpoint)
            .header("X-Gotify-Key", percent_decode(token))
            .json(&json!({"title": title, "message": body, "priority": priority}))
            .send()
            .await
            .map_err(|error| error.to_string())?;
        send_result(response).await
    }

    async fn notify_serverchan(&self, title: &str, body: &str) -> Result<bool, String> {
        let authority = netloc(&self.parsed);
        let token = if !authority.is_empty() {
            authority
        } else {
            self.parsed
                .path()
                .trim_matches('/')
                .split('/')
                .next()
                .unwrap_or("")
                .to_string()
        };
        if token.is_empty() {
            return Err("Server 酱通知 URL 缺少 SendKey".to_string());
        }
        let endpoint = format!("https://sctapi.ftqq.com/{}.send", percent_decode(&token));
        // SCT 接口 title 上限 32 字符，超长会被服务端拒绝，发送前先截断。
        let short_title: String = title.chars().take(32).collect();
        let response = http_client()
            .post(&endpoint)
            .form(&json!({"title": short_title, "desp": body}))
            .send()
            .await
            .map_err(|error| error.to_string())?;
        send_result(response).await
    }

    async fn notify_wecombot(&self, title: &str, body: &str) -> Result<bool, String> {
        let key = if is_wecombot_webhook(&self.parsed, &self.service_url) {
            // 查询串解析时已解码一次，再解码会破坏含 %2B 等转义的 key。
            query_first(&self.parsed, "key").unwrap_or_default()
        } else {
            let authority = netloc(&self.parsed);
            let raw_key = if !authority.is_empty() {
                authority
            } else {
                self.parsed
                    .path()
                    .trim_matches('/')
                    .split('/')
                    .next()
                    .unwrap_or("")
                    .to_string()
            };
            percent_decode(&raw_key)
        };
        if key.is_empty() {
            return Err("企业微信群机器人通知 URL 缺少 key".to_string());
        }
        let endpoint = format!(
            "https://qyapi.weixin.qq.com/cgi-bin/webhook/send?key={}",
            key
        );
        let response = http_client()
            .post(&endpoint)
            .json(&json!({
                "msgtype": "text",
                "text": {"content": format_content(title, body)},
            }))
            .send()
            .await
            .map_err(|error| error.to_string())?;
        send_result(response).await
    }

    async fn notify_wxwork(&self, title: &str, body: &str) -> Result<bool, String> {
        let parts: Vec<String> = self
            .parsed
            .path()
            .split('/')
            .filter(|part| !part.is_empty())
            .map(percent_decode)
            .collect();
        let authority = netloc(&self.parsed);
        if authority.is_empty() || parts.len() < 2 {
            return Err("企业微信应用通知 URL 需要 corpid/agentid/secret".to_string());
        }
        let corpid = percent_decode(&authority);
        let agentid = &parts[0];
        let secret = &parts[1];
        let touser = query_first(&self.parsed, "to")
            .or_else(|| query_first(&self.parsed, "touser"))
            .unwrap_or_else(|| "@all".to_string());
        let content = format_content(title, body);
        let folded_agentid = fold_fullwidth_digits(agentid);
        let agent_value =
            if !folded_agentid.is_empty() && folded_agentid.chars().all(|ch| ch.is_ascii_digit()) {
                folded_agentid
                    .parse::<i64>()
                    .map(Value::from)
                    .unwrap_or_else(|_| Value::String(agentid.clone()))
            } else {
                Value::String(agentid.clone())
            };

        let access_token = self.get_wxwork_access_token(&corpid, secret).await?;
        let response = send_message(&access_token, &touser, &agent_value, &content).await?;
        let status = response.status();
        let body_bytes = response
            .bytes()
            .await
            .map_err(|error| error.to_string())?
            .to_vec();
        if let Ok(payload) = serde_json::from_slice::<Value>(&body_bytes) {
            if errcode_is_40014(&payload) {
                // access_token 已失效：清缓存重取并重试一次，避免缓存到期前通知持续失败。
                {
                    let mut cache = lock_cache(&self.wxwork_cache);
                    cache.token = None;
                    cache.fetched_at = None;
                }
                let refreshed = self.get_wxwork_access_token(&corpid, secret).await?;
                let retry = send_message(&refreshed, &touser, &agent_value, &content).await?;
                let retry_status = retry.status();
                let retry_body = retry
                    .bytes()
                    .await
                    .map_err(|error| error.to_string())?
                    .to_vec();
                return Ok(is_success_response(retry_status, &retry_body));
            }
        }
        Ok(is_success_response(status, &body_bytes))
    }

    async fn get_wxwork_access_token(&self, corpid: &str, secret: &str) -> Result<String, String> {
        {
            let cache = lock_cache(&self.wxwork_cache);
            if let (Some(token), Some(fetched_at)) = (&cache.token, cache.fetched_at) {
                // 有效期 7200 秒，留 300 秒余量，6900 秒内复用缓存。
                if fetched_at.elapsed().as_secs_f64() < 6900.0 {
                    return Ok(token.clone());
                }
            }
        }
        let response = http_client()
            .get("https://qyapi.weixin.qq.com/cgi-bin/gettoken")
            .query(&[("corpid", corpid), ("corpsecret", secret)])
            .send()
            .await
            .map_err(|error| error.to_string())?;
        let status = response.status();
        if status.as_u16() >= 400 {
            // 只报状态码，绝不回显 URL：corpsecret 就在查询串里。
            return Err(format!("企业微信 gettoken 失败: HTTP {}", status.as_u16()));
        }
        let payload: Value = response.json().await.map_err(|error| error.to_string())?;
        let token = payload
            .get("access_token")
            .filter(|value| json_truthy(value))
            .map(py_str);
        match token {
            Some(token) => {
                let mut cache = lock_cache(&self.wxwork_cache);
                cache.token = Some(token.clone());
                cache.fetched_at = Some(Instant::now());
                Ok(token)
            }
            None => {
                // 获取失败不写缓存，下次通知会重新尝试；载荷只含 errcode/errmsg，不含密钥。
                Err(format!(
                    "企业微信 access_token 获取失败: {}",
                    py_repr(&payload)
                ))
            }
        }
    }
}

async fn send_message(
    token: &str,
    touser: &str,
    agent: &Value,
    content: &str,
) -> Result<reqwest::Response, String> {
    http_client()
        .post("https://qyapi.weixin.qq.com/cgi-bin/message/send")
        .query(&[("access_token", token)])
        .json(&json!({
            "touser": touser,
            "msgtype": "text",
            "agentid": agent,
            "text": {"content": content},
            "safe": 0,
        }))
        .send()
        .await
        .map_err(|error| error.to_string())
}

#[derive(Debug, Default)]
struct NotifierInner {
    service_urls: Vec<String>,
    native_targets: Arc<Vec<NativeNotifyTarget>>,
    enabled: bool,
}

#[derive(Clone, Debug, Default)]
pub struct MultiPlatformNotifier {
    inner: Arc<RwLock<NotifierInner>>,
}

impl MultiPlatformNotifier {
    pub fn new(service_urls: Option<Vec<String>>) -> Self {
        let notifier = Self::default();
        notifier.update_urls(service_urls);
        notifier
    }

    pub fn update_urls(&self, service_urls: Option<Vec<String>>) {
        let cleaned: Vec<String> = service_urls
            .unwrap_or_default()
            .into_iter()
            .map(|url| url.trim().to_string())
            .filter(|url| !url.is_empty())
            .collect();
        let mut native_targets = Vec::new();
        for url in &cleaned {
            if let Some(target) = NativeNotifyTarget::from_url(url) {
                native_targets.push(target);
            } else {
                emit_warning("该通知地址不在支持范围，已跳过");
            }
        }
        let enabled = !native_targets.is_empty();
        // 先在局部变量上完整构建新目标集，最后一次性换引用：投递方可能正在
        // 并发遍历旧集，逐条 append/clear 会让它看到半新半旧的目标。
        let mut inner = self.inner.write().unwrap_or_else(PoisonError::into_inner);
        inner.service_urls = cleaned;
        inner.native_targets = Arc::new(native_targets);
        inner.enabled = enabled;
    }

    pub fn service_urls(&self) -> Vec<String> {
        self.inner
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .service_urls
            .clone()
    }

    pub fn enabled(&self) -> bool {
        let inner = self.inner.read().unwrap_or_else(PoisonError::into_inner);
        inner.enabled && !inner.native_targets.is_empty()
    }

    pub async fn notify(&self, title: &str, body: &str) -> bool {
        let targets = {
            let inner = self.inner.read().unwrap_or_else(PoisonError::into_inner);
            if !inner.enabled || inner.native_targets.is_empty() {
                return false;
            }
            Arc::clone(&inner.native_targets)
        };
        let mut sent = false;
        for target in targets.iter() {
            let delivered = target.notify(title, body).await;
            sent = delivered || sent;
        }
        sent
    }
}
