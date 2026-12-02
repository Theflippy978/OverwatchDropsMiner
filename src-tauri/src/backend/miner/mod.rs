//! 挂宝核心：连接 worker、主循环与多账号会话管理。

use std::sync::Arc;

pub mod manager;
// 子模块名与目录同名是既定引用路径，改名会改动所有调用方。
#[allow(clippy::module_inception)]
pub mod miner;
pub mod worker_controller;
pub mod x25kn_worker;

/// 保留 error 级别：前端按 level 着色时它与 warning 不同。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MinerLogLevel {
    Error,
    Warning,
    Info,
    Debug,
}

pub type MinerLogSink = Arc<dyn Fn(MinerLogLevel, &str) + Send + Sync>;

/// 缺省丢弃：未接线时调用方不会把日志送到任何地方。
pub fn emit_miner_log(log: Option<&MinerLogSink>, level: MinerLogLevel, message: &str) {
    if let Some(sink) = log {
        sink(level, message);
    }
}

/// panic 载荷跨进程进日志时只取短文本，整段堆栈不进入日志流。
pub(crate) fn panic_payload_text(payload: &(dyn std::any::Any + Send)) -> &str {
    payload
        .downcast_ref::<String>()
        .map(|text| text.as_str())
        .or_else(|| payload.downcast_ref::<&str>().copied())
        .unwrap_or("未知异常")
}

/// 把客户端的三级日志并入同一条输出流；客户端没有 error 级别。
pub fn client_log_sink(log: Option<MinerLogSink>) -> Option<crate::backend::client::http::LogSink> {
    use crate::backend::client::http::{LogLevel, LogSink};
    log.map(|sink| -> LogSink {
        Arc::new(move |level: LogLevel, message: &str| {
            let mapped = match level {
                LogLevel::Debug => MinerLogLevel::Debug,
                LogLevel::Info => MinerLogLevel::Info,
                LogLevel::Warning => MinerLogLevel::Warning,
            };
            sink(mapped, message);
        })
    })
}
