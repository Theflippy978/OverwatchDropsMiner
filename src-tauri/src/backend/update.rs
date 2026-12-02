//! 更新检查：四态判定与每日一次的节流状态。

use std::fs;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chrono::{Local, TimeZone};
use reqwest::header::HeaderMap;
use serde_json::{json, Value};

use super::constants::{
    CAPSULE_MESSAGE_MAX_CHARS, UPDATE_HTTP_TIMEOUT_SECONDS, UPDATE_WAIT_TIMEOUT_SECONDS,
};
use super::error::AppErr;
use super::notify::{emit_warning, fold_fullwidth_digits};
use super::paths::get_update_state_path;
use super::sanitize::sanitize_exception_text;
use super::utils::{py_json_dumps, str_or};

pub const STATUS_UP_TO_DATE: &str = "up_to_date";
pub const STATUS_UPDATE_AVAILABLE: &str = "update_available";
pub const STATUS_SKIPPED: &str = "skipped";
pub const STATUS_FAILED: &str = "failed";

// GitHub 未认证接口只有 60 次/小时，每次启动都查会在频繁重启时耗尽配额。
pub const AUTO_CHECK_MIN_INTERVAL_SECONDS: f64 = 24.0 * 60.0 * 60.0;

// 胶囊定宽只放得下摘要，完整原因进 detail；文案集中在这里才能逐条量字数预算。
pub const FAILURE_MESSAGES: &[(&str, &str)] = &[
    ("http_403", "更新检查被限流"),
    ("http_404", "仓库未发布版本"),
    ("http_other", "更新服务异常"),
    ("timeout", "请求超时"),
    ("network", "网络不可达"),
    ("other_error", "更新检查失败"),
    ("no_tag", "远端没给版本号"),
    ("bad_json", "远端返回异常"),
    ("bad_shape", "远端数据不符"),
    ("sidecar_timeout", "检查更新超时"),
    ("skip_channel", "当前渠道不检查"),
    ("skip_version", "版本号不可比较"),
];

fn message(key: &str) -> &'static str {
    FAILURE_MESSAGES
        .iter()
        .find(|(name, _)| *name == key)
        .map(|(_, text)| *text)
        .unwrap_or("更新检查失败")
}

