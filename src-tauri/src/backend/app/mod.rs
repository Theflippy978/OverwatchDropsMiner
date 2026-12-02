//! 命令业务层：27 个命令的实现、共享状态与账号轮询。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock, RwLockReadGuard, RwLockWriteGuard};

use serde_json::{json, Value};
use tokio::time::{sleep, Duration};

use super::accounts::AccountStore;
use super::client::core::BilibiliClient;
use super::client::qr_login::QrLoginApi;
use super::config::MinerConfig;
use super::constants::{
    MAX_TOTAL_CONNECTIONS, RECONNECT_DELAY_DEFAULT_SECONDS, RECONNECT_DELAY_MAX_SECONDS,
    RECONNECT_DELAY_MIN_SECONDS, TASK_QUERY_INTERVAL_DEFAULT_SECONDS,
    TASK_QUERY_INTERVAL_MAX_SECONDS, TASK_QUERY_INTERVAL_MIN_SECONDS, THREAD_COUNT_DEFAULT,
    THREAD_COUNT_MIN,
};
use super::error::AppErr;
use super::logging;
use super::miner::manager::AccountMinerManager;
use super::miner::worker_controller::PollResult;
use super::paths::get_config_dir;
use super::sanitize::sanitize_exception_text;
use super::sniff::browser_sniffer::{SniffGuard, SniffSession};
use super::utils::{parse_room_ids, parse_task_ids, parse_url_list, py_truthy};

pub mod account_cmds;
pub mod config_cmds;
pub mod miner_cmds;
pub mod misc_cmds;
pub mod qr_cmds;
pub mod sniff_cmds;
pub mod task_cmds;

/// 运行期配置；`thread_count` 等数值只在读取与保存路径上钳制。
#[derive(Clone, Debug)]
pub struct ConfigData {
    pub room_ids: Vec<i64>,
    pub thread_count: i32,
    pub reconnect_delay_seconds: i32,
    pub task_ids: Vec<String>,
    pub task_query_interval_seconds: i32,
    pub notify_urls: Vec<String>,
    pub notify_on_task_complete: bool,
    pub auto_claim_rewards: bool,
    pub verbose: bool,
}

impl Default for ConfigData {
    fn default() -> Self {
        Self {
            room_ids: vec![23612045],
            thread_count: THREAD_COUNT_DEFAULT,
            reconnect_delay_seconds: RECONNECT_DELAY_DEFAULT_SECONDS,
            task_ids: Vec::new(),
            task_query_interval_seconds: TASK_QUERY_INTERVAL_DEFAULT_SECONDS,
            notify_urls: Vec::new(),
            notify_on_task_complete: true,
            auto_claim_rewards: false,
            verbose: false,
        }
    }
}

struct QrSession {
    api: Option<Arc<QrLoginApi>>,
    key: String,
}

pub struct AppService {
    pub store: Arc<AccountStore>,
    pub miners: Arc<AccountMinerManager>,
    pub config: Arc<RwLock<ConfigData>>,
    pub progress: Mutex<HashMap<String, (f64, f64)>>,
    pub last_running: Mutex<HashMap<String, bool>>,
    config_path: PathBuf,
    qr: Mutex<QrSession>,
    sniff_guard: SniffGuard,
    sniff_session: Mutex<Option<SniffSession>>,
    poll_stop: Arc<AtomicBool>,
}

fn read_config(lock: &RwLock<ConfigData>) -> RwLockReadGuard<'_, ConfigData> {
    lock.read().unwrap_or_else(|error| error.into_inner())
}

fn write_config(lock: &RwLock<ConfigData>) -> RwLockWriteGuard<'_, ConfigData> {
    lock.write().unwrap_or_else(|error| error.into_inner())
}

pub fn param_str(params: &Value, key: &str) -> String {
    params
        .get(key)
        .map(super::utils::py_str)
        .unwrap_or_default()
}

pub fn param_bool(params: &Value, key: &str, default: bool) -> bool {
    params.get(key).map(py_truthy).unwrap_or(default)
}

pub fn str_value(value: Option<&Value>, default: &str) -> String {
    value
        .map(super::utils::py_str)
        .unwrap_or_else(|| default.to_string())
}

pub fn clamp_int(value: Option<&Value>, default: i32, min: i32, max: i32) -> i32 {
    let parsed = match value {
        None | Some(Value::Null) => default,
        Some(Value::Bool(flag)) => i32::from(*flag),
        Some(Value::Number(number)) => number
            .as_f64()
            .map(|number| number as i32)
            .unwrap_or(default),
        Some(Value::String(text)) => match text.trim().parse::<i64>() {
            Ok(number) => number as i32,
            Err(_) => default,
        },
        Some(Value::Array(_) | Value::Object(_)) => default,
    };
    parsed.clamp(min, max)
}

