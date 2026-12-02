//! 挂宝命令：启动、停止与账号状态查询。

use serde_json::{json, Value};

use super::{param_str, AppService};
use crate::backend::logging;
use crate::backend::miner::worker_controller::PollResult;
use crate::backend::tasks_view::format_watch_status_line;

impl AppService {
    pub async fn start_miner(&self, params: &Value) -> Value {
        let account_id = param_str(params, "account_id");
        if account_id.is_empty() {
            return json!({ "error": "账号 ID 不能为空" });
        }
        let Some(account) = self.store.get(&account_id) else {
            return json!({ "error": "账号不存在" });
        };
        if self.miners.is_running(&account_id) {
            return json!({ "error": "该账号已在挂宝运行中" });
        }
        let cookie = match account.try_cookie() {
            Ok(cookie) => cookie,
            Err(error) => return json!({ "error": super::safe_error_text(error, "OSError") }),
        };
        let config = super::AppService::build_config(&self.config, &cookie);
        if let Err(error) = config.validate() {
            return json!({ "error": super::safe_error_text(error, "ValueError") });
        }
        let (ok, _, probe_error) = self.probe_identity(&cookie, 10.0).await;
        if !ok {
            return json!({
                "error": format!("启动登录检测失败，请检查网络后重试：{probe_error}")
            });
        }
        let mut success = self
            .miners
            .start(&account_id, &account.remark, &cookie)
            .await;
        if !success {
            if self.miners.poll_shutdown(&account_id) == PollResult::Stopped {
                success = self
                    .miners
                    .start(&account_id, &account.remark, &cookie)
                    .await;
            }
            if !success {
                if self.miners.is_running(&account_id) {
                    return json!({});
                }
                return json!({ "error": "该账号后台尚未完全停止，请稍候几秒后重试" });
            }
        }
        logging::emit_event(
            "account-state-changed",
            json!({ "account_id": account_id, "running": true }),
        );
        json!({})
    }

    pub async fn stop_miner(&self, params: &Value) -> Value {
        let account_id = param_str(params, "account_id");
        if account_id.is_empty() {
            return json!({ "error": "账号 ID 不能为空" });
        }
        let _ = self.miners.request_stop(&account_id);
        // 停止事件由轮询线程统一发送，这里刻意不推。
        json!({})
    }

    pub async fn get_account_status(&self, params: &Value) -> Value {
        let account_id = param_str(params, "account_id");
        if account_id.is_empty() {
            return json!({ "error": "账号 ID 不能为空" });
        }
        let running = self.miners.is_running(&account_id);
        let watch_time = self
            .miners
            .tracker(&account_id)
            .map(|tracker| tracker.elapsed_seconds() as i64)
            .unwrap_or(0);
        let (cur, limit) = self
            .progress
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(&account_id)
            .copied()
            .unwrap_or((0.0, 0.0));
        let has_bili_data = limit != 0.0 || cur != 0.0;
        let status_line = format_watch_status_line(
            running,
            if has_bili_data { Some(cur) } else { None },
            watch_time as f64,
            limit,
        );
        let progress = if limit > 0.0 {
            let percent = ((cur / limit * 100.0) as i32).clamp(0, 100);
            Some(json!({ "cur": cur, "limit": limit, "percent": percent }))
        } else {
            None
        };
        json!({
            "account_id": account_id,
            "running": running,
            "watch_time_seconds": watch_time,
            "status_line": status_line,
            "progress": progress,
            "task_progress": Value::Null,
            "login_invalidated": self.miners.is_login_invalidated(&account_id),
        })
    }
}