/// 文案超过预算会被胶囊从中间省略号截成半句话，故逐条量字符数。
pub fn validate_message_budget() -> Result<(), String> {
    for (key, text) in FAILURE_MESSAGES {
        let count = text.chars().count();
        if count > CAPSULE_MESSAGE_MAX_CHARS {
            return Err(format!("{} 超过 {} 字", key, CAPSULE_MESSAGE_MAX_CHARS));
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Default)]
pub struct UpdateCheckResult {
    pub latest_version: String,
    pub release_url: String,
}

#[derive(Debug, Clone, Default)]
pub struct UpdateCheckOutcome {
    pub status: String,
    pub result: Option<UpdateCheckResult>,
    pub message: String,
    pub detail: String,
    /// 是否真的向远端发过请求：没打扰过的跳过不该占用当天的检查额度。
    pub requested: bool,
}

impl UpdateCheckOutcome {
    pub fn update_available(&self) -> bool {
        self.status == STATUS_UPDATE_AVAILABLE
    }

    fn new(status: &str) -> Self {
        Self {
            status: status.to_string(),
            ..Default::default()
        }
    }
}

fn failed(key: &str, detail: &str) -> UpdateCheckOutcome {
    UpdateCheckOutcome {
        status: STATUS_FAILED.to_string(),
        message: message(key).to_string(),
        detail: detail.to_string(),
        ..Default::default()
    }
}

pub(crate) fn normalize_version(value: &str) -> String {
    value
        .trim()
        .to_lowercase()
        .trim_start_matches('v')
        .to_string()
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum VersionKey {
    Tuple(Vec<i64>),
    Text(String),
}

pub(crate) fn version_tuple(value: &str) -> VersionKey {
    let normalized = normalize_version(value);
    let folded = fold_fullwidth_digits(&normalized);
    let mut segments = Vec::new();
    for part in folded.split('.') {
        if part.is_empty() || !part.chars().all(|ch| ch.is_ascii_digit()) {
            return VersionKey::Text(normalized);
        }
        match part.parse::<i64>() {
            Ok(segment) => segments.push(segment),
            Err(_) => return VersionKey::Text(normalized),
        }
    }
    VersionKey::Tuple(segments)
}

pub(crate) fn is_newer_version(latest: &str, current: &str) -> bool {
    let latest_key = version_tuple(latest);
    let current_key = version_tuple(current);
    match (&latest_key, &current_key) {
        (VersionKey::Tuple(latest), VersionKey::Tuple(current)) => latest > current,
        // 任一侧解析失败时退化为字符串不等比较，避免把不可比较的版本判成「已最新」。
        _ => latest_key != current_key,
    }
}

pub fn is_comparable_version(value: &str) -> bool {
    let folded = fold_fullwidth_digits(&normalize_version(value));
    !folded.is_empty()
        && folded
            .split('.')
            .all(|part| !part.is_empty() && part.chars().all(|ch| ch.is_ascii_digit()))
}

pub fn should_check_update(app_version: &str, update_channel: &str, force: bool) -> bool {
    if !force && update_channel != "release" {
        return false;
    }
    is_comparable_version(app_version)
}

pub(crate) fn skip_reason(
    app_version: &str,
    update_channel: &str,
    force: bool,
) -> (String, String) {
    if !force && update_channel != "release" {
        return (
            "skip_channel".to_string(),
            format!("当前是 {} 渠道，未开启自动检查", update_channel),
        );
    }
    if !is_comparable_version(app_version) {
        let shown = if app_version.trim().is_empty() {
            "(空)"
        } else {
            app_version.trim()
        };
        return (
            "skip_version".to_string(),
            format!("当前版本号 {} 不是可比较的发布版本号，无法检查更新", shown),
        );
    }
    (String::new(), String::new())
}

pub fn should_auto_check_now(last_checked_at: Option<f64>, now: f64, min_interval: f64) -> bool {
    let Some(last) = last_checked_at else {
        return true;
    };
    // 系统时间被回调过时放行并按新时间重记，否则自动检查会被锁到「未来某天」。
    if now < last {
        return true;
    }
    (now - last) >= min_interval
}

pub fn parse_state(raw: &str) -> Option<f64> {
    let data: Value = serde_json::from_str(raw).ok()?;
    let value = data.get("last_checked_at")?;
    match value {
        Value::Number(number) => number.as_f64().filter(|number| number.is_finite()),
        // 布尔值不能直接当时间戳；NaN 与无穷大的比较结果全为假，会永久卡住自动检查。
        _ => None,
    }
}

pub fn dump_state(when: f64) -> String {
    py_json_dumps(&json!({"last_checked_at": when}))
}

fn parse_update_payload(
    payload: &Value,
    current_version: &str,
    releases_url: &str,
) -> UpdateCheckOutcome {
    // tag_name 必须是字符串：强转数字或对象会得到一个谁都不认识的「版本号」，
    // 再落进不等比较就会被误判成有新版本。
    let raw_tag = payload.get("tag_name");
    let latest_version = match raw_tag {
        Some(Value::String(tag)) if !tag.trim().is_empty() => tag.trim().to_string(),
        _ => {
            return failed("no_tag", "远端 tag_name 缺失或不是字符串");
        }
    };
    // 不可比较的 tag（如 nightly）同样会被不等比较误判成有新版本。
    if !is_comparable_version(&latest_version) {
        return failed("bad_shape", "远端 tag_name 不是可比较的版本号");
    }
    if !is_newer_version(&latest_version, current_version) {
        return UpdateCheckOutcome::new(STATUS_UP_TO_DATE);
    }
    // 空串、0、false、null 都要回退；非空但 trim 后为空同样回退。
    let release_url = match str_or(payload.get("html_url"), "") {
        text if text.trim().is_empty() => releases_url.to_string(),
        text => text.trim().to_string(),
    };
    UpdateCheckOutcome {
        status: STATUS_UPDATE_AVAILABLE.to_string(),
        result: Some(UpdateCheckResult {
            latest_version,
            release_url,
        }),
        ..Default::default()
    }
}

fn rate_limit_reset(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get("X-RateLimit-Reset")?.to_str().ok()?;
    let seconds: i64 = raw.trim().parse().ok()?;
    if seconds <= 0 {
        return None;
    }
    Local
        .timestamp_opt(seconds, 0)
        .single()
        .map(|moment| moment.format("%H:%M").to_string())
}

fn now_unix() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs_f64())
        .unwrap_or(0.0)
}

