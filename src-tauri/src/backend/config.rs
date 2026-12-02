//! 配置结构、硬边界校验与 config.json 的读写（文本字段与结构化数据互转）。

use std::fs::{self, File};
use std::io::Write;
use std::path::Path;

use serde_json::{json, Value};

use super::constants::{
    MAX_TOTAL_CONNECTIONS, RECONNECT_DELAY_DEFAULT_SECONDS, RECONNECT_DELAY_MAX_SECONDS,
    TASK_QUERY_INTERVAL_DEFAULT_SECONDS, TASK_QUERY_INTERVAL_MAX_SECONDS,
};

#[derive(Debug, Clone)]
pub struct MinerConfig {
    pub cookie: String,
    pub room_ids: Vec<i64>,
    pub thread_count: i32,
    pub reconnect_delay_seconds: i32,
    pub task_ids: Vec<String>,
    pub task_query_interval_seconds: i32,
    pub notify_urls: Vec<String>,
    pub notify_on_task_complete: bool,
}

impl Default for MinerConfig {
    fn default() -> Self {
        Self {
            cookie: String::new(),
            room_ids: Vec::new(),
            // 1 是结构体自身的缺省值，60 是从文本配置读取时的钳制默认，语义不同。
            thread_count: 1,
            reconnect_delay_seconds: RECONNECT_DELAY_DEFAULT_SECONDS,
            task_ids: Vec::new(),
            task_query_interval_seconds: TASK_QUERY_INTERVAL_DEFAULT_SECONDS,
            notify_urls: Vec::new(),
            notify_on_task_complete: true,
        }
    }
}

impl MinerConfig {
    pub fn validate(&self) -> Result<(), String> {
        if self.cookie.trim().is_empty() {
            return Err("cookie 不能为空".to_string());
        }
        if self.room_ids.is_empty() {
            return Err("room_ids 不能为空".to_string());
        }
        if self.room_ids.iter().any(|room_id| *room_id <= 0) {
            return Err("room_ids 中存在非法房间号".to_string());
        }
        if self.thread_count <= 0 {
            return Err("thread_count 必须大于 0".to_string());
        }
        if self.thread_count > MAX_TOTAL_CONNECTIONS {
            return Err(format!("线程数不能超过 {MAX_TOTAL_CONNECTIONS}"));
        }
        if self.room_ids.len() as i64 * self.thread_count as i64 > MAX_TOTAL_CONNECTIONS as i64 {
            return Err(format!(
                "总连接数（房间数 × 线程数）不能超过 {MAX_TOTAL_CONNECTIONS}"
            ));
        }
        if self.reconnect_delay_seconds <= 0 {
            return Err("reconnect_delay_seconds 必须大于 0".to_string());
        }
        if self.reconnect_delay_seconds > RECONNECT_DELAY_MAX_SECONDS {
            return Err(format!(
                "reconnect_delay_seconds 不能超过 {RECONNECT_DELAY_MAX_SECONDS}"
            ));
        }
        // 只判硬边界，不判下限：还有一条构造路径传的是用户配置原值，
        // 加下限会让本来能跑的旧配置突然报错；下限由读取时的钳制点负责。
        if self.task_query_interval_seconds <= 0 {
            return Err("task_query_interval_seconds 必须大于 0".to_string());
        }
        if self.task_query_interval_seconds > TASK_QUERY_INTERVAL_MAX_SECONDS {
            return Err(format!(
                "task_query_interval_seconds 不能超过 {TASK_QUERY_INTERVAL_MAX_SECONDS}"
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone)]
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

// 配置来自用户手工编辑的 JSON，键可能存在但值为任意 JSON 类型；布尔判定按
// 「假值（false/0/空串/空容器/null）为假」处理，否则一个空串会把开关意外打开。
fn py_bool(value: Option<&Value>, default: bool) -> bool {
    match value {
        None => default,
        Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|x| x != 0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

fn py_str(value: Option<&Value>, default: &str) -> String {
    // 配置值与接口字段必须走同一套字符串化口径，否则容器在一处渲染成 JSON、在另一处渲染成 repr。
    value
        .map(super::utils::py_str)
        .unwrap_or_else(|| default.to_string())
}

// 这些字段在配置里只会是数组；非数组形态在读取侧本就无意义，按空串处理好过
// 把字符串的每个字符当成一个房间号或任务 ID 拼回去。
fn py_join(value: Option<&Value>) -> String {
    match value {
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| py_str(Some(item), ""))
            .collect::<Vec<_>>()
            .join(","),
        _ => String::new(),
    }
}

pub fn load_config_data(path: &Path) -> Result<Value, String> {
    let text = fs::read_to_string(path).map_err(|e| e.to_string())?;
    let payload: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    if !payload.is_object() {
        return Err("配置文件必须是 JSON 对象".to_string());
    }
    Ok(payload)
}

pub fn values_from_config_data(data: &Value) -> GuiConfigValues {
    GuiConfigValues {
        cookie: py_str(data.get("cookie"), ""),
        rooms_text: py_join(data.get("room_ids")),
        thread_count_text: py_str(data.get("thread_count"), "1"),
        reconnect_delay_text: py_str(
            data.get("reconnect_delay_seconds"),
            &RECONNECT_DELAY_DEFAULT_SECONDS.to_string(),
        ),
        task_ids_text: py_join(data.get("task_ids")),
        task_query_interval_text: py_str(
            data.get("task_query_interval_seconds"),
            &TASK_QUERY_INTERVAL_DEFAULT_SECONDS.to_string(),
        ),
        notify_urls_text: py_join(data.get("notify_urls")),
        notify_on_task_complete: py_bool(data.get("notify_on_task_complete"), true),
        auto_claim_rewards: py_bool(data.get("auto_claim_rewards"), false),
        verbose: py_bool(data.get("verbose"), false),
    }
}

pub fn build_config_payload(
    config: &MinerConfig,
    verbose: bool,
    auto_claim_rewards: bool,
) -> Value {
    json!({
        "cookie": config.cookie,
        "room_ids": config.room_ids,
        "thread_count": config.thread_count,
        "reconnect_delay_seconds": config.reconnect_delay_seconds,
        "task_ids": config.task_ids,
        "task_query_interval_seconds": config.task_query_interval_seconds,
        "notify_urls": config.notify_urls,
        "notify_on_task_complete": config.notify_on_task_complete,
        "auto_claim_rewards": auto_claim_rewards,
        "verbose": verbose,
    })
}

pub fn save_config_data(path: &Path, data: &Value) -> Result<(), String> {
    // Windows 文本模式下 LF 会被展开成 CRLF，这里直接写 CRLF 保证落盘字节一致。
    let payload = serde_json::to_string_pretty(data)
        .map_err(|e| e.to_string())?
        .replace('\n', "\r\n");
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| "配置文件路径无效".to_string())?;
    let tmp_path = path.with_file_name(format!("{name}.tmp{}", std::process::id()));

    let result = (|| -> Result<(), String> {
        let mut file = File::create(&tmp_path).map_err(|e| e.to_string())?;
        file.write_all(payload.as_bytes())
            .map_err(|e| e.to_string())?;
        // 写完立即 fsync：中途崩溃留下的截断 JSON 往往是用户唯一的配置副本。
        file.sync_all().map_err(|e| e.to_string())?;
        drop(file);
        fs::rename(&tmp_path, path).map_err(|e| e.to_string())?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    result
}
