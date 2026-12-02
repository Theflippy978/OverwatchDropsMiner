//! 嗅探命令：Cookie 捕获、房间号与任务 ID 的浏览器获取、浏览器探测。

use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

use super::AppService;
use crate::backend::constants::BROWSER_SNIFF_ROOM_START_URL;
use crate::backend::logging::{self, Level};
use crate::backend::sniff::browser_sniffer::sniff_timeout;
use crate::backend::sniff::browser_sniffer::{
    select_login_cookies, start_browser_sniff, wait_sniff_done, SniffCallbacks, SniffLogLevel,
    SniffLogger, SniffSignals, SniffStartOptions,
};
use crate::backend::sniff::browser_utils::{
    available_browsers, browser_label, extract_room_id_from_live_url,
};
use crate::backend::utils::{extract_bili_live_task_groups, is_zero_code, py_str, py_truthy};

struct SniffLogBridge;

impl SniffLogger for SniffLogBridge {
    fn log(&self, level: SniffLogLevel, message: &str) {
        let mapped = match level {
            SniffLogLevel::Error => Level::Error,
            SniffLogLevel::Warning => Level::Warning,
            SniffLogLevel::Info => Level::Info,
            SniffLogLevel::Debug => Level::Debug,
        };
        logging::emit(mapped, message);
    }
}

fn normalize_task_groups(groups: &Value) -> Vec<Value> {
    let Some(items) = groups.as_array() else {
        return Vec::new();
    };
    let mut normalized = Vec::new();
    for group in items {
        if !group.is_object() {
            continue;
        }
        let task_ids: Vec<String> = group
            .get("task_ids")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|item| py_str(item).trim().to_string())
                    .filter(|item| !item.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        if task_ids.is_empty() {
            continue;
        }
        let label = group
            .get("label")
            .map(py_str)
            .unwrap_or_default()
            .trim()
            .to_string();
        normalized.push(json!({
            "label": if label.is_empty() { "任务组" } else { &label },
            "task_ids": task_ids,
            "active": group.get("active").map(py_truthy).unwrap_or(false),
        }));
    }
    normalized
}

fn finish(result: &Arc<Mutex<Option<Value>>>, signals: &SniffSignals, payload: Value) {
    if signals.done.is_set() {
        return;
    }
    if let Ok(mut boxed) = result.lock() {
        *boxed = Some(payload);
    }
    signals.done.set();
}

#[cfg(windows)]
fn detect_default_browser() -> Option<String> {
    use windows::core::PCWSTR;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ,
        REG_VALUE_TYPE,
    };

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn u16_slice(bytes: &[u8]) -> &[u16] {
        // 注册表返回 UTF-16 字节流，长度字段按字节计数。
        unsafe { std::slice::from_raw_parts(bytes.as_ptr() as *const u16, bytes.len() / 2) }
    }

    let mut progids: Vec<String> = Vec::new();
    for scheme in ["https", "http"] {
        let subkey = wide(&format!(
            r"Software\Microsoft\Windows\Shell\Associations\UrlAssociations\{}\UserChoice",
            scheme
        ));
        let value_name = wide("ProgId");
        unsafe {
            let mut hkey = HKEY::default();
            if RegOpenKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(subkey.as_ptr()),
                0,
                KEY_READ,
                &mut hkey,
            )
            .is_err()
            {
                continue;
            }
            let mut kind = REG_VALUE_TYPE::default();
            let mut len = 0u32;
            if RegQueryValueExW(
                hkey,
                PCWSTR(value_name.as_ptr()),
                None,
                Some(&mut kind),
                None,
                Some(&mut len),
            )
            .is_err()
            {
                let _ = RegCloseKey(hkey);
                continue;
            }
            let mut buffer = vec![0u8; len as usize];
            let queried = RegQueryValueExW(
                hkey,
                PCWSTR(value_name.as_ptr()),
                None,
                Some(&mut kind),
                Some(buffer.as_mut_ptr()),
                Some(&mut len),
            );
            let _ = RegCloseKey(hkey);
            if queried.is_ok() {
                progids.push(
                    String::from_utf16_lossy(u16_slice(&buffer[..len as usize])).to_lowercase(),
                );
            }
        }
    }
    for progid in progids {
        if progid.contains("chrome") && !progid.contains("edge") {
            return Some("chrome".to_string());
        }
        if progid.contains("edge") || progid.contains("msedge") {
            return Some("edge".to_string());
        }
    }
    None
}

#[cfg(not(windows))]
fn detect_default_browser() -> Option<String> {
    None
}