async fn request_latest_release(
    app_version: &str,
    latest_release_api: &str,
    releases_url: &str,
    timeout: f64,
) -> UpdateCheckOutcome {
    let client = match reqwest::Client::builder()
        .timeout(Duration::from_secs_f64(timeout))
        .build()
    {
        Ok(client) => client,
        Err(error) => {
            let err = AppErr::new("RuntimeError", sanitize_exception_text(error.to_string()));
            return failed("other_error", err.class());
        }
    };
    let response = match client
        .get(latest_release_api)
        .header("Accept", "application/vnd.github+json")
        .header("User-Agent", "OverwatchDropsMiner")
        .send()
        .await
    {
        Ok(response) => response,
        Err(error) => {
            if error.is_timeout() {
                return failed("timeout", &format!("超过 {:.0} 秒未响应", timeout));
            }
            // 连接、DNS、代理故障都归网络不可达；异常文本不回显，远端内容不进界面。
            return failed("network", "网络不可达（DNS 失败 / 连接被拒 / 代理故障）");
        }
    };

    let status = response.status();
    let code = status.as_u16();
    if code >= 400 {
        if code == 403 {
            let detail = match rate_limit_reset(response.headers()) {
                Some(reset) => format!("GitHub 返回 HTTP 403（配额将于 {} 恢复）", reset),
                None => "GitHub 返回 HTTP 403".to_string(),
            };
            return failed("http_403", &detail);
        }
        let key = if code == 404 {
            "http_404"
        } else {
            "http_other"
        };
        return failed(key, &format!("GitHub 返回 HTTP {}", code));
    }

    let body = match response.bytes().await {
        Ok(body) => body,
        Err(error) => {
            if error.is_timeout() {
                return failed("timeout", &format!("超过 {:.0} 秒未响应", timeout));
            }
            return failed("network", "网络不可达（DNS 失败 / 连接被拒 / 代理故障）");
        }
    };
    let payload: Value = match serde_json::from_slice(&body) {
        Ok(payload) => payload,
        Err(_) => return failed("bad_json", "响应体不是合法 JSON"),
    };
    if !payload.is_object() {
        return failed("bad_shape", "响应顶层不是 JSON 对象");
    }
    parse_update_payload(&payload, app_version, releases_url)
}

pub async fn check_latest_release(
    app_version: &str,
    update_channel: &str,
    latest_release_api: &str,
    releases_url: &str,
    timeout: f64,
    force: bool,
) -> UpdateCheckOutcome {
    if !should_check_update(app_version, update_channel, force) {
        let (key, reason) = skip_reason(app_version, update_channel, force);
        return UpdateCheckOutcome {
            status: STATUS_SKIPPED.to_string(),
            message: message(&key).to_string(),
            detail: reason,
            ..Default::default()
        };
    }
    let mut outcome =
        request_latest_release(app_version, latest_release_api, releases_url, timeout).await;
    // 走到这里说明真的打扰了远端，无论成败都算查过一次；失败也记时间是为了
    // 限流时不再越试越糟，而手动按钮始终可用。
    outcome.requested = true;
    outcome
}

fn read_update_state(path: &Path) -> Option<f64> {
    let raw = fs::read_to_string(path).ok()?;
    parse_state(&raw)
}

fn write_update_state(path: &Path, when: f64) {
    // 写不了状态最多是明天多查一次，不该让「检查更新」因为这个失败。
    let result = (|| -> Result<(), String> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        fs::write(path, dump_state(when).as_bytes()).map_err(|error| error.to_string())
    })();
    if let Err(error) = result {
        emit_warning(format!(
            "写入更新检查状态失败，{}",
            sanitize_exception_text(&error)
        ));
    }
}

/// 一次完整检查：自动路径先过每日节流，手动路径只过渠道与版本号门禁。
pub async fn check_update(
    app_version: &str,
    update_channel: &str,
    force: bool,
    latest_release_api: &str,
    releases_url: &str,
) -> Result<UpdateCheckOutcome, String> {
    let state_path = get_update_state_path();
    if !force {
        let last = read_update_state(&state_path);
        if !should_auto_check_now(last, now_unix(), AUTO_CHECK_MIN_INTERVAL_SECONDS) {
            return Ok(UpdateCheckOutcome {
                status: STATUS_SKIPPED.to_string(),
                // 这条只在自动路径产生，而自动检查全程静默；写清规则比写短摘要有用。
                message: "自动检查每天最多一次，本次跳过（可点按钮手动检查）".to_string(),
                ..Default::default()
            });
        }
    }

    let outcome = match tokio::time::timeout(
        Duration::from_secs_f64(UPDATE_WAIT_TIMEOUT_SECONDS),
        check_latest_release(
            app_version,
            update_channel,
            latest_release_api,
            releases_url,
            UPDATE_HTTP_TIMEOUT_SECONDS,
            force,
        ),
    )
    .await
    {
        Ok(outcome) => outcome,
        Err(_) => {
            // 请求已发出但外层等待到期，同样算查过一次，否则每次启动都重试。
            write_update_state(&state_path, now_unix());
            return Ok(UpdateCheckOutcome {
                status: STATUS_FAILED.to_string(),
                message: message("sidecar_timeout").to_string(),
                detail: format!(
                    "请求已发出但超过 {:.0} 秒未返回",
                    UPDATE_WAIT_TIMEOUT_SECONDS
                ),
                ..Default::default()
            });
        }
    };
    if outcome.requested {
        write_update_state(&state_path, now_unix());
    }
    Ok(outcome)
}

/// 命令层捕获到意外错误时的统一文案；错误文本跨进程前必须脱敏。
pub fn command_error_text(error: &AppErr) -> String {
    let text = sanitize_exception_text(&error.message);
    // 空消息兜底用类名，避免把「检查更新失败: 」这种空原因抛给界面。
    let detail = if text.trim().is_empty() {
        error.class()
    } else {
        &text
    };
    format!("检查更新失败: {}", detail)
}