/// 异步超时与 httpx 异常的展示文案：空消息必须兜底类名，且文本含完整 URL 时先脱敏。
pub fn safe_error(error: &AppErr) -> String {
    if matches!(error.class(), "TimeoutError" | "asyncio.TimeoutError") {
        return "请求超时".to_string();
    }
    let text = sanitize_exception_text(&error.message);
    if text.trim().is_empty() {
        error.class().to_string()
    } else {
        text
    }
}

pub fn safe_error_text(text: impl AsRef<str>, class: &str) -> String {
    let cleaned = sanitize_exception_text(text);
    if cleaned.trim().is_empty() {
        class.to_string()
    } else {
        cleaned
    }
}

impl AppService {
    pub fn new() -> Arc<Self> {
        logging::install_warning_sink();
        let config_path = get_config_dir().join("config.json");
        let config = Arc::new(RwLock::new(ConfigData::default()));
        let miners = {
            let config = Arc::clone(&config);
            Arc::new(AccountMinerManager::new(
                Box::new(move |cookie| Self::build_config(&config, cookie)),
                Some(logging::miner_log_sink()),
            ))
        };
        let service = Arc::new(Self {
            store: Arc::new(AccountStore::new()),
            miners,
            config,
            progress: Mutex::new(HashMap::new()),
            last_running: Mutex::new(HashMap::new()),
            config_path,
            qr: Mutex::new(QrSession {
                api: None,
                key: String::new(),
            }),
            sniff_guard: SniffGuard::new(),
            sniff_session: Mutex::new(None),
            poll_stop: Arc::new(AtomicBool::new(false)),
        });
        service.load_config_file();
        service
    }

    pub fn build_config(config: &RwLock<ConfigData>, cookie: &str) -> MinerConfig {
        let data = read_config(config);
        MinerConfig {
            cookie: cookie.to_string(),
            room_ids: data.room_ids.clone(),
            thread_count: data.thread_count,
            reconnect_delay_seconds: data.reconnect_delay_seconds,
            task_ids: data.task_ids.clone(),
            task_query_interval_seconds: data.task_query_interval_seconds,
            notify_urls: data.notify_urls.clone(),
            notify_on_task_complete: data.notify_on_task_complete,
        }
    }

    pub fn apply_verbose(&self, verbose: bool) {
        logging::set_verbose(verbose);
    }

    /// 启动 200ms 账号轮询：仅状态真正变化时推事件，停止由 poll_stop 控制。
    pub fn start_poll_loop(self: &Arc<Self>) {
        let service = Arc::clone(self);
        let stop = Arc::clone(&self.poll_stop);
        tokio::spawn(async move {
            while !stop.load(Ordering::Relaxed) {
                service.poll_once();
                sleep(Duration::from_millis(200)).await;
            }
        });
    }

    fn poll_once(&self) {
        let states = self.miners.shutdown_states();
        if states.is_empty() {
            return;
        }
        let existing: std::collections::HashSet<String> = self
            .store
            .list_accounts()
            .into_iter()
            .map(|account| account.id)
            .collect();
        for (account_id, state) in &states {
            let result = self.miners.poll_shutdown(account_id);
            if result == PollResult::Stopped && !existing.contains(account_id) {
                self.miners.discard_session(account_id);
            }
            let mut running = state == "running";
            if result == PollResult::Stopped {
                running = false;
            }
            let mut last = self.last_running.lock().unwrap_or_else(|e| e.into_inner());
            if last.get(account_id) == Some(&running) {
                continue;
            }
            last.insert(account_id.clone(), running);
            logging::emit_event(
                "account-state-changed",
                json!({ "account_id": account_id, "running": running }),
            );
        }
        if let Ok(mut last) = self.last_running.lock() {
            last.retain(|account_id, _| states.contains_key(account_id));
        }
    }

    /// 探测身份共用；uid 缺失时仍回填 uname，调用方据此区分两种失败归因。
    pub async fn probe_identity(&self, cookie: &str, timeout: f64) -> (bool, String, String) {
        let mut last_error = String::new();
        let mut last_uname = String::new();
        let mut last_type = String::new();
        for attempt in 0..2 {
            let client = BilibiliClient::new(cookie, logging::client_log_sink());
            match tokio::time::timeout(Duration::from_secs_f64(timeout), client.get_self_info())
                .await
            {
                Ok(Ok((uid, uname))) => {
                    last_uname = uname.clone();
                    last_type = "tuple".to_string();
                    if let Some(_uid) = uid {
                        return (true, uname, String::new());
                    }
                    last_error = "Cookie 已失效或未登录".to_string();
                    if attempt == 0 {
                        sleep(Duration::from_secs(1)).await;
                    }
                }
                Ok(Err(error)) => {
                    last_error = safe_error(&error);
                    last_type = error.class().to_string();
                    if attempt == 0 {
                        sleep(Duration::from_secs(1)).await;
                    }
                }
                Err(_) => {
                    last_error = "请求超时".to_string();
                    last_type = "TimeoutError".to_string();
                    if attempt == 0 {
                        sleep(Duration::from_secs(1)).await;
                    }
                }
            }
        }
        if last_error == "Cookie 已失效或未登录" && !last_uname.is_empty() {
            // uname 必须回填：调用方按「uname 非空」区分错误归因，置空会把这条
            // 独立归因套上「无法获取用户信息」前缀，用户看到两层叠字。
            return (
                false,
                last_uname.clone(),
                format!("已识别用户 {last_uname} 但用户 ID 缺失（{last_type}）"),
            );
        }
        (false, String::new(), last_error)
    }