impl AppService {
    /// 三种嗅探共用的生命周期：占用单会话、等结果、finally 先 cancel 再放行。
    async fn drive_sniff(
        &self,
        options: SniffStartOptions,
        make_callbacks: impl FnOnce(SniffSignals) -> SniffCallbacks,
        timeout_error: &str,
    ) -> Option<Value> {
        if !self.sniff().try_acquire() {
            return Some(json!({ "error": "已有另一个自动获取任务在运行，请稍后再试" }));
        }
        let signals = SniffSignals::new();
        let callbacks = make_callbacks(signals.clone());
        let session = start_browser_sniff(
            options,
            callbacks,
            Arc::new(SniffLogBridge),
            signals.clone(),
        );
        self.set_sniff_session(Some(session));
        let outcome = if wait_sniff_done(&signals, sniff_timeout()).await {
            None
        } else {
            Some(json!({ "error": timeout_error.to_string() }))
        };
        // 绝不 join 嗅探任务：浏览器退出有秒级延迟，join 会拖垮其它 IPC。
        if let Some(session) = self.take_sniff_session() {
            session.cancel();
            self.sniff().release();
            drop(session);
        } else {
            self.sniff().release();
        }
        outcome
    }

    pub async fn browser_capture(&self, params: &Value) -> Value {
        let browser = params
            .get("browser")
            .map(py_str)
            .filter(|item| !item.is_empty());
        let result = Arc::new(Mutex::new(None));
        let cookies_result = Arc::clone(&result);
        let error = self
            .drive_sniff(
                SniffStartOptions {
                    url_keyword: None,
                    hint: "正在打开浏览器捕获 B 站 Cookie...".to_string(),
                    start_url: Some("https://www.bilibili.com/".to_string()),
                    browser_preference: browser,
                    finish_on_any: true,
                },
                |signals| SniffCallbacks {
                    on_error: Arc::new({
                        let signals = signals.clone();
                        let result = Arc::clone(&result);
                        move |title, message| {
                            finish(
                                &result,
                                &signals,
                                json!({ "error": format!("{title}: {message}") }),
                            );
                        }
                    }),
                    on_network_match: None,
                    on_cookies: Some(Arc::new(move |cookies| {
                        let Some(filtered) = select_login_cookies(&cookies) else {
                            finish(
                                &cookies_result,
                                &signals,
                                json!({ "error": "未获取到有效登录 Cookie，请确认已登录 B 站" }),
                            );
                            return;
                        };
                        let cookie = filtered
                            .iter()
                            .map(|item| {
                                format!(
                                    "{}={}",
                                    super::str_value(item.get("name"), ""),
                                    super::str_value(item.get("value"), "")
                                )
                            })
                            .collect::<Vec<_>>()
                            .join("; ");
                        finish(&cookies_result, &signals, json!({ "cookie": cookie }));
                    })),
                    on_page_url: None,
                    on_page_html: None,
                },
                "浏览器捕获超时（120 秒未捕获到登录 Cookie），请确认浏览器已打开并完成 B 站登录",
            )
            .await;
        if let Some(error) = error {
            return error;
        }
        let captured = result
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
            .unwrap_or_else(|| json!({ "error": "浏览器捕获被取消" }));
        captured
    }

    pub async fn auto_fetch_room_id(&self, params: &Value) -> Value {
        let browser = params
            .get("browser")
            .map(py_str)
            .filter(|item| !item.is_empty());
        let result = Arc::new(Mutex::new(None));
        let room_result = Arc::clone(&result);
        let error = self
            .drive_sniff(
                SniffStartOptions {
                    url_keyword: None,
                    hint: "已打开浏览器，请在 2 分钟内进入目标直播间".to_string(),
                    start_url: Some(BROWSER_SNIFF_ROOM_START_URL.to_string()),
                    browser_preference: browser,
                    finish_on_any: true,
                },
                |signals| SniffCallbacks {
                    on_error: Arc::new({
                        let signals = signals.clone();
                        let result = Arc::clone(&result);
                        move |title, message| {
                            finish(
                                &result,
                                &signals,
                                json!({ "error": format!("{title}: {message}") }),
                            );
                        }
                    }),
                    on_network_match: None,
                    on_cookies: None,
                    on_page_url: Some(Arc::new(move |room_id| {
                        finish(&room_result, &signals, json!({ "room_id": room_id }));
                    })),
                    on_page_html: None,
                },
                "浏览器操作超时（2 分钟）",
            )
            .await;
        if let Some(error) = error {
            return error;
        }
        let captured = result
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
            .unwrap_or(json!({}));
        captured
    }

