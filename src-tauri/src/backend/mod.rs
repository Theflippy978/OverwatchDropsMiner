//! 业务后端：与界面无关的领域逻辑，按职责拆成独立模块。

pub mod account_log_context;
pub mod accounts;
pub mod app;
pub mod client;
pub mod config;
pub mod constants;
pub mod dpapi;
pub mod error;
pub mod logging;
pub mod miner;
pub mod notify;
pub mod paths;
pub mod sanitize;
pub mod sniff;
pub mod tasks_view;
pub mod update;
pub mod utils;
pub mod watch_time;

#[cfg(test)]
mod tests;
