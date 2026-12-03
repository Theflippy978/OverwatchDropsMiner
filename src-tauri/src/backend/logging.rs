//! 日志格式化与 log-entry 事件投递。

use std::panic::Location;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use chrono::{Local, SecondsFormat};
use serde_json::{json, Value};

use super::account_log_context::get_current_account;
use super::client::http::{LogLevel as ClientLogLevel, LogSink as ClientLogSink};
use super::miner::{MinerLogLevel, MinerLogSink};

pub type EventSink = dyn Fn(&str, Value) + Send + Sync;

static EVENT_SINK: OnceLock<Box<EventSink>> = OnceLock::new();
static VERBOSE: AtomicBool = AtomicBool::new(false);
/// 日志攒批缓冲：高并发挂宝（4 账号 × 256 线程）时每条日志一次 IPC 事件会把
/// WebView 主线程喂饱，实测 5000 行封顶后 p99 帧间隔从 7ms 劣化到 90ms。
/// 攒成一批一次投递，事件数从「每条一次」降到「每 80ms 一次」。
/// 用 Mutex 而非无锁队列：emit 频率（~100/s）远低于锁竞争阈值，简单可靠。
static LOG_BATCH: Mutex<Vec<Value>> = Mutex::new(Vec::new());
pub const LOG_BATCH_EVENT: &str = "log-batch";
pub const LOG_BATCH_FLUSH_MS: u64 = 80;

/// 由启动钩子起的定时任务调用：把攒下的日志作为一条 `log-batch` 事件发出。
/// 取走时只持有锁到 swap 出 Vec 为止，emit 发生在锁外，不阻塞其它线程写入。
pub fn flush_log_batch() {
    let batch = {
        let mut guard = LOG_BATCH.lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_empty() {
            return;
        }
        std::mem::take(&mut *guard)
    };
    emit_event(LOG_BATCH_EVENT, json!({ "entries": batch }));
}

/// 事件出口由接线层注册；没有出口时所有事件静默丢弃。
pub fn set_event_sink(sink: Box<EventSink>) -> Result<(), Box<EventSink>> {
    EVENT_SINK.set(sink)
}

pub fn emit_event(event: &str, data: Value) {
    if let Some(sink) = EVENT_SINK.get() {
        sink(event, data);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Error,
    Warning,
    Info,
    Debug,
}

impl Level {
    fn label(self) -> &'static str {
        match self {
            Self::Error => "ERROR",
            Self::Warning => "WARN ",
            Self::Info => "INFO ",
            Self::Debug => "DEBUG",
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warning => "warning",
            Self::Info => "info",
            Self::Debug => "debug",
        }
    }
}

pub fn set_verbose(verbose: bool) {
    VERBOSE.store(verbose, Ordering::Relaxed);
}

pub fn verbose() -> bool {
    VERBOSE.load(Ordering::Relaxed)
}

fn target_of(file: &str) -> String {
    let relative = file
        .rsplit_once("/src/")
        .map(|(_, tail)| tail)
        .unwrap_or(file);
    relative.trim_end_matches(".rs").replace(['/', '\\'], ".")
}

#[track_caller]
pub fn emit(level: Level, message: impl AsRef<str>) {
    // 详细日志关闭时丢弃 DEBUG：连接序号、心跳、握手细节是开发者排障用的，
    // 普通用户只需看 INFO/WARN/ERROR 的必要信息。verbose 同时决定「是否显示 DEBUG」
    // 和「格式是否带线程名/源码位置」，两者必须是同一个开关，否则会出现
    // 「没勾选却显示带详细前缀的 DEBUG」这种自相矛盾的状态。
    if level == Level::Debug && !verbose() {
        return;
    }
    let location = Location::caller();
    let body = message.as_ref();
    let formatted = if verbose() {
        let thread = std::thread::current()
            .name()
            .unwrap_or("unnamed")
            .to_string();
        format!(
            "{} | {:<18} | {}:{} | {}",
            level.label(),
            thread,
            target_of(location.file()),
            location.line(),
            body
        )
    } else {
        format!("{} | {}", level.label(), body)
    };
    // 攒批而非逐条 emit：事件投递是同步过 IPC 到 WebView 主线程的，
    // 高并发时逐条投递会和前端渲染争主线程（见 LOG_BATCH 注释的实测数据）。
    // 出口未注册时静默丢弃，与原先 emit_event 的语义一致。
    if EVENT_SINK.get().is_some() {
        let mut guard = LOG_BATCH.lock().unwrap_or_else(|e| e.into_inner());
        guard.push(json!({
            "timestamp": Local::now().to_rfc3339_opts(SecondsFormat::Millis, false),
            "account_id": get_current_account(),
            "level": level.name(),
            "message": formatted,
        }));
    }
}

/// 挂宝与客户端的日志都汇聚到同一个发射点，未接线时静默。
pub fn miner_log_sink() -> MinerLogSink {
    Arc::new(|level, message| {
        let mapped = match level {
            MinerLogLevel::Error => Level::Error,
            MinerLogLevel::Warning => Level::Warning,
            MinerLogLevel::Info => Level::Info,
            MinerLogLevel::Debug => Level::Debug,
        };
        emit(mapped, message);
    })
}

pub fn client_log_sink() -> Option<ClientLogSink> {
    Some(Arc::new(|level: ClientLogLevel, message: &str| {
        let mapped = match level {
            ClientLogLevel::Warning => Level::Warning,
            ClientLogLevel::Info => Level::Info,
            ClientLogLevel::Debug => Level::Debug,
        };
        emit(mapped, message);
    }))
}

/// 通知模块的告警不直接构造事件，统一经此出口进入同一条日志流。
pub fn install_warning_sink() {
    let _ = super::notify::set_warning_sink(Box::new(|message| {
        emit(Level::Warning, message);
    }));
}