    pub(crate) fn resolve_task_context(
        &self,
        account_id: &str,
    ) -> Result<(String, Vec<String>), Value> {
        if account_id.is_empty() {
            return Err(json!({ "error": "账号 ID 不能为空" }));
        }
        let Some(account) = self.store.get(account_id) else {
            return Err(json!({ "error": "账号不存在" }));
        };
        let cookie = account.try_cookie().unwrap_or_default().trim().to_string();
        if cookie.is_empty() {
            return Err(json!({ "error": "该账号缺少 Cookie，请重新登录" }));
        }
        let task_ids: Vec<String> = read_config(&self.config)
            .task_ids
            .iter()
            .map(|task_id| task_id.trim().to_string())
            .filter(|task_id| !task_id.is_empty())
            .collect();
        if task_ids.is_empty() {
            return Err(json!({ "error": "未填写任务 ID，请先在配置中填写" }));
        }
        Ok((cookie, task_ids))
    }

    pub(crate) fn load_config_file(&self) {
        let Ok(data) = super::config::load_config_data(&self.config_path) else {
            return;
        };
        let room_ids = {
            let structured = data
                .get("room_ids")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|item| item.as_i64())
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            if structured.is_empty() {
                let text = str_value(data.get("rooms_text"), "");
                parse_room_ids(&text).unwrap_or_default()
            } else {
                structured
            }
        };
        let task_ids = {
            let structured = data
                .get("task_ids")
                .and_then(Value::as_array)
                .map(|items| items.iter().map(super::utils::py_str).collect::<Vec<_>>())
                .unwrap_or_default();
            if structured.is_empty() {
                parse_task_ids(&str_value(data.get("task_ids_text"), ""))
            } else {
                structured
            }
        };
        let notify_urls = {
            let structured = data
                .get("notify_urls")
                .and_then(Value::as_array)
                .map(|items| items.iter().map(super::utils::py_str).collect::<Vec<_>>())
                .unwrap_or_default();
            if structured.is_empty() {
                parse_url_list(&str_value(data.get("notify_urls_text"), ""))
            } else {
                structured
            }
        };
        let next = ConfigData {
            room_ids,
            thread_count: clamp_int(
                data.get("thread_count"),
                THREAD_COUNT_DEFAULT,
                THREAD_COUNT_MIN,
                MAX_TOTAL_CONNECTIONS,
            ),
            reconnect_delay_seconds: clamp_int(
                data.get("reconnect_delay_seconds"),
                RECONNECT_DELAY_DEFAULT_SECONDS,
                RECONNECT_DELAY_MIN_SECONDS,
                RECONNECT_DELAY_MAX_SECONDS,
            ),
            task_ids,
            task_query_interval_seconds: clamp_int(
                data.get("task_query_interval_seconds"),
                TASK_QUERY_INTERVAL_DEFAULT_SECONDS,
                TASK_QUERY_INTERVAL_MIN_SECONDS,
                TASK_QUERY_INTERVAL_MAX_SECONDS,
            ),
            notify_urls,
            notify_on_task_complete: data
                .get("notify_on_task_complete")
                .map(py_truthy)
                .unwrap_or(true),
            auto_claim_rewards: data
                .get("auto_claim_rewards")
                .map(py_truthy)
                .unwrap_or(false),
            verbose: data.get("verbose").map(py_truthy).unwrap_or(false),
        };
        let verbose = next.verbose;
        *write_config(&self.config) = next;
        self.apply_verbose(verbose);
    }

    pub(crate) fn save_config_file(&self) -> Result<(), String> {
        let data = read_config(&self.config).clone();
        // 任务 ID 每天不同，重启后需重新获取，不写入持久配置。
        let config = MinerConfig {
            cookie: String::new(),
            room_ids: data.room_ids,
            thread_count: data.thread_count,
            reconnect_delay_seconds: data.reconnect_delay_seconds,
            task_ids: Vec::new(),
            task_query_interval_seconds: data.task_query_interval_seconds,
            notify_urls: data.notify_urls,
            notify_on_task_complete: data.notify_on_task_complete,
        };
        let payload =
            super::config::build_config_payload(&config, data.verbose, data.auto_claim_rewards);
        super::config::save_config_data(&self.config_path, &payload)
    }

    pub(crate) fn config_payload(&self, include_task_ids: bool) -> Value {
        let data = read_config(&self.config).clone();
        let config = MinerConfig {
            cookie: String::new(),
            room_ids: data.room_ids,
            thread_count: data.thread_count,
            reconnect_delay_seconds: data.reconnect_delay_seconds,
            task_ids: if include_task_ids {
                data.task_ids
            } else {
                Vec::new()
            },
            task_query_interval_seconds: data.task_query_interval_seconds,
            notify_urls: data.notify_urls,
            notify_on_task_complete: data.notify_on_task_complete,
        };

        super::config::build_config_payload(&config, data.verbose, data.auto_claim_rewards)
    }

    pub(crate) fn config_response(&self) -> Value {
        let data = read_config(&self.config);
        json!({
            "cookie": "",
            "rooms_text": data.room_ids.iter().map(|id| id.to_string()).collect::<Vec<_>>().join(","),
            "thread_count_text": data.thread_count.to_string(),
            "reconnect_delay_text": data.reconnect_delay_seconds.to_string(),
            "task_ids_text": data.task_ids.join(","),
            "task_query_interval_text": data.task_query_interval_seconds.to_string(),
            "notify_urls_text": data.notify_urls.join(","),
            "notify_on_task_complete": data.notify_on_task_complete,
            "verbose": data.verbose,
            "auto_claim_rewards": data.auto_claim_rewards,
        })
    }

    pub(crate) fn close_qr(&self) {
        let session = {
            let mut qr = self.qr.lock().unwrap_or_else(|error| error.into_inner());
            std::mem::replace(
                &mut *qr,
                QrSession {
                    api: None,
                    key: String::new(),
                },
            )
        };
        drop(session.api);
    }

    pub(crate) fn set_qr(&self, api: QrLoginApi, key: String) {
        let mut qr = self.qr.lock().unwrap_or_else(|error| error.into_inner());
        qr.api = Some(Arc::new(api));
        qr.key = key;
    }

    pub(crate) fn qr_session(&self) -> (Option<Arc<QrLoginApi>>, String) {
        let qr = self.qr.lock().unwrap_or_else(|error| error.into_inner());
        (qr.api.clone(), qr.key.clone())
    }

    pub(crate) fn sniff(&self) -> &SniffGuard {
        &self.sniff_guard
    }

    pub(crate) fn set_sniff_session(&self, session: Option<SniffSession>) {
        *self.sniff_session.lock().unwrap_or_else(|e| e.into_inner()) = session;
    }

    pub(crate) fn take_sniff_session(&self) -> Option<SniffSession> {
        self.sniff_session
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
    }

    pub(crate) fn stop_polling(&self) {
        self.poll_stop.store(true, Ordering::Relaxed);
    }

    pub async fn dispatch(&self, command: &str, params: Value) -> Value {
        match command {
            "get_accounts" => self.get_accounts().await,
            "add_account" => self.add_account(&params).await,
            "remove_account" => self.remove_account(&params).await,
            "rename_account" => self.rename_account(&params).await,
            "reorder_accounts" => self.reorder_accounts(&params).await,
            "start_miner" => self.start_miner(&params).await,
            "stop_miner" => self.stop_miner(&params).await,
            "get_account_status" => self.get_account_status(&params).await,
            "save_config" => self.save_config(&params).await,
            "load_config" => self.load_config().await,
            "set_verbose" => self.set_verbose(&params).await,
            "qr_login" => self.qr_login().await,
            "qr_poll" => self.qr_poll(&params).await,
            "qr_cancel" => self.qr_cancel().await,
            "browser_capture" => self.browser_capture(&params).await,
            "claim_rewards" => self.claim_rewards(&params).await,
            "refresh_tasks" => self.refresh_tasks(&params).await,
            "send_notification" => self.send_notification(&params).await,
            "auto_fetch_room_id" => self.auto_fetch_room_id(&params).await,
            "auto_fetch_task_ids" => self.auto_fetch_task_ids(&params).await,
            "auto_fetch_task_ids_mode2" => self.auto_fetch_task_ids_mode2(&params).await,
            "export_config" => self.export_config(&params).await,
            "import_config" => self.import_config(&params).await,
            "sync_config_to_miners" => self.sync_config_to_miners().await,
            "shutdown" => self.shutdown().await,
            "check_update" => self.check_update(&params).await,
            "get_build_channel" => self.get_build_channel().await,
            "detect_browsers" => self.detect_browsers().await,
            _ => json!({ "error": format!("未知命令: {command}") }),
        }
    }
}
