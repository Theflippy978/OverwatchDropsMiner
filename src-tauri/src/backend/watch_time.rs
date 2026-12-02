//! 观看时长估算：单调时钟累计与速率外推。

use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Instant;

#[derive(Debug, Default)]
struct WatchTimeState {
    accumulated: f64,
    started_at: Option<Instant>,
}

// 累计状态被 poison 后仍可安全读取：内层只做浮点加法与时钟读取，不会留下
// 半写入的不变量；为一次 panic 让整条观看计时链路失效不值得。
fn lock_state(state: &Mutex<WatchTimeState>) -> MutexGuard<'_, WatchTimeState> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

/// 只在连接健康的时段累计：断连期间暂停，重连卡顿才不会被算成观看进度。
#[derive(Debug, Default)]
pub struct WatchTimeTracker {
    state: Mutex<WatchTimeState>,
}

impl WatchTimeTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn resume(&self) {
        let mut state = lock_state(&self.state);
        if state.started_at.is_none() {
            state.started_at = Some(Instant::now());
        }
    }

    pub fn pause(&self) {
        let mut state = lock_state(&self.state);
        if let Some(started_at) = state.started_at.take() {
            // 单调时钟差应为非负；仍夹一次下限，避免异常时钟把累计值倒扣。
            state.accumulated += started_at.elapsed().as_secs_f64().max(0.0);
        }
    }

    pub fn elapsed_seconds(&self) -> f64 {
        let state = lock_state(&self.state);
        let mut current = state.accumulated;
        if let Some(started_at) = state.started_at {
            current += started_at.elapsed().as_secs_f64().max(0.0);
        }
        current
    }

    pub fn reset(&self) {
        let mut state = lock_state(&self.state);
        state.accumulated = 0.0;
        state.started_at = None;
    }
}

/// 按已观察到的服务端进度速率外推剩余时长；速率不可信时按 1:1 回退。
/// 保留 Option 是为了让调用方保留「无数据」时的 -- 分支。
pub fn estimate_remaining_seconds(
    elapsed_seconds: f64,
    cur_value: f64,
    limit_value: f64,
) -> Option<f64> {
    let remaining_minutes = limit_value - cur_value;
    if remaining_minutes <= 0.0 {
        return Some(0.0);
    }
    let elapsed_minutes = elapsed_seconds / 60.0;
    if elapsed_minutes >= 1.0 && cur_value > 0.0 {
        let rate = cur_value / elapsed_minutes;
        if rate > 0.05 {
            return Some(remaining_minutes / rate * 60.0);
        }
    }
    Some(remaining_minutes * 60.0)
}
