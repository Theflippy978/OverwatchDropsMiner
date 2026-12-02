//! 嗅探会话守卫与回环接收通道。

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message;

use super::browser_utils::{
    browser_label, browser_try_order, extract_room_id_from_live_url, find_browser,
    find_browser_binary,
};
use super::extension_builder::{write_chrome_extension, write_edge_extension};
use crate::backend::constants::{LOGIN_COOKIE_NAMES, SNIFF_TIMEOUT_SECONDS};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SniffPayloadKind {
    Cookies,
    Page,
    Network,
}

pub fn classify_sniff_payload(data: &Value) -> (SniffPayloadKind, Value) {
    match data.get("type").and_then(Value::as_str) {
        Some("__bili_cookies__") => (
            SniffPayloadKind::Cookies,
            data.get("cookies").cloned().unwrap_or(Value::Null),
        ),
        Some("__bili_page__") => (SniffPayloadKind::Page, data.clone()),
        _ => (SniffPayloadKind::Network, data.clone()),
    }
}

// 上报端的过滤条件只认 SESSDATA 与 DedeUserID，缺少任一个就判为未登录。
pub fn select_login_cookies(cookies: &[Value]) -> Option<Vec<Value>> {
    let has_sessdata = cookies
        .iter()
        .any(|cookie| cookie.get("name").and_then(Value::as_str) == Some("SESSDATA"));
    let has_dedeuid = cookies
        .iter()
        .any(|cookie| cookie.get("name").and_then(Value::as_str) == Some("DedeUserID"));
    if !(has_sessdata && has_dedeuid) {
        return None;
    }
    Some(
        cookies
            .iter()
            .filter(|cookie| {
                cookie
                    .get("name")
                    .and_then(Value::as_str)
                    .is_some_and(|name| LOGIN_COOKIE_NAMES.contains(&name))
            })
            .cloned()
            .collect(),
    )
}

pub fn is_sniff_finished(enabled_done_pairs: &[(bool, bool)], finish_on_any: bool) -> bool {
    let done_states: Vec<bool> = enabled_done_pairs
        .iter()
        .filter(|(enabled, _)| *enabled)
        .map(|(_, done)| *done)
        .collect();
    if done_states.is_empty() {
        return false;
    }
    if finish_on_any {
        done_states.iter().any(|done| *done)
    } else {
        done_states.iter().all(|done| *done)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SniffLogLevel {
    Error,
    Warning,
    Info,
    Debug,
}

pub trait SniffLogger: Send + Sync {
    fn log(&self, level: SniffLogLevel, message: &str);
}

#[derive(Clone)]
pub struct SniffCallbacks {
    pub on_error: Arc<dyn Fn(String, String) + Send + Sync>,
    pub on_network_match: Option<Arc<dyn Fn(Value) + Send + Sync>>,
    pub on_cookies: Option<Arc<dyn Fn(Vec<Value>) + Send + Sync>>,
    pub on_page_url: Option<Arc<dyn Fn(i64) + Send + Sync>>,
    pub on_page_html: Option<Arc<dyn Fn(String, String) -> bool + Send + Sync>>,
}

pub struct SniffStartOptions {
    pub url_keyword: Option<String>,
    pub hint: String,
    pub start_url: Option<String>,
    pub browser_preference: Option<String>,
    pub finish_on_any: bool,
}

/// 同步事件：嗅探任务与等待方分处不同线程，不能用 async 原语。
pub struct SniffEvent {
    state: Mutex<bool>,
    condvar: Condvar,
}

impl SniffEvent {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(false),
            condvar: Condvar::new(),
        }
    }

    pub fn set(&self) {
        let mut state = self.state.lock().unwrap_or_else(|err| err.into_inner());
        *state = true;
        drop(state);
        self.condvar.notify_all();
    }

    pub fn is_set(&self) -> bool {
        *self.state.lock().unwrap_or_else(|err| err.into_inner())
    }

    pub fn wait_timeout(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut state = self.state.lock().unwrap_or_else(|err| err.into_inner());
        while !*state {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            let (guard, _) = self
                .condvar
                .wait_timeout(state, remaining)
                .unwrap_or_else(|err| err.into_inner());
            state = guard;
        }
        *state
    }
}

