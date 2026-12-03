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
// release 渠道允许每天一次的自动检查（有 should_auto_check_now 节流）；手动 force 检查不受渠道影响。
// 开发/调试期改回 dev：自动检查不打 GitHub API，避免未认证 60 次/小时配额被每次启动耗尽，
// 之后连手动检查也会一直显示「更新检查被限流」。改渠道前须确认每日节流仍在，否则每次启动都打 API。
const UPDATE_CHANNEL: &str = "release";
const LATEST_RELEASE_API: &str =
    "https://api.github.com/repos/Theflippy978/OverwatchDropsMiner/releases/latest";
const RELEASES_URL: &str = "https://github.com/Theflippy978/OverwatchDropsMiner/releases/latest";
// 国内下载站固定下载页 URL，留空时前端「国内下载」按钮禁用。
// 填入值时必须同步把该域名前缀加进 commands.rs 的 RELEASE_URL_ALLOWED_PREFIXES，
// 否则该 URL 会在命令层被白名单清空 —— 按钮会永远显示禁用态。
const DOMESTIC_DOWNLOAD_URL: &str = "https://www.mikughost.fun/";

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

    /// 构建渠道：前端用它决定版本号是否带 dev 后缀。
    /// 渠道只有 dev / release 两种，是编译期常量，无需参数。
    pub async fn get_build_channel(&self) -> Value {
        json!({ "channel": UPDATE_CHANNEL })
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
            payload["download_url_domestic"] = json!(DOMESTIC_DOWNLOAD_URL);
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
