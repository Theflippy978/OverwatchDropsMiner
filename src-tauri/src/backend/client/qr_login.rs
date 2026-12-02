//! 扫码登录的二维码生成与轮询。

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use reqwest::header::{HeaderMap, HeaderValue, SET_COOKIE};
use reqwest::{redirect::Policy, Client, Response};
use serde_json::Value;
use tokio::time::sleep;

use super::super::constants::{
    LOGIN_COOKIE_NAMES, QR_GENERATE_URL, QR_LOGIN_CONFIRMED_PENDING, QR_LOGIN_EXPIRED,
    QR_LOGIN_SUCCESS, QR_LOGIN_UNSCANNED, QR_POLL_URL, REQUIRED_LOGIN_COOKIE_NAMES,
};
use super::super::error::AppErr;
use super::super::sanitize::sanitize_exception_text;
use super::cookies::DEFAULT_USER_AGENT;
use super::http::{raise_for_status_sanitized, reqwest_error_class};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QrLoginStatus {
    Unscanned,
    ConfirmedPending,
    Expired,
    Success,
}

impl QrLoginStatus {
    pub fn from_code(code: i64) -> Option<Self> {
        match code {
            code if code == QR_LOGIN_UNSCANNED as i64 => Some(Self::Unscanned),
            code if code == QR_LOGIN_CONFIRMED_PENDING as i64 => Some(Self::ConfirmedPending),
            code if code == QR_LOGIN_EXPIRED as i64 => Some(Self::Expired),
            code if code == QR_LOGIN_SUCCESS as i64 => Some(Self::Success),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct QrLoginChallenge {
    pub url: String,
    pub key: String,
}

#[derive(Clone, Debug)]
pub struct QrPollResult {
    pub status: QrLoginStatus,
    pub cookie: String,
}

#[derive(Clone, Debug)]
pub struct CookieEntry {
    pub value: String,
    pub domain: String,
    pub expired: bool,
}

pub type CookieJar = HashMap<String, CookieEntry>;

pub fn parse_set_cookie(header: &str) -> Option<(String, CookieEntry)> {
    let mut parts = header.split(';');
    let pair = parts.next()?.trim();
    let (name, value) = pair.split_once('=')?;
    let name = name.trim();
    let value = value.trim();
    if name.is_empty() || value.is_empty() {
        return None;
    }
    let mut domain = String::new();
    let mut max_age_expired: Option<bool> = None;
    let mut expires_expired: Option<bool> = None;
    for part in parts {
        let part = part.trim();
        if let Some(raw) = part
            .strip_prefix("Domain=")
            .or_else(|| part.strip_prefix("domain="))
        {
            domain = raw.trim().to_string();
        } else if let Some(raw) = part
            .strip_prefix("Max-Age=")
            .or_else(|| part.strip_prefix("max-age="))
        {
            // 立即过期的项不能进入登录态，否则会用一轮登录留下的失效 Cookie。
            // 属性值不可解析时按 RFC 6265 忽略该属性本身，交给 Expires 兜底判定。
            max_age_expired = raw.trim().parse::<i64>().ok().map(|secs| secs <= 0);
        } else if let Some(raw) = part
            .strip_prefix("Expires=")
            .or_else(|| part.strip_prefix("expires="))
        {
            expires_expired = expires_is_past(raw.trim());
        }
    }
    // RFC 6265：Max-Age 优先于 Expires；两者都缺失或不可解析时保守保留（与旧版库判定一致）。
    let expired = max_age_expired.or(expires_expired).unwrap_or(false);
    Some((
        name.to_string(),
        CookieEntry {
            value: value.to_string(),
            domain,
            expired,
        },
    ))
}

/// 判断 HTTP-date 形式的 Expires 是否已过期；解析失败返回 None（保守不判过期）。
fn expires_is_past(raw: &str) -> Option<bool> {
    use chrono::{DateTime, Utc};
    // HTTP-date 的 GMT 时区名 chrono 不认，换算成 +0000 再按 RFC 2822 解析。
    let normalized = raw
        .strip_suffix("GMT")
        .map(|head| format!("{head}+0000"))
        .unwrap_or_else(|| raw.to_string());
    let parsed = DateTime::parse_from_rfc2822(normalized.trim()).ok()?;
    Some(parsed.with_timezone(&Utc) <= Utc::now())
}

fn response_cookies(response: &Response) -> CookieJar {
    let mut jar = HashMap::new();
    for header in response.headers().get_all(SET_COOKIE).iter() {
        if let Ok(text) = header.to_str() {
            if let Some((name, entry)) = parse_set_cookie(text) {
                jar.insert(name, entry);
            }
        }
    }
    jar
}

fn domain_ok(domain: &str) -> bool {
    // 缺 Domain 属性时沿用请求域名；末缀匹配拦住 xbilibili.com 这类同形后缀域。
    let normalized = domain.trim_start_matches('.');
    normalized == "bilibili.com" || normalized.ends_with(".bilibili.com")
}

fn selected_cookies(jar: &CookieJar) -> HashMap<String, String> {
    jar.iter()
        .filter(|(name, entry)| {
            LOGIN_COOKIE_NAMES.contains(&name.as_str())
                && !entry.value.is_empty()
                && !entry.expired
                && domain_ok(if entry.domain.is_empty() {
                    "passport.bilibili.com"
                } else {
                    &entry.domain
                })
        })
        .map(|(name, entry)| (name.clone(), entry.value.clone()))
        .collect()
}

/// 只取登录必需 Cookie；成功轮询响应带回的值优先于本会话此前保存的值。
pub fn build_login_cookie_string(
    client_cookies: &CookieJar,
    response_cookies: &CookieJar,
) -> Result<String, AppErr> {
    let mut selected = selected_cookies(client_cookies);
    for (name, value) in selected_cookies(response_cookies) {
        selected.insert(name, value);
    }
    let missing = REQUIRED_LOGIN_COOKIE_NAMES
        .iter()
        .copied()
        .any(|name| !selected.contains_key(name));
    if missing {
        return Err(AppErr::new(
            "QrLoginError",
            "扫码成功，但登录 Cookie 不完整，请重新扫码",
        ));
    }
    Ok(LOGIN_COOKIE_NAMES
        .iter()
        .filter(|name| selected.contains_key(**name))
        .map(|name| format!("{}={}", name, selected[*name]))
        .collect::<Vec<_>>()
        .join("; "))
}

fn payload_data<'a>(payload: &'a Value, operation: &str) -> Result<&'a Value, AppErr> {
    let object = payload
        .as_object()
        .ok_or_else(|| AppErr::new("QrLoginError", format!("{operation}响应格式无效")))?;
    let outer_code = object
        .get("code")
        .ok_or_else(|| AppErr::new("QrLoginError", format!("{operation}响应缺少有效状态码")))?;
    if outer_code.is_boolean() || !outer_code.is_i64() {
        return Err(AppErr::new(
            "QrLoginError",
            format!("{operation}响应缺少有效状态码"),
        ));
    }
    if outer_code.as_i64() != Some(0) {
        return Err(AppErr::new(
            "QrLoginError",
            format!("{operation}失败（接口状态异常）"),
        ));
    }
    object
        .get("data")
        .filter(|value| value.is_object())
        .ok_or_else(|| AppErr::new("QrLoginError", format!("{operation}响应缺少 data")))
}

pub fn parse_generate_payload(payload: &Value) -> Result<QrLoginChallenge, AppErr> {
    let data = payload_data(payload, "生成二维码")?;
    let url = data
        .get("url")
        .and_then(Value::as_str)
        .filter(|url| url.starts_with("https://"))
        .ok_or_else(|| AppErr::new("QrLoginError", "生成二维码响应缺少有效地址"))?;
    let key = data
        .get("qrcode_key")
        .and_then(Value::as_str)
        .filter(|key| !key.trim().is_empty())
        .ok_or_else(|| AppErr::new("QrLoginError", "生成二维码响应缺少有效标识"))?;
    Ok(QrLoginChallenge {
        url: url.to_string(),
        key: key.to_string(),
    })
}

pub fn parse_poll_payload(payload: &Value) -> Result<QrLoginStatus, AppErr> {
    let data = payload_data(payload, "查询扫码状态")?;
    let code = data
        .get("code")
        .ok_or_else(|| AppErr::new("QrLoginError", "查询扫码状态响应缺少有效状态码"))?;
    if code.is_boolean() || !code.is_i64() {
        return Err(AppErr::new(
            "QrLoginError",
            "查询扫码状态响应缺少有效状态码",
        ));
    }
    let code = code.as_i64().expect("已判定为整数");
    QrLoginStatus::from_code(code)
        .ok_or_else(|| AppErr::new("QrLoginError", format!("未知扫码状态码：{code}")))
}

fn is_transient_get(err: &reqwest::Error) -> bool {
    err.is_connect() || err.is_timeout() || err.is_body() || err.is_decode()
}

/// 一轮扫码登录共用一个 HTTP 客户端与 Cookie 容器。
pub struct QrLoginApi {
    client: Client,
    jar: Mutex<CookieJar>,
}

impl QrLoginApi {
    pub fn new() -> Result<Self, AppErr> {
        let mut headers = HeaderMap::new();
        headers.insert("User-Agent", HeaderValue::from_static(DEFAULT_USER_AGENT));
        headers.insert(
            "Referer",
            HeaderValue::from_static("https://passport.bilibili.com/login"),
        );
        headers.insert(
            "Accept",
            HeaderValue::from_static("application/json, text/plain, */*"),
        );
        let client = Client::builder()
            .default_headers(headers)
            .timeout(Duration::from_secs(10))
            .redirect(Policy::none())
            .build()
            .map_err(|err| {
                AppErr::new(
                    reqwest_error_class(&err),
                    sanitize_exception_text(err.to_string()),
                )
            })?;
        Ok(Self {
            client,
            jar: Mutex::new(HashMap::new()),
        })
    }