    pub async fn auto_fetch_task_ids_mode2(&self, params: &Value) -> Value {
        let room_id = crate::backend::utils::py_int_or(params.get("room_id"), 0);
        let browser = params
            .get("browser")
            .map(py_str)
            .filter(|item| !item.is_empty());
        let result = Arc::new(Mutex::new(None));
        let html_result = Arc::clone(&result);
        let net_result = Arc::clone(&result);
        let error = self
            .drive_sniff(
                SniffStartOptions {
                    url_keyword: Some("/x/task/totalv2".to_string()),
                    hint: "已打开浏览器，若弹出「允许访问此设备上的其他应用和服务」请点「允许」，再打开有当前任务的直播间并等待页面加载完成".to_string(),
                    start_url: if room_id > 0 {
                        Some(format!("https://live.bilibili.com/{room_id}"))
                    } else {
                        None
                    },
                    browser_preference: browser,
                    finish_on_any: true,
                },
                |signals| SniffCallbacks {
                    on_error: Arc::new({
                        let signals = signals.clone();
                        let result = Arc::clone(&result);
                        move |title, message| {
                            finish(
                                &result,
                                &signals,
                                json!({ "error": format!("{title}: {message}") }),
                            );
                        }
                    }),
                    on_network_match: Some(Arc::new({
                        let signals = signals.clone();
                        move |payload| {
                            if signals.done.is_set() {
                                return;
                            }
                            let request_url = super::str_value(payload.get("url"), "");
                            let page_url = super::str_value(payload.get("page_url"), "");
                            let found_room = extract_room_id_from_live_url(&page_url)
                                .or_else(|| extract_room_id_from_live_url(&request_url));
                            let Some(data) = payload.get("data") else {
                                return;
                            };
                            if !is_zero_code(data.get("code")) {
                                return;
                            }
                            let tasks = data
                                .get("data")
                                .and_then(|payload| payload.get("list"))
                                .and_then(Value::as_array);
                            let Some(tasks) = tasks else { return };
                            let task_ids: Vec<String> = tasks
                                .iter()
                                .filter_map(|task| task.get("task_id"))
                                .filter(|task| py_truthy(task))
                                .map(py_str)
                                .map(|id| id.trim().to_string())
                                .filter(|id| !id.is_empty())
                                .collect();
                            if task_ids.is_empty() {
                                return;
                            }
                            let mut body = json!({
                                "groups": [{
                                    "label": "页面任务接口捕获",
                                    "task_ids": task_ids,
                                    "active": true,
                                }],
                            });
                            if let Some(room_id) = found_room {
                                body["room_id"] = json!(room_id);
                            }
                            finish(&net_result, &signals, body);
                        }
                    })),
                    on_cookies: None,
                    on_page_url: None,
                    on_page_html: Some(Arc::new(move |html, page_url| {
                        if signals.done.is_set() {
                            return false;
                        }
                        let groups = normalize_task_groups(&Value::Array(
                            extract_bili_live_task_groups(&html),
                        ));
                        if groups.is_empty() {
                            return false;
                        }
                        let mut body = json!({ "groups": groups });
                        if let Some(room) = extract_room_id_from_live_url(&page_url) {
                            body["room_id"] = json!(room);
                        }
                        finish(&html_result, &signals, body);
                        true
                    })),
                },
                "浏览器操作超时（2 分钟）",
            )
            .await;
        if let Some(error) = error {
            return error;
        }
        let captured = result
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
            .unwrap_or(json!({}));
        captured
    }

    pub async fn auto_fetch_task_ids(&self, params: &Value) -> Value {
        let room_id = crate::backend::utils::py_int_or(params.get("room_id"), 0);
        if room_id <= 0 {
            return json!({ "error": "请先填写房间号，或改用模式2（浏览器嗅探）" });
        }
        let groups = match tokio::time::timeout(
            std::time::Duration::from_secs(30),
            crate::backend::client::task_discovery::fetch_live_task_groups(room_id),
        )
        .await
        {
            Ok(Ok(groups)) => groups,
            Ok(Err(error)) => {
                return json!({
                    "error": format!(
                        "自动获取模式1失败: {}（可改用模式2）",
                        error.class()
                    )
                })
            }
            Err(_) => {
                return json!({
                    "error": "自动获取模式1失败: TimeoutError（可改用模式2）"
                })
            }
        };
        let groups = normalize_task_groups(&Value::Array(groups));
        if groups.is_empty() {
            return json!({ "error": "未解析到掉宝任务分组，请改用模式2（浏览器嗅探）" });
        }
        json!({ "room_id": room_id, "groups": groups })
    }

    pub async fn detect_browsers(&self) -> Value {
        let detected = std::panic::catch_unwind(|| {
            let available = available_browsers();
            let labels: std::collections::BTreeMap<String, String> = available
                .iter()
                .map(|browser| (browser.clone(), browser_label(browser)))
                .collect();
            let default = detect_default_browser();
            json!({
                "available": available,
                "default": default,
                "labels": labels,
            })
        });
        match detected {
            Ok(payload) => payload,
            Err(_) => {
                json!({ "error": "检测浏览器失败: 浏览器探测异常" })
            }
        }
    }
}
