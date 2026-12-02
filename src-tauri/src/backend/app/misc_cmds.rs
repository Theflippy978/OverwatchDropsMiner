//! 通知、更新检查与关闭清理命令。

use serde_json::{json, Value};
use std::time::Instant;
use tokio::time::{sleep, timeout, Duration};

use super::{param_str, AppService};
use crate::backend::error::AppErr;
use crate::backend::logging::{self, Level};
use crate::backend::notify::MultiPlatformNotifier;
use crate::backend::update;

const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
// 正式发布版走 release：允许每天一次的自动检查（有节流），手动点「检查更新」也真打 API。
// 开发/调试期改回 dev 可彻底不打 API，避免未认证 60 次/小时配额被每次启动耗尽而长期限流。
// 改渠道前先确认 should_auto_check_now 的每日节流仍在，否则 release 会每次启动都打 API。
const UPDATE_CHANNEL: &str = "release";
const LATEST_RELEASE_API: &str =
    "https://api.github.com/repos/Theflippy978/OverwatchDropsMiner/releases/latest";
const RELEASES_URL: &str = "https://github.com/Theflippy978/OverwatchDropsMiner/releases/latest";

impl AppService {
    pub async fn send_notification(&self, params: &Value) -> Value {
        let title = params
            .get("title")
            .map(crate::backend::utils::py_str)
            .unwrap_or_else(|| "通知".to_string());
        let body = param_str(params, "body");
        let notify_urls = match params.get("notify_urls") {
            Some(Value::Array(items)) => items
                .iter()
                .map(crate::backend::utils::py_str)
                .collect::<Vec<_>>(),
            _ => super::read_config(&self.config).notify_urls.clone(),
        };
        if notify_urls.is_empty() {
            return json!({ "error": "未配置通知 URL" });
        }
        let notifier = MultiPlatformNotifier::new(Some(notify_urls));
        if !notifier.enabled() {
            return json!({ "error": "无可用的通知渠道" });
        }
        match timeout(Duration::from_secs(30), notifier.notify(&title, &body)).await {
            Ok(success) => json!({ "success": success }),
            Err(_) => json!({ "error": "发送通知超时（30 秒），请检查通知 URL 是否可达" }),
        }
    }

    pub async fn check_update(&self, params: &Value) -> Value {
        let force = super::param_bool(params, "force", false);
        let outcome = match update::check_update(
            APP_VERSION,
            UPDATE_CHANNEL,
            force,
            LATEST_RELEASE_API,
            RELEASES_URL,
        )
        .await
        {
            Ok(outcome) => outcome,
            Err(error) => {
                return json!({
                    "error": update::command_error_text(&AppErr::new("RuntimeError", error))
                })
            }
        };
        let mut payload = json!({
            "status": outcome.status,
            "message": outcome.message,
        });
        if !outcome.detail.is_empty() {
            payload["detail"] = json!(outcome.detail);
        }
        if let Some(result) = outcome.result {
            payload["latest_version"] = json!(result.latest_version);
            payload["release_url"] = json!(result.release_url);
        }
        payload
    }

    /// 只清理资源，不退出进程；`closed` 只在嗅探会话确认退出后为真。
    pub async fn shutdown(&self) -> Value {
        let mut closed = true;
        self.close_qr();
        if !self.miners.stop_all(false) {
            closed = false;
            logging::emit(Level::Warning, "停止所有 miner 失败");
        }
        self.stop_polling();
        if let Some(session) = self.take_sniff_session() {
            session.cancel();
            let deadline = Instant::now() + Duration::from_secs(3);
            while !session.is_finished() && Instant::now() < deadline {
                sleep(Duration::from_millis(20)).await;
            }
            if !session.is_finished() {
                closed = false;
                logging::emit(Level::Warning, "浏览器嗅探线程未在预算时间内退出");
            }
            drop(session);
        } else if self.sniff().try_acquire() {
            // 名额空闲：刚才是真的没有嗅探会话。
            self.sniff().release();
        } else {
            // 会话正在启动但尚未登记：不能谎报已确认干净退出。
            closed = false;
            logging::emit(Level::Warning, "嗅探线程正在启动，shutdown 未能确认其退出");
        }
        json!({ "closed": closed })
    }
}