    async fn get_once(&self, url: &str, key: Option<&str>) -> Result<Response, AppErr> {
        let send = || {
            let mut request = self.client.get(url);
            if let Some(key) = key {
                request = request.query(&[("qrcode_key", key)]);
            }
            request.send()
        };
        match send().await {
            Ok(response) => Ok(response),
            // 一次网络抖动不应打断整轮扫码；只对连接/读类瞬时异常重试一次。
            Err(err) if is_transient_get(&err) => {
                sleep(Duration::from_millis(500)).await;
                send().await.map_err(|err| {
                    AppErr::new(
                        reqwest_error_class(&err),
                        sanitize_exception_text(err.to_string()),
                    )
                })
            }
            Err(err) => Err(AppErr::new(
                reqwest_error_class(&err),
                sanitize_exception_text(err.to_string()),
            )),
        }
    }

    fn absorb(&self, cookies: CookieJar) {
        let mut jar = self.jar.lock().expect("Cookie 容器锁仅在本方法内持有");
        for (name, entry) in cookies {
            jar.insert(name, entry);
        }
    }

    pub async fn generate(&self) -> Result<QrLoginChallenge, AppErr> {
        let response = self.get_once(QR_GENERATE_URL, None).await?;
        raise_for_status_sanitized(&response, "GET")?;
        self.absorb(response_cookies(&response));
        let payload = response
            .json::<Value>()
            .await
            .map_err(|_| AppErr::new("JSONDecodeError", "生成二维码响应不是有效 JSON"))?;
        parse_generate_payload(&payload)
    }

    pub async fn poll(&self, key: &str) -> Result<QrPollResult, AppErr> {
        let response = self.get_once(QR_POLL_URL, Some(key)).await?;
        raise_for_status_sanitized(&response, "GET")?;
        let cookies = response_cookies(&response);
        let payload = response
            .json::<Value>()
            .await
            .map_err(|_| AppErr::new("JSONDecodeError", "查询扫码状态响应不是有效 JSON"))?;
        let status = parse_poll_payload(&payload)?;
        if status != QrLoginStatus::Success {
            self.absorb(cookies);
            return Ok(QrPollResult {
                status,
                cookie: String::new(),
            });
        }
        let cookie = {
            let jar = self.jar.lock().expect("Cookie 容器锁仅在本方法内持有");
            build_login_cookie_string(&jar, &cookies)?
        };
        self.absorb(cookies);
        Ok(QrPollResult { status, cookie })
    }
}
