//! worker 任务的取消与收尾控制。

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use tokio::task::JoinHandle;

use super::miner::BilibiliWatchTimeMiner;
use super::{emit_miner_log, MinerLogLevel, MinerLogSink};
use crate::backend::config::MinerConfig;
use crate::backend::sanitize::sanitize_exception_text;
use crate::backend::watch_time::WatchTimeTracker;

const AUTO_FORCE_STOP_AFTER_SECONDS: f64 = 2.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StopRequestResult {
    NotRunning,
    StoppingStarted,
    ForceRequested,
    AlreadyStopping,
}

impl StopRequestResult {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotRunning => "not_running",
            Self::StoppingStarted => "stopping_started",
            Self::ForceRequested => "force_requested",
            Self::AlreadyStopping => "already_stopping",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PollResult {
    NoThread,
    Running,
    Stopped,
}

impl PollResult {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NoThread => "no_thread",
            Self::Running => "running",
            Self::Stopped => "stopped",
        }
    }
}

#[derive(Default)]
struct ControllerState {
    task: Option<JoinHandle<()>>,
    miner: Option<Arc<BilibiliWatchTimeMiner>>,
    stopping_in_progress: bool,
    stop_poll_started_at: Option<Instant>,
    stop_timeout_warned: bool,
    stop_force_sent: bool,
}

fn lock(state: &Mutex<ControllerState>) -> MutexGuard<'_, ControllerState> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

fn reset_stop_state(state: &mut ControllerState) {
    state.stopping_in_progress = false;
    state.stop_poll_started_at = None;
    state.stop_timeout_warned = false;
    state.stop_force_sent = false;
}

pub struct WorkerController {
    state: Mutex<ControllerState>,
    log: Option<MinerLogSink>,
}

impl WorkerController {
    pub fn new(log: Option<MinerLogSink>) -> Self {
        Self {
            state: Mutex::new(ControllerState::default()),
            log,
        }
    }

    pub fn is_running(&self) -> bool {
        lock(&self.state)
            .task
            .as_ref()
            .is_some_and(|handle| !handle.is_finished())
    }

    pub fn has_thread(&self) -> bool {
        lock(&self.state).task.is_some()
    }

    pub fn miner(&self) -> Option<Arc<BilibiliWatchTimeMiner>> {
        lock(&self.state).miner.clone()
    }

    pub fn start(
        &self,
        config: MinerConfig,
        account_id: String,
        tracker: Arc<WatchTimeTracker>,
    ) -> bool {
        let mut state = lock(&self.state);
        // 已结束的 worker 在轮询收尾完成前仍算「有线程」，这个窗口内不能替换 miner。
        if state.task.is_some() {
            return false;
        }
        reset_stop_state(&mut state);

        let miner = Arc::new(BilibiliWatchTimeMiner::new(
            config,
            Some(tracker),
            account_id,
            self.log.clone(),
        ));
        state.miner = Some(Arc::clone(&miner));

        let log = self.log.clone();
        let handle = tokio::spawn(async move {
            if let Err(err) = miner.run().await {
                // 模板首行必须与旧版 logger.exception 的消息体逐字一致；把详情拼进模板会破坏
                // 文案逐字契约（前端按行消费日志），故脱敏详情换行附在模板之后。
                emit_miner_log(
                    log.as_ref(),
                    MinerLogLevel::Error,
                    &format!("GUI worker crashed\n{}", sanitize_exception_text(&err)),
                );
            }
        });
        state.task = Some(handle);
        true
    }

    pub fn request_stop(&self) -> StopRequestResult {
        let mut state = lock(&self.state);
        if !state
            .task
            .as_ref()
            .is_some_and(|handle| !handle.is_finished())
        {
            state.task = None;
            state.miner = None;
            reset_stop_state(&mut state);
            return StopRequestResult::NotRunning;
        }

        if state.stopping_in_progress {
            let miner = state.miner.clone();
            if let Some(miner) = miner {
                if !state.stop_force_sent {
                    state.stop_force_sent = true;
                    miner.stop(true);
                    emit_miner_log(
                        self.log.as_ref(),
                        MinerLogLevel::Warning,
                        "停止较慢，已请求加速收尾（线程仍需协作式退出）",
                    );
                    return StopRequestResult::ForceRequested;
                }
            }
            emit_miner_log(
                self.log.as_ref(),
                MinerLogLevel::Info,
                "正在停止，请稍候...",
            );
            return StopRequestResult::AlreadyStopping;
        }

        state.stopping_in_progress = true;
        state.stop_poll_started_at = Some(Instant::now());
        state.stop_timeout_warned = false;
        state.stop_force_sent = false;
        if let Some(miner) = state.miner.clone() {
            miner.stop(false);
        }
        emit_miner_log(self.log.as_ref(), MinerLogLevel::Info, "正在停止...");
        StopRequestResult::StoppingStarted
    }

    pub fn poll_shutdown(&self) -> PollResult {
        let mut state = lock(&self.state);
        if state.task.is_none() {
            state.miner = None;
            reset_stop_state(&mut state);
            return PollResult::NoThread;
        }

        if state
            .task
            .as_ref()
            .is_some_and(|handle| !handle.is_finished())
        {
            // 未发出停止请求时绝不计时、绝不强停。
            if !state.stopping_in_progress {
                return PollResult::Running;
            }
            let started_at = state.stop_poll_started_at.get_or_insert_with(Instant::now);
            let elapsed = started_at.elapsed();
            if elapsed >= Duration::from_secs_f64(AUTO_FORCE_STOP_AFTER_SECONDS)
                && !state.stop_force_sent
            {
                if let Some(miner) = state.miner.clone() {
                    state.stop_force_sent = true;
                    miner.stop(true);
                    emit_miner_log(
                        self.log.as_ref(),
                        MinerLogLevel::Warning,
                        &format!(
                            "停止超过 {:.1} 秒，已发送加速收尾请求（等待线程自行退出）",
                            AUTO_FORCE_STOP_AFTER_SECONDS
                        ),
                    );
                }
            }
            if elapsed >= Duration::from_secs(5) && !state.stop_timeout_warned {
                emit_miner_log(
                    self.log.as_ref(),
                    MinerLogLevel::Warning,
                    "停止超过 5 秒，后台线程仍在退出中",
                );
                state.stop_timeout_warned = true;
            }
            return PollResult::Running;
        }

        if state.stopping_in_progress {
            emit_miner_log(self.log.as_ref(), MinerLogLevel::Info, "停止成功");
        } else {
            // 线程已死仍做最终清理，支撑崩溃残留自动回收。
            emit_miner_log(
                self.log.as_ref(),
                MinerLogLevel::Info,
                "后台线程已退出，资源已清理",
            );
        }
        state.task = None;
        state.miner = None;
        reset_stop_state(&mut state);
        PollResult::Stopped
    }
}
