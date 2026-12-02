//! 账号相关命令：列表、增删改备注与拖拽排序。

use serde_json::{json, Value};

use super::{param_str, AppService};

impl AppService {
    pub async fn get_accounts(&self) -> Value {
        let accounts = self
            .store
            .list_accounts()
            .into_iter()
            .map(|account| {
                let remark = if account.remark.is_empty() {
                    account.id.chars().take(8).collect::<String>()
                } else {
                    account.remark.clone()
                };
                json!({
                    "id": account.id,
                    "remark": remark,
                    "running": self.miners.is_running(&account.id),
                })
            })
            .collect::<Vec<_>>();
        json!({ "accounts": accounts })
    }

    pub async fn add_account(&self, params: &Value) -> Value {
        let cookie = param_str(params, "cookie");
        if cookie.is_empty() {
            return json!({ "error": "Cookie 不能为空" });
        }
        let (ok, uname, error) = self.probe_identity(&cookie, 30.0).await;
        if !ok {
            if !uname.is_empty() {
                return json!({ "error": error });
            }
            return json!({
                "error": format!("无法获取用户信息，Cookie 可能已失效或未登录（{error}）")
            });
        }
        let account = match self.store.try_add(&cookie, &uname) {
            Ok(account) => account,
            Err(error) => {
                return json!({
                    "error": super::safe_error_text(error, "OSError")
                });
            }
        };
        let remark = if !uname.is_empty() {
            uname
        } else if !account.remark.is_empty() {
            account.remark
        } else {
            account.id.chars().take(8).collect::<String>()
        };
        json!({ "id": account.id, "remark": remark, "running": false })
    }

    pub async fn remove_account(&self, params: &Value) -> Value {
        let account_id = param_str(params, "account_id");
        if account_id.is_empty() {
            return json!({ "error": "账号 ID 不能为空" });
        }
        if self.miners.is_running(&account_id) {
            let _ = self.miners.request_stop(&account_id);
        }
        match self.store.remove(&account_id) {
            Ok(true) => {}
            Ok(false) => return json!({ "error": "账号不存在或已被删除" }),
            Err(error) => {
                return json!({ "error": super::safe_error_text(error, "OSError") });
            }
        }
        if let Ok(mut progress) = self.progress.lock() {
            progress.remove(&account_id);
        }
        if let Ok(mut last) = self.last_running.lock() {
            last.remove(&account_id);
        }
        json!({})
    }

    pub async fn rename_account(&self, params: &Value) -> Value {
        let account_id = param_str(params, "account_id");
        let remark = param_str(params, "remark").trim().to_string();
        if account_id.is_empty() {
            return json!({ "error": "账号 ID 不能为空" });
        }
        let account = match self.store.update(&account_id, Some(&remark), None) {
            Ok(Some(account)) => account,
            Ok(None) => return json!({ "error": "账号不存在" }),
            Err(error) => {
                return json!({ "error": super::safe_error_text(error, "OSError") });
            }
        };
        let shown = if account.remark.is_empty() {
            account.id.chars().take(8).collect::<String>()
        } else {
            account.remark.clone()
        };
        let running = self.miners.is_running(&account.id);
        json!({ "id": account.id, "remark": shown, "running": running })
    }

    pub async fn reorder_accounts(&self, params: &Value) -> Value {
        let Some(items) = params.get("ordered_ids").and_then(Value::as_array) else {
            return json!({ "error": "ordered_ids 必须是字符串数组" });
        };
        if !items.iter().all(Value::is_string) {
            return json!({ "error": "ordered_ids 必须是字符串数组" });
        }
        let ids: Vec<String> = items
            .iter()
            .map(|item| item.as_str().unwrap_or_default().to_string())
            .collect();
        match self.store.reorder(&ids) {
            Ok(()) => json!({}),
            Err(error) if error == crate::backend::accounts::REORDER_REJECTED => {
                json!({ "error": error })
            }
            Err(error) => json!({ "error": super::safe_error_text(error, "OSError") }),
        }
    }
}