impl Default for SniffEvent {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone)]
pub struct SniffSignals {
    pub cancel: Arc<SniffEvent>,
    pub done: Arc<SniffEvent>,
    cancel_notify: Arc<tokio::sync::Notify>,
}

impl SniffSignals {
    pub fn new() -> Self {
        Self {
            cancel: Arc::new(SniffEvent::new()),
            done: Arc::new(SniffEvent::new()),
            cancel_notify: Arc::new(tokio::sync::Notify::new()),
        }
    }
}

impl Default for SniffSignals {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone)]
pub struct SniffGuard {
    busy: Arc<AtomicBool>,
}

impl SniffGuard {
    pub fn new() -> Self {
        Self {
            busy: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn try_acquire(&self) -> bool {
        self.busy
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    pub fn release(&self) {
        self.busy.store(false, Ordering::Release);
    }
}

impl Default for SniffGuard {
    fn default() -> Self {
        Self::new()
    }
}

pub struct SniffSession {
    signals: SniffSignals,
    // drop 即 detach：嗅探任务自行收尾，等待方绝不 join 它。
    _task: JoinHandle<()>,
}

impl SniffSession {
    /// cancel 必须先于 done 放行：任务看到 cancel 才自行关闭浏览器退出，
    /// 反序会让等待方先拿到名额而任务仍在运行。
    pub fn cancel(&self) {
        self.signals.cancel.set();
        self.signals.cancel_notify.notify_waiters();
        self.signals.done.set();
    }

    pub fn signals(&self) -> &SniffSignals {
        &self.signals
    }

    /// 任务是否已结束；done 事件会被 cancel 提前置位，确认退出只能看任务句柄。
    pub fn is_finished(&self) -> bool {
        self._task.is_finished()
    }
}

/// 嗅探等待上限，三种获取方式共用；上层据此决定何时 cancel 并放行等待者。
pub fn sniff_timeout() -> Duration {
    Duration::from_secs_f64(SNIFF_TIMEOUT_SECONDS)
}

/// 等待结果就绪。超时后返回的等待线程不 join，由调用方 cancel 放行。
pub async fn wait_sniff_done(signals: &SniffSignals, timeout: Duration) -> bool {
    let done = Arc::clone(&signals.done);
    let waiter = tokio::task::spawn_blocking(move || done.wait_timeout(Duration::from_secs(3600)));
    matches!(tokio::time::timeout(timeout, waiter).await, Ok(Ok(true)))
}

enum SniffFailure {
    Abort(String),
    Other(String),
}

impl From<String> for SniffFailure {
    fn from(message: String) -> Self {
        SniffFailure::Other(message)
    }
}

impl From<std::io::Error> for SniffFailure {
    fn from(error: std::io::Error) -> Self {
        SniffFailure::Other(error.to_string())
    }
}

impl From<Box<dyn std::error::Error + Send + Sync>> for SniffFailure {
    fn from(error: Box<dyn std::error::Error + Send + Sync>) -> Self {
        SniffFailure::Other(error.to_string())
    }
}

#[derive(Default)]
struct Captured {
    net: Mutex<VecDeque<Value>>,
    cookies: Mutex<Vec<Value>>,
    page: Mutex<VecDeque<Value>>,
}

// 无论成功、超时还是中途出错，回环服务器、浏览器进程与临时目录都要收尾。
struct Cleanup {
    stop: Arc<AtomicBool>,
    server: Arc<tiny_http::Server>,
    server_thread: Option<std::thread::JoinHandle<()>>,
    ext_dir: PathBuf,
    browser: Arc<Mutex<Option<Child>>>,
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        if let Some(mut child) = self
            .browser
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .take()
        {
            let _ = child.kill();
            let _ = child.wait();
        }
        self.stop.store(true, Ordering::Release);
        self.server.unblock();
        // 有界确认回环线程退出后再删扩展目录：与仍在收尾的线程竞争删除会偶发失败。
        // std join 无超时，用 is_finished 轮询封顶 2 秒（对齐旧版 join(timeout=2)）；
        // 超时放弃确认但绝不无限等——无限 join 会让关闭链路卡死。
        if let Some(handle) = self.server_thread.take() {
            let deadline = std::time::Instant::now() + Duration::from_secs(2);
            while !handle.is_finished() && std::time::Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
            if handle.is_finished() {
                let _ = handle.join();
            }
            // 未确认退出时句柄在此 drop 即 detach，线程随 stop 置位自行收尾。
        }
        let _ = std::fs::remove_dir_all(&self.ext_dir);
    }
}

fn http_header(name: &str, value: &str) -> tiny_http::Header {
    tiny_http::Header::from_bytes(name.as_bytes(), value.as_bytes())
        .unwrap_or_else(|_| tiny_http::Header::from_bytes(&b"X-Ignore"[..], &b""[..]).unwrap())
}

fn respond_no_content(request: tiny_http::Request, options: bool) {
    let mut response = tiny_http::Response::empty(tiny_http::StatusCode(204))
        .with_header(http_header("Access-Control-Allow-Origin", "*"));
    if options {
        response = response
            .with_header(http_header("Access-Control-Allow-Methods", "POST"))
            .with_header(http_header("Access-Control-Allow-Headers", "Content-Type"));
    }
    let _ = request.respond(response);
}

fn serve_loop(server: Arc<tiny_http::Server>, captured: Arc<Captured>, stop: Arc<AtomicBool>) {
    while !stop.load(Ordering::Acquire) {
        let Ok(Some(mut request)) = server.recv_timeout(Duration::from_millis(200)) else {
            continue;
        };
        match *request.method() {
            tiny_http::Method::Post => {
                let mut body = Vec::new();
                let _ = request.as_reader().read_to_end(&mut body);
                if let Ok(data) = serde_json::from_slice::<Value>(&body) {
                    let (kind, payload) = classify_sniff_payload(&data);
                    match kind {
                        SniffPayloadKind::Cookies => {
                            captured.cookies.lock().unwrap().push(payload);
                        }
                        SniffPayloadKind::Page => {
                            captured.page.lock().unwrap().push_back(payload);
                        }
                        SniffPayloadKind::Network => {
                            captured.net.lock().unwrap().push_back(payload);
                        }
                    }
                }
                respond_no_content(request, false);
            }
            tiny_http::Method::Options => respond_no_content(request, true),
            _ => respond_no_content(request, false),
        }
    }
}

async fn http_get_json(port: u16, path: &str) -> Result<Value, String> {
    let mut stream = TcpStream::connect(("127.0.0.1", port))
        .await
        .map_err(|err| format!("连接调试端口失败: {}", err))?;
    let request = format!(
        "GET {} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\n\r\n",
        path, port
    );
    stream
        .write_all(request.as_bytes())
        .await
        .map_err(|err| err.to_string())?;
    let mut buffer = Vec::new();
    stream
        .read_to_end(&mut buffer)
        .await
        .map_err(|err| err.to_string())?;
    let text = String::from_utf8_lossy(&buffer);
    let body = text
        .split_once("\r\n\r\n")
        .map(|(_, body)| body)
        .ok_or_else(|| "调试端口响应缺少消息体".to_string())?;
    serde_json::from_str(body).map_err(|err| err.to_string())
}

async fn cdp_install_extension(debug_port: u16, ext_dir: &Path) -> Result<(), String> {
    let version = http_get_json(debug_port, "/json/version").await?;
    let ws_url = version
        .get("webSocketDebuggerUrl")
        .and_then(Value::as_str)
        .ok_or_else(|| "调试端口未提供 webSocketDebuggerUrl".to_string())?;
    let (mut socket, _) = tokio_tungstenite::connect_async(ws_url)
        .await
        .map_err(|err| err.to_string())?;
    let path = serde_json::to_string(&ext_dir.to_string_lossy()).map_err(|err| err.to_string())?;
    let command = format!(
        "{{\"id\":1,\"method\":\"Extensions.loadUnpacked\",\"params\":{{\"path\":{}}}}}",
        path
    );
    socket
        .send(Message::Text(command.into()))
        .await
        .map_err(|err| err.to_string())?;
    while let Some(message) = socket.next().await {
        match message.map_err(|err| err.to_string())? {
            Message::Text(text) => {
                let response: Value = serde_json::from_str(&text).map_err(|err| err.to_string())?;
                if response.get("id").and_then(Value::as_u64) != Some(1) {
                    continue;
                }
                if let Some(error) = response.get("error") {
                    return Err(format!("{}", error));
                }
                return Ok(());
            }
            Message::Ping(payload) => {
                socket
                    .send(Message::Pong(payload))
                    .await
                    .map_err(|err| err.to_string())?;
            }
            Message::Close(_) => return Err("扩展安装连接已关闭".to_string()),
            _ => {}
        }
    }
    Err("扩展安装连接提前结束".to_string())
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .ok()
        .and_then(|listener| listener.local_addr().ok().map(|addr| addr.port()))
        .unwrap_or_else(|| 30000 + rand::random::<u16>() % 30000)
}

fn spawn_browser(
    binary: &Path,
    ext_dir: &Path,
    load_extension: bool,
    url: &str,
    debug_port: Option<u16>,
    allow_origins: bool,
) -> Result<Child, String> {
    let mut command = Command::new(binary);
    // Chromium 单实例语义：不带独立 --user-data-dir 时，已有用户浏览器会话会接管
    // 启动参数并让本进程秒退，子进程探活随即误判「浏览器窗口已关闭」。
    // profile 放扩展目录下的子目录，随 Cleanup 的 remove_dir_all 一并回收；
    // ponytail: profile 内嵌扩展目录省一个生命周期字段，若扩展开始枚举自身目录树需改为兄弟目录。
    // 临时 profile 每次都是全新的：不显式跳过首次运行向导，Edge 每次都会弹
    // 「打造属于自己的 Microsoft Edge」主题页挡住直播间，嗅探等不到任务接口而超时。
    // --no-default-browser-check 同理，避免弹「设为默认浏览器」抢焦点。
    command.arg("--no-first-run");
    command.arg("--no-default-browser-check");
    command.arg(format!(
        "--user-data-dir={}",
        ext_dir.join("profile").display()
    ));
    if let Some(port) = debug_port {
        command.arg(format!("--remote-debugging-port={}", port));
        command.arg("--enable-unsafe-extension-debugging");
    }
    if allow_origins {
        command.arg("--remote-allow-origins=*");
    }
    if load_extension {
        command.arg(format!("--load-extension={}", ext_dir.display()));
    }
    command.arg(url);
    command
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|err| err.to_string())
}

fn temp_ext_dir() -> Result<PathBuf, String> {
    let dir = std::env::temp_dir().join(format!("bili_sniff_{:016x}", rand::random::<u64>()));
    std::fs::create_dir(&dir).map_err(|err| err.to_string())?;
    Ok(dir)
}

async fn run_sniff(
    options: SniffStartOptions,
    callbacks: SniffCallbacks,
    logger: Arc<dyn SniffLogger>,
    signals: SniffSignals,
) -> Result<(), SniffFailure> {
    let need_net = options
        .url_keyword
        .as_deref()
        .is_some_and(|keyword| !keyword.is_empty())
        && callbacks.on_network_match.is_some();
    let need_cookie = callbacks.on_cookies.is_some();
    let need_url = callbacks.on_page_url.is_some();
    let need_html = callbacks.on_page_html.is_some();
    let need_page = need_url || need_html;

    let captured = Arc::new(Captured::default());
    let stop = Arc::new(AtomicBool::new(false));
    let server = Arc::new(tiny_http::Server::http("127.0.0.1:0")?);
    let port = match server.server_addr() {
        tiny_http::ListenAddr::IP(addr) => addr.port(),
    };
    let server_thread = {
        let server = Arc::clone(&server);
        let captured = Arc::clone(&captured);
        let stop = Arc::clone(&stop);
        std::thread::spawn(move || serve_loop(server, captured, stop))
    };
    let ext_dir = temp_ext_dir()?;
    let browser_slot: Arc<Mutex<Option<Child>>> = Arc::new(Mutex::new(None));
    let _cleanup = Cleanup {
        stop: Arc::clone(&stop),
        server: Arc::clone(&server),
        server_thread: Some(server_thread),
        ext_dir: ext_dir.clone(),
        browser: Arc::clone(&browser_slot),
    };
    let url_keyword = options.url_keyword.as_deref();
    let start_url = options
        .start_url
        .as_deref()
        .unwrap_or("https://www.bilibili.com/");

    let mut browser_type: Option<String> = None;
    let mut last_exc = String::new();
    for browser in browser_try_order(options.browser_preference.as_deref()) {
        if !find_browser(&browser) {
            logger.log(SniffLogLevel::Info, &format!("未检测到 {}，跳过", browser));
            continue;
        }
        let result: Result<Child, String> = if browser == "edge" {
            write_edge_extension(
                &ext_dir,
                port,
                url_keyword,
                need_net,
                need_cookie,
                need_page,
            )?;
            let binary =
                find_browser_binary("edge").ok_or_else(|| "未找到 Edge 可执行文件".to_string())?;
            spawn_browser(&binary, &ext_dir, true, start_url, None, false)
                .inspect(|_| browser_type = Some("edge".to_string()))
        } else {
            write_chrome_extension(
                &ext_dir,
                port,
                url_keyword,
                need_net,
                need_cookie,
                need_page,
            )?;
            let binary = find_browser_binary("chrome")
                .ok_or_else(|| "未找到 Chrome 可执行文件".to_string())?;
            let debug_port = free_port();
            let mut child =
                spawn_browser(&binary, &ext_dir, false, start_url, Some(debug_port), true)?;
            match cdp_install_extension(debug_port, &ext_dir).await {
                Ok(()) => {
                    browser_type = Some("chrome".to_string());
                    Ok(child)
                }
                Err(err) => {
                    logger.log(
                        SniffLogLevel::Warning,
                        &format!(
                            "Chrome 扩展安装失败，降级为 --load-extension 参数方式加载: {}",
                            err
                        ),
                    );
                    let _ = child.kill();
                    let _ = child.wait();
                    if !ext_dir.join("manifest.json").is_file() {
                        return Err(SniffFailure::Abort(
                            "Chrome 扩展安装失败，且本地扩展目录不可用，无法继续自动获取，请重试或检查浏览器配置。".to_string(),
                        ));
                    }
                    spawn_browser(&binary, &ext_dir, true, start_url, None, true).inspect(
                        |_replacement| {
                            browser_type = Some("chrome".to_string());
                        },
                    )
                }
            }
        };
        match result {
            Ok(child) => {
                *browser_slot.lock().unwrap() = Some(child);
                break;
            }
            Err(err) => {
                last_exc = err;
                browser_type = None;
                logger.log(
                    SniffLogLevel::Warning,
                    &format!("浏览器 {} 启动失败，{}", browser, last_exc),
                );
            }
        }
    }

    if browser_slot.lock().unwrap().is_none() {
        return Err(format!(
            "未找到可用浏览器（Edge/Chrome），请确认已安装并配置好 WebDriver。\n最后错误: {}",
            last_exc
        )
        .into());
    }

    logger.log(
        SniffLogLevel::Info,
        &format!(
            "{}（浏览器 {}）",
            options.hint,
            browser_label(browser_type.as_deref().unwrap_or(""))
        ),
    );

    let mut cookie_done = false;
    let mut net_done = false;
    let mut url_done = false;
    let mut html_done = false;
    let mut sniff_success = false;
    let mut html_attempts = 0usize;
    let mut last_cookie_count = 0usize;
    let mut fatal: Option<String> = None;
    // 提前退出（窗口已关闭等）时不能落入超时告警，见循环收尾的条件说明。
    let mut early_exit = false;

    for attempt in 0..(SNIFF_TIMEOUT_SECONDS as usize) {
        if signals.cancel.is_set() {
            logger.log(SniffLogLevel::Info, "嗅探操作已取消，正在退出");
            break;
        }
        if attempt % 5 == 0 {
            let closed = {
                let mut slot = browser_slot.lock().unwrap();
                match slot.as_mut() {
                    Some(child) => matches!(child.try_wait(), Ok(Some(_))),
                    None => false,
                }
            };
            if closed {
                early_exit = true;
                logger.log(SniffLogLevel::Info, "浏览器窗口已关闭，停止嗅探");
                (callbacks.on_error)(
                    "浏览器已关闭".to_string(),
                    "检测到浏览器被手动关闭，请重新发起获取".to_string(),
                );
                break;
            }
        }

        if need_cookie && !cookie_done && !captured.cookies.lock().unwrap().is_empty() {
            let current = captured.cookies.lock().unwrap().last().cloned().unwrap();
            if let Some(filtered) = select_login_cookies(std::slice::from_ref(&current)) {
                if let Some(callback) = &callbacks.on_cookies {
                    callback(filtered);
                    cookie_done = true;
                    logger.log(SniffLogLevel::Info, "已检测到登入 Cookie");
                }
            } else {
                let count = captured.cookies.lock().unwrap().len();
                if count > last_cookie_count {
                    last_cookie_count = count;
                }
            }
        }

        if (need_url && !url_done) || (need_html && !html_done) {
            let mut html_attempted = false;
            let latest_page = {
                let mut pages = captured.page.lock().unwrap();
                let mut latest = None;
                while let Some(page) = pages.pop_front() {
                    latest = Some(page);
                }
                latest
            };
            if let Some(page) = latest_page {
                let cur_url = page
                    .get("url")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let room_id = extract_room_id_from_live_url(&cur_url);
                if let Some(room_id) = room_id {
                    if need_url && !url_done {
                        if let Some(callback) = &callbacks.on_page_url {
                            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                callback(room_id)
                            })) {
                                Ok(()) => url_done = true,
                                Err(_) => logger.log(SniffLogLevel::Error, "on_page_url 回调失败"),
                            }
                        }
                    }
                    if need_html && !html_done {
                        if let Some(callback) = &callbacks.on_page_html {
                            let page_html = page
                                .get("html")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string();
                            html_attempted = true;
                            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                callback(page_html, cur_url.clone())
                            })) {
                                Ok(done) => html_done = done,
                                Err(_) => logger.log(SniffLogLevel::Error, "页面源码回调失败"),
                            }
                        }
                    }
                }
            }
            if html_attempted && !html_done {
                html_attempts += 1;
            }
        }

        let network_ready = !need_html || !options.finish_on_any || html_done || html_attempts >= 3;
        if need_net && !net_done && network_ready {
            let payload = if options.finish_on_any {
                captured.net.lock().unwrap().pop_front()
            } else {
                captured.net.lock().unwrap().front().cloned()
            };
            if let (Some(payload), Some(callback)) = (payload, callbacks.on_network_match.as_ref())
            {
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| callback(payload))) {
                    Ok(()) => net_done = true,
                    Err(_) if options.finish_on_any => logger.log(
                        SniffLogLevel::Error,
                        "网络响应回调失败，继续等待其他获取方式",
                    ),
                    Err(_) => {
                        fatal = Some("on_network_match 回调失败".to_string());
                        break;
                    }
                }
            }
        }

        if is_sniff_finished(
            &[
                (need_cookie, cookie_done),
                (need_net, net_done),
                (need_url, url_done),
                (need_html, html_done),
            ],
            options.finish_on_any,
        ) {
            sniff_success = true;
            break;
        }

        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(1)) => {}
            _ = signals.cancel_notify.notified() => {}
        }
    }

    // 仅在循环自然耗尽时才报「超过 2 分钟」：窗口已关闭、回调致命错误都是提前退出，
    // 误报超时会误导用户（窗口关闭路径曾与「已关闭」提示同秒双报）；fatal 对齐
    // 「异常向上抛出即不再走超时收尾」的语义。
    if !sniff_success && !signals.cancel.is_set() && fatal.is_none() && !early_exit {
        logger.log(
            SniffLogLevel::Warning,
            "嗅探超过 2 分钟未捕获到内容，已自动关闭浏览器",
        );
        (callbacks.on_error)(
            "超时".to_string(),
            "超过 2 分钟未捕获到内容，浏览器已关闭，请重试".to_string(),
        );
    }

    if let Some(message) = fatal {
        return Err(message.into());
    }
    Ok(())
}

pub fn start_browser_sniff(
    options: SniffStartOptions,
    callbacks: SniffCallbacks,
    logger: Arc<dyn SniffLogger>,
    signals: SniffSignals,
) -> SniffSession {
    let on_error = Arc::clone(&callbacks.on_error);
    let task_signals = signals.clone();
    let task = tokio::spawn(async move {
        let result = run_sniff(
            options,
            callbacks,
            Arc::clone(&logger),
            task_signals.clone(),
        )
        .await;
        task_signals.done.set();
        match result {
            Ok(()) => {}
            Err(SniffFailure::Abort(message)) => {
                logger.log(SniffLogLevel::Error, &format!("自动获取终止，{}", message));
                on_error("错误".to_string(), message);
            }
            Err(SniffFailure::Other(message)) => {
                logger.log(SniffLogLevel::Error, &format!("自动获取失败: {}", message));
                on_error("错误".to_string(), format!("自动获取失败: {}", message));
            }
        }
    });
    SniffSession {
        signals,
        _task: task,
    }
}
