//! 日志的账号归属上下文。

use std::cell::RefCell;
use std::future::Future;

// 归属必须绑在任务上，否则跨 await 后日志会归到别的账号。
// 未进入 account_scope 的任务读到的归属为 None，写操作也只作用于已进入的 scope。
tokio::task_local! {
    static CURRENT_ACCOUNT: RefCell<Option<String>>;
}

/// 当前任务发出的日志应归属的账号；未绑定时为 None。
pub fn get_current_account() -> Option<String> {
    CURRENT_ACCOUNT
        .try_with(|cell| cell.borrow().clone())
        .unwrap_or(None)
}

/// 绑定当前任务的账号归属。
pub fn set_current_account(account_id: &str) {
    let _ = CURRENT_ACCOUNT.try_with(|cell| {
        *cell.borrow_mut() = Some(account_id.to_string());
    });
}

/// 解除当前任务的账号归属。
pub fn clear_current_account() {
    let _ = CURRENT_ACCOUNT.try_with(|cell| {
        *cell.borrow_mut() = None;
    });
}

/// 一段时间内把日志归到指定账号，退出时恢复原归属。
///
/// 用于不属于账号自身任务、却要为该账号发日志的位置；没有它这些日志的
/// account_id 是 None，前端按账号过滤时整段丢失。
pub async fn account_scope<F: Future>(account_id: Option<&str>, future: F) -> F::Output {
    match account_id {
        // 空串在 Python 真值判断里为假，不能当成有效账号归属。
        Some(id) if !id.is_empty() => {
            CURRENT_ACCOUNT
                .scope(RefCell::new(Some(id.to_string())), future)
                .await
        }
        _ => future.await,
    }
}
