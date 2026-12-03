use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::Arc;

use crate::backend::app::AppService;

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct Account {
    pub id: String,
    pub remark: String,
    pub running: bool,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct AccountStatus {
    pub account_id: String,
    pub running: bool,
    pub watch_time_seconds: u64,
    pub status_line: String,
    pub task_progress: Option<TaskProgress>,
    pub progress: Option<ProgressValues>,
    #[serde(default)]
    pub login_invalidated: bool,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ProgressValues {
    pub cur: f64,
    pub limit: f64,
    pub percent: i32,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct TaskProgress {
    pub task_id: String,
    pub title: String,
    pub progress: f64,
    pub target: f64,
    pub status: String,
    pub rewards: Vec<Reward>,
    #[serde(default)]
    pub check_points: Vec<CheckPoint>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct CheckPoint {
    pub sid: String,
    pub alias: String,
    pub status: i32,
    pub is_completed: bool,
    pub cur_value: f64,
    pub limit_value: f64,
    pub award_name: String,
    pub award_count: i32,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Reward {
    pub name: String,
    pub icon: String,
    pub count: i32,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct QrChallenge {
    pub qr_url: String,
    pub qr_key: String,
    pub qr_image: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct QrPollResult {
    pub status: String,
    pub cookie: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct RefreshTasksResult {
    pub tasks: Vec<TaskProgress>,
    pub text: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ClaimRewardItem {
    pub task_id: String,
    pub reward_name: String,
    pub success: bool,
    pub skipped: bool,
    /// B站任务状态。领取成功为 6（已领取）。任务进度缓存不保存检查点状态，
    /// 下次刷新拿回来的仍是 3（已完成），前端靠这个字段当场把徽标改成「已领取」。
    pub status: i32,
    pub message: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ClaimRewardsResult {
    pub success: bool,
    pub results: Vec<ClaimRewardItem>,
    pub text: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct TaskGroup {
    pub label: String,
    pub task_ids: Vec<String>,
    pub active: bool,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct FetchRoomIdResult {
    pub room_id: i64,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct FetchTaskIdsResult {
    pub room_id: i64,
    pub groups: Vec<TaskGroup>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct FetchTaskIdsMode2Result {
    #[serde(default)]
    pub room_id: Option<i64>,
    pub groups: Vec<TaskGroup>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct GuiConfigValues {
    pub cookie: String,
    pub rooms_text: String,
    pub thread_count_text: String,
    pub reconnect_delay_text: String,
    pub task_ids_text: String,
    pub task_query_interval_text: String,
    pub notify_urls_text: String,
    pub notify_on_task_complete: bool,
    pub verbose: bool,
    pub auto_claim_rewards: bool,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ShutdownResult {
    pub closed: bool,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct UpdateCheckResult {
    /// 四选一：up_to_date / update_available / skipped / failed。
    /// **不要把它压回布尔值** —— 那样「网络失败」「GitHub 限流」「版本号不可比较」
    /// 就又会和「已是最新」混在一起，界面向用户撒谎。
    pub status: String,
    /// 面向用户的说明，失败与跳过时非空。
    /// **它必须保持短**：前端把它显示在标题栏的定宽胶囊里。字数预算只在
    /// 后端常量入口定义一份，这里不复述数字。
    pub message: String,
    /// 排障用的完整说明（HTTP 状态码、异常类型等）。前端只把它接进
    /// 胶囊的 title，**不进日志流** —— 这条链路是一次性返回值，
    /// 后端没有为它发射日志事件。
    pub detail: String,
    pub latest_version: String,
    pub release_url: String,
    pub download_url_domestic: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct BrowserDetection {
    pub available: Vec<String>,
    pub default: Option<String>,
    pub labels: std::collections::HashMap<String, String>,
}

/// 凡是要打印协议行或把业务错误交给前端时都先过这里。
/// 异常文本可能带完整 URL，query 里有 Cookie / token / benchmark 根密钥；
/// 去掉脱敏会让凭据跨进程落到 UI 与日志里。
fn safe_log_line(raw: &str) -> String {
    const MAX: usize = 200;
    let mut out = raw.to_string();
    for key in [
        "cookie",
        "sessdata",
        "bili_jct",
        "csrf",
        "token",
        "benchmark",
        "access_key",
        "corpsecret",
        "secret_key",
    ] {
        out = redact_key(&out, key);
    }
    if out.chars().count() > MAX {
        let truncated: String = out.chars().take(MAX).collect();
        format!("{}…（已截断，共 {} 字节）", truncated, raw.len())
    } else {
        out
    }
}

/// 把 `key=<值>` / `"key":"<值>"` 形态里 `<值>` 换成 ***（可多次出现）。
/// 键之后允许 `"key" : value` 这种 JSON 形态（引号 + 可选空白 + 冒号）；
/// 值的终止符分两种：JSON 形态取到配对收尾引号（Cookie 内部的 `;` `=` 不会被
/// 误截），查询串形态取到 `&` `?` 空白等分隔符。
fn redact_key(text: &str, key: &str) -> String {
    let lower = text.to_ascii_lowercase();
    let needle = key.to_ascii_lowercase();
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut copied = 0usize;
    let mut search_from = 0usize;

    while let Some(rel) = lower[search_from..].find(&needle) {
        let key_start = search_from + rel;
        let after_key = key_start + needle.len();

        // 前一字符是标识符字符或撇号时，这个 key 是更长 token 的一部分；
        // 前一字符是 `"` 要接受，那正是 JSON 键的开引号。
        let prev_ok = key_start == 0
            || !matches!(lower[..key_start].chars().next_back(), Some(c)
                if c.is_alphanumeric() || c == '_' || c == '\'');
        if !prev_ok {
            search_from = after_key;
            continue;
        }

        let mut i = after_key;
        while i < bytes.len() && (bytes[i] as char).is_whitespace() {
            i += 1;
        }
        if i < bytes.len() && (bytes[i] == b'"' || bytes[i] == b'\'') {
            i += 1;
            while i < bytes.len() && (bytes[i] as char).is_whitespace() {
                i += 1;
            }
        }
        if i >= bytes.len() || (bytes[i] != b'=' && bytes[i] != b':') {
            search_from = after_key;
            continue;
        }
        let is_json = bytes[i] == b':';
        i += 1;
        while i < bytes.len() && (bytes[i] as char).is_whitespace() {
            i += 1;
        }

        let mut quoted = false;
        if is_json && i < bytes.len() && (bytes[i] == b'"' || bytes[i] == b'\'') {
            quoted = true;
            i += 1;
        }

        let value_start = i;
        let value_end = if quoted {
            let mut j = i;
            let mut escaped = false;
            while j < bytes.len() {
                if escaped {
                    escaped = false;
                } else if bytes[j] == b'\\' {
                    escaped = true;
                } else if bytes[j] == b'"' {
                    break;
                }
                j += 1;
            }
            j
        } else {
            let mut j = i;
            while j < bytes.len() {
                let c = bytes[j];
                if c == b'"'
                    || c == b'\''
                    || c == b','
                    || c == b'}'
                    || c == b'&'
                    || c == b'?'
                    || (c as char).is_whitespace()
                {
                    break;
                }
                j += 1;
            }
            j
        };

        if value_end <= value_start {
            search_from = after_key;
            continue;
        }
        out.push_str(&text[copied..value_start]);
        out.push_str("***");
        copied = value_end;
        search_from = value_end;
    }

    if copied == 0 {
        return text.to_string();
    }
    out.push_str(&text[copied..]);
    out
}

/// 后端返回的业务错误统一转成前端熟悉的 Err(String)，并在此处再过一次脱敏。
async fn call(service: &AppService, command: &str, params: Value) -> Result<Value, String> {
    let resp = service.dispatch(command, params).await;
    match resp.get("error") {
        Some(error) if !error.is_null() => {
            let text = match error.as_str() {
                Some(text) => text.to_string(),
                None => error.to_string(),
            };
            Err(safe_log_line(&text))
        }
        _ => Ok(resp),
    }
}

fn parse<T: for<'de> Deserialize<'de>>(resp: Value, label: &str) -> Result<T, String> {
    serde_json::from_value(resp)
        .map_err(|error| format!("{label}: {}", safe_log_line(&error.to_string())))
}

/// 配置是唯一真值来源，前端会整体替换本地配置并在关窗时回写。
/// 严格解析缺字段与异构值，避免后端结构不符时静默覆盖成默认值。
fn parse_config_values(resp: &Value) -> Result<GuiConfigValues, String> {
    let text = |key: &str, fallback: &str| -> String {
        match resp.get(key) {
            Some(Value::String(value)) => value.clone(),
            Some(Value::Null) | None => fallback.to_string(),
            Some(other) => other.to_string(),
        }
    };
    let boolean = |key: &str, fallback: bool| -> bool {
        match resp.get(key) {
            Some(Value::Bool(value)) => *value,
            Some(Value::Null) | None => fallback,
            Some(_) => fallback,
        }
    };

    if !resp.is_object() {
        return Err("后端返回的配置不是对象，配置未加载".to_string());
    }

    Ok(GuiConfigValues {
        cookie: text("cookie", ""),
        rooms_text: text("rooms_text", ""),
        thread_count_text: text("thread_count_text", "60"),
        reconnect_delay_text: text("reconnect_delay_text", "8"),
        task_ids_text: text("task_ids_text", ""),
        task_query_interval_text: text("task_query_interval_text", "30"),
        notify_urls_text: text("notify_urls_text", ""),
        notify_on_task_complete: boolean("notify_on_task_complete", true),
        verbose: boolean("verbose", false),
        auto_claim_rewards: boolean("auto_claim_rewards", false),
    })
}

/// IPC 参数可由 WebView 任意构造；这里只接受绝对路径的 .json 文件。
fn validate_config_path(path: &str) -> Result<(), String> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Err("路径为空".to_string());
    }
    if trimmed.starts_with("\\\\") || trimmed.starts_with("//") {
        return Err("不接受网络共享路径".to_string());
    }
    if trimmed.contains("\\\\?\\") || trimmed.contains("\\\\.\\") {
        return Err("不接受设备路径".to_string());
    }
    let path = std::path::Path::new(trimmed);
    if !path.is_absolute() {
        return Err("只接受绝对路径".to_string());
    }
    let ext_ok = path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.eq_ignore_ascii_case("json"))
        .unwrap_or(false);
    if !ext_ok {
        return Err("配置文件必须是 .json 扩展名".to_string());
    }
    Ok(())
}

#[tauri::command]
pub async fn get_accounts(
    service: tauri::State<'_, Arc<AppService>>,
) -> Result<Vec<Account>, String> {
    let resp = call(service.as_ref(), "get_accounts", json!({})).await?;
    let accounts = resp
        .get("accounts")
        .and_then(Value::as_array)
        .ok_or("无效的响应")?;
    accounts
        .iter()
        // 空 id 会破坏前端选中态，宁可整个列表失败也不交出错误数据。
        .map(|item| {
            Ok(Account {
                id: item
                    .get("id")
                    .and_then(Value::as_str)
                    .ok_or("账号响应缺少 id 字段")?
                    .to_string(),
                remark: item
                    .get("remark")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                running: item
                    .get("running")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
            })
        })
        .collect()
}

#[tauri::command]
pub async fn add_account(
    cookie: String,
    service: tauri::State<'_, Arc<AppService>>,
) -> Result<Account, String> {
    let resp = call(service.as_ref(), "add_account", json!({ "cookie": cookie })).await?;
    Ok(Account {
        id: resp
            .get("id")
            .and_then(Value::as_str)
            .ok_or("添加账号响应缺少 id 字段")?
            .to_string(),
        remark: resp
            .get("remark")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        running: false,
    })
}

#[tauri::command]
pub async fn remove_account(
    account_id: String,
    service: tauri::State<'_, Arc<AppService>>,
) -> Result<(), String> {
    call(
        service.as_ref(),
        "remove_account",
        json!({ "account_id": account_id }),
    )
    .await?;
    Ok(())
}

#[tauri::command]
pub async fn rename_account(
    account_id: String,
    remark: String,
    service: tauri::State<'_, Arc<AppService>>,
) -> Result<Account, String> {
    let resp = call(
        service.as_ref(),
        "rename_account",
        json!({ "account_id": account_id, "remark": remark }),
    )
    .await?;
    Ok(Account {
        id: resp
            .get("id")
            .and_then(Value::as_str)
            .ok_or("重命名响应缺少 id 字段")?
            .to_string(),
        remark: resp
            .get("remark")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        running: resp
            .get("running")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    })
}

#[tauri::command]
pub async fn reorder_accounts(
    ordered_ids: Vec<String>,
    service: tauri::State<'_, Arc<AppService>>,
) -> Result<(), String> {
    call(
        service.as_ref(),
        "reorder_accounts",
        json!({ "ordered_ids": ordered_ids }),
    )
    .await?;
    Ok(())
}

#[tauri::command]
pub async fn start_miner(
    account_id: String,
    service: tauri::State<'_, Arc<AppService>>,
) -> Result<(), String> {
    call(
        service.as_ref(),
        "start_miner",
        json!({ "account_id": account_id }),
    )
    .await?;
    Ok(())
}

#[tauri::command]
pub async fn stop_miner(
    account_id: String,
    service: tauri::State<'_, Arc<AppService>>,
) -> Result<(), String> {
    call(
        service.as_ref(),
        "stop_miner",
        json!({ "account_id": account_id }),
    )
    .await?;
    Ok(())
}

#[tauri::command]
pub async fn get_account_status(
    account_id: String,
    service: tauri::State<'_, Arc<AppService>>,
) -> Result<AccountStatus, String> {
    let resp = call(
        service.as_ref(),
        "get_account_status",
        json!({ "account_id": account_id }),
    )
    .await?;

    let progress = resp.get("progress").and_then(|value| {
        if value.is_null() {
            return None;
        }
        Some(ProgressValues {
            cur: value.get("cur").and_then(Value::as_f64).unwrap_or(0.0),
            limit: value.get("limit").and_then(Value::as_f64).unwrap_or(0.0),
            // 浮点百分比用 as_i64 会取不到值而静默变 0，故先读浮点再取整。
            percent: value
                .get("percent")
                .and_then(Value::as_f64)
                .map(|number| number.round() as i32)
                .unwrap_or(0),
        })
    });
    let task_progress = resp
        .get("task_progress")
        .cloned()
        .filter(|value| !value.is_null())
        .map(serde_json::from_value)
        .transpose()
        .map_err(|error| format!("解析任务进度失败: {}", safe_log_line(&error.to_string())))?;

    Ok(AccountStatus {
        account_id: resp
            .get("account_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        running: resp
            .get("running")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        watch_time_seconds: resp
            .get("watch_time_seconds")
            .and_then(Value::as_u64)
            .unwrap_or(0),
        status_line: resp
            .get("status_line")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        task_progress,
        progress,
        login_invalidated: resp
            .get("login_invalidated")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    })
}

#[tauri::command]
pub async fn save_config(
    config: GuiConfigValues,
    service: tauri::State<'_, Arc<AppService>>,
) -> Result<GuiConfigValues, String> {
    // 后端直接回带落盘后的真实值，前端不必再发一次 load_config。
    let resp = call(service.as_ref(), "save_config", json!({ "config": config })).await?;
    parse_config_values(&resp)
}

#[tauri::command]
pub async fn load_config(
    service: tauri::State<'_, Arc<AppService>>,
) -> Result<GuiConfigValues, String> {
    let resp = call(service.as_ref(), "load_config", json!({})).await?;
    parse_config_values(&resp)
}

#[tauri::command]
pub async fn set_verbose(
    verbose: bool,
    service: tauri::State<'_, Arc<AppService>>,
) -> Result<(), String> {
    call(
        service.as_ref(),
        "set_verbose",
        json!({ "verbose": verbose }),
    )
    .await?;
    Ok(())
}

#[tauri::command]
pub async fn qr_login(service: tauri::State<'_, Arc<AppService>>) -> Result<QrChallenge, String> {
    let resp = call(service.as_ref(), "qr_login", json!({})).await?;
    parse(resp, "解析二维码响应失败")
}

#[tauri::command]
pub async fn qr_poll(
    qr_key: String,
    service: tauri::State<'_, Arc<AppService>>,
) -> Result<QrPollResult, String> {
    let resp = call(service.as_ref(), "qr_poll", json!({ "qr_key": qr_key })).await?;
    Ok(QrPollResult {
        status: resp
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("unscanned")
            .to_string(),
        cookie: resp
            .get("cookie")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
    })
}

#[tauri::command]
pub async fn qr_cancel(service: tauri::State<'_, Arc<AppService>>) -> Result<(), String> {
    call(service.as_ref(), "qr_cancel", json!({})).await?;
    Ok(())
}

#[tauri::command]
pub async fn browser_capture(
    service: tauri::State<'_, Arc<AppService>>,
    browser: Option<String>,
) -> Result<String, String> {
    let resp = call(
        service.as_ref(),
        "browser_capture",
        json!({ "browser": browser }),
    )
    .await?;
    Ok(resp
        .get("cookie")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string())
}

#[tauri::command]
pub async fn send_notification(
    title: String,
    body: String,
    notify_urls: Option<Vec<String>>,
    service: tauri::State<'_, Arc<AppService>>,
) -> Result<bool, String> {
    // 必须透传输入框里的 URL：缺省时后端才回落到上次保存的配置。
    let resp = call(
        service.as_ref(),
        "send_notification",
        json!({ "title": title, "body": body, "notify_urls": notify_urls }),
    )
    .await?;
    Ok(resp
        .get("success")
        .and_then(Value::as_bool)
        .unwrap_or(false))
}

#[tauri::command]
pub async fn claim_rewards(
    account_id: String,
    service: tauri::State<'_, Arc<AppService>>,
) -> Result<ClaimRewardsResult, String> {
    let resp = call(
        service.as_ref(),
        "claim_rewards",
        json!({ "account_id": account_id }),
    )
    .await?;
    let results = resp
        .get("results")
        .cloned()
        .map(serde_json::from_value)
        .transpose()
        .map_err(|error| format!("解析领取结果失败: {}", safe_log_line(&error.to_string())))?
        .unwrap_or_default();
    Ok(ClaimRewardsResult {
        success: resp
            .get("success")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        results,
        text: resp
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
    })
}

#[tauri::command]
pub async fn refresh_tasks(
    account_id: String,
    service: tauri::State<'_, Arc<AppService>>,
) -> Result<RefreshTasksResult, String> {
    let resp = call(
        service.as_ref(),
        "refresh_tasks",
        json!({ "account_id": account_id }),
    )
    .await?;
    let tasks = resp
        .get("tasks")
        .cloned()
        .map(serde_json::from_value)
        .transpose()
        .map_err(|error| format!("解析任务进度失败: {}", safe_log_line(&error.to_string())))?
        .unwrap_or_default();
    Ok(RefreshTasksResult {
        tasks,
        text: resp
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
    })
}

#[tauri::command]
pub async fn auto_fetch_room_id(
    service: tauri::State<'_, Arc<AppService>>,
    browser: Option<String>,
) -> Result<FetchRoomIdResult, String> {
    let resp = call(
        service.as_ref(),
        "auto_fetch_room_id",
        json!({ "browser": browser }),
    )
    .await?;
    parse(resp, "解析房间号失败")
}

#[tauri::command]
pub async fn auto_fetch_task_ids(
    room_id: i64,
    service: tauri::State<'_, Arc<AppService>>,
    browser: Option<String>,
) -> Result<FetchTaskIdsResult, String> {
    let resp = call(
        service.as_ref(),
        "auto_fetch_task_ids",
        json!({ "room_id": room_id, "browser": browser }),
    )
    .await?;
    parse(resp, "解析任务组失败")
}

#[tauri::command]
pub async fn auto_fetch_task_ids_mode2(
    room_id: Option<i64>,
    service: tauri::State<'_, Arc<AppService>>,
    browser: Option<String>,
) -> Result<FetchTaskIdsMode2Result, String> {
    let resp = call(
        service.as_ref(),
        "auto_fetch_task_ids_mode2",
        json!({ "room_id": room_id, "browser": browser }),
    )
    .await?;
    parse(resp, "解析任务组失败")
}

#[tauri::command]
pub async fn export_config(
    path: String,
    service: tauri::State<'_, Arc<AppService>>,
) -> Result<String, String> {
    validate_config_path(&path)?;
    let resp = call(service.as_ref(), "export_config", json!({ "path": path })).await?;
    Ok(resp
        .get("path")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string())
}

#[tauri::command]
pub async fn import_config(
    path: String,
    service: tauri::State<'_, Arc<AppService>>,
) -> Result<GuiConfigValues, String> {
    validate_config_path(&path)?;
    let resp = call(service.as_ref(), "import_config", json!({ "path": path })).await?;
    parse(resp, "解析配置失败")
}

#[tauri::command]
pub async fn sync_config_to_miners(
    service: tauri::State<'_, Arc<AppService>>,
) -> Result<(), String> {
    call(service.as_ref(), "sync_config_to_miners", json!({})).await?;
    Ok(())
}

#[tauri::command]
pub async fn shutdown(
    service: tauri::State<'_, Arc<AppService>>,
) -> Result<ShutdownResult, String> {
    // 透传后端实算的 closed：嗅探会话 3s 内未退出时为 false，
    // 硬编码 true 会让前端的残留告警成为永不可达的死代码。
    let resp = call(service.as_ref(), "shutdown", json!({})).await?;
    Ok(ShutdownResult {
        closed: resp.get("closed").and_then(Value::as_bool).unwrap_or(false),
    })
}

/// 更新页 URL 白名单：被劫持的更新源不能把用户导向钓鱼页，
/// 不合规时置空，前端退化为「仅提示版本号」。
const RELEASE_URL_ALLOWED_PREFIXES: &[&str] = &[
    "https://github.com/",
    "https://raw.githubusercontent.com/",
    "https://api.github.com/",
    "https://www.mikughost.fun/",
];

/// 两个下载入口共用，避免任一处漏掉白名单校验而放行任意域名。
fn allowed_download_url(raw: &str) -> String {
    if RELEASE_URL_ALLOWED_PREFIXES
        .iter()
        .any(|prefix| raw.starts_with(prefix))
    {
        raw.to_string()
    } else {
        String::new()
    }
}

#[tauri::command]
pub async fn get_build_channel(
    service: tauri::State<'_, Arc<AppService>>,
) -> Result<String, String> {
    let resp = call(service.as_ref(), "get_build_channel", json!({})).await?;
    resp.get("channel")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| "无效的渠道响应".to_string())
}

#[tauri::command]
pub async fn check_update(
    force: Option<bool>,
    service: tauri::State<'_, Arc<AppService>>,
) -> Result<UpdateCheckResult, String> {
    let resp = call(service.as_ref(), "check_update", json!({ "force": force })).await?;
    let raw_release = resp
        .get("release_url")
        .and_then(Value::as_str)
        .unwrap_or("");
    let raw_domestic = resp
        .get("download_url_domestic")
        .and_then(Value::as_str)
        .unwrap_or("");
    // 缺失状态说明链路有问题；这时报「已是最新」比报「检查失败」危险得多。
    let status = resp
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("failed")
        .to_string();
    Ok(UpdateCheckResult {
        status,
        message: resp
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        // 缺省为空串而不是把 message 复制过来：胶囊 title 会显示重复废话。
        detail: resp
            .get("detail")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        latest_version: resp
            .get("latest_version")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        release_url: allowed_download_url(raw_release),
        download_url_domestic: allowed_download_url(raw_domestic),
    })
}

#[tauri::command]
pub async fn detect_browsers(
    service: tauri::State<'_, Arc<AppService>>,
) -> Result<BrowserDetection, String> {
    let resp = call(service.as_ref(), "detect_browsers", json!({})).await?;
    Ok(BrowserDetection {
        available: resp
            .get("available")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default(),
        default: resp
            .get("default")
            .and_then(Value::as_str)
            .map(String::from),
        labels: resp
            .get("labels")
            .and_then(Value::as_object)
            .map(|object| {
                object
                    .iter()
                    .filter_map(|(key, value)| {
                        value.as_str().map(|text| (key.clone(), text.to_string()))
                    })
                    .collect()
            })
            .unwrap_or_default(),
    })
}

#[cfg(test)]
#[cfg(test)]
mod log_redaction_tests {
    use super::redact_key;
    use super::safe_log_line;

    #[test]
    fn redacts_cookie_in_json_response() {
        // qr_poll 成功响应的真实形态：cookie 里含分号与等号
        let raw = r#"{"status":"success","cookie":"SESSDATA=abc123; bili_jct=def456"}"#;
        let out = safe_log_line(raw);
        assert!(!out.contains("abc123"), "SESSDATA 值泄漏: {}", out);
        assert!(!out.contains("def456"), "bili_jct 值泄漏: {}", out);
        assert!(out.contains("cookie"), "键名应保留: {}", out);
        assert!(out.contains("***"), "值应被整体替换: {}", out);
    }

    #[test]
    fn redacts_benchmark_query_param() {
        // x25Kn 的 HMAC 根密钥走 benchmark 查询参数
        let raw =
            "GET https://api.live.bilibili.com/xlive/x25kn?benchmark=SECRET123&room=123 HTTP/1.1";
        let out = safe_log_line(raw);
        assert!(!out.contains("SECRET123"), "benchmark 根密钥泄漏: {}", out);
        assert!(out.contains("room=123"), "非敏感参数应保留: {}", out);
    }

    #[test]
    fn redacts_corpsecret() {
        let raw = r#"{"error":"企业微信 gettoken 失败: https://qyapi.weixin.qq.com/cgi-bin/gettoken?corpsecret=TOPSECRET"}"#;
        let out = safe_log_line(raw);
        assert!(!out.contains("TOPSECRET"), "corpsecret 泄漏: {}", out);
    }

    #[test]
    fn truncates_long_lines() {
        let raw = "x".repeat(5000);
        let out = safe_log_line(&raw);
        assert!(out.contains("已截断"), "长行未标注截断");
        assert!(
            out.chars().count() < 300,
            "截断后仍过长: {}",
            out.chars().count()
        );
    }

    #[test]
    fn does_not_match_substrings_of_other_keys() {
        // tokenize 不应被当成 token
        let out = redact_key(r#"{"tokenize":"abcdef"}"#, "token");
        assert!(
            out.contains("abcdef"),
            "键边界判断错误，误伤了别的键: {}",
            out
        );
    }

    #[test]
    fn idempotent_on_already_redacted() {
        // 值用 LEAF 而非 secret（后者是键名 cookie/secret_key 的子串，
        // 会让断言产生假阳性）
        let raw = r#"{"cookie":"LEAF"}"#;
        let once = safe_log_line(raw);
        let twice = safe_log_line(&once);
        assert!(!once.contains("LEAF"), "一次脱敏后仍泄漏: {}", once);
        assert!(!twice.contains("LEAF"), "二次脱敏后仍泄漏: {}", twice);
        assert!(once.contains(r#""cookie":"***""#), "形态异常: {}", once);
    }
}
