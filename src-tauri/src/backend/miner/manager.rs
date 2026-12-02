//! 多账号会话的启动、停止与状态汇总。

use std::collections::HashMap;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use super::miner::BilibiliWatchTimeMiner;
use super::worker_controller::{PollResult, StopRequestResult, WorkerController};
use super::{emit_miner_log, panic_payload_text, MinerLogLevel, MinerLogSink};
use crate::backend::account_log_context::account_scope;
use crate::backend::config::MinerConfig;
use crate::backend::sanitize::sanitize_exception_text;
use crate::backend::utils::format_room_ids;
use crate::backend::watch_time::WatchTimeTracker;

type ConfigBuilder = Box<dyn Fn(&str) -> MinerConfig + Send + Sync>;
type StateListener = Arc<dyn Fn(&str, bool) + Send + Sync>;

struct AccountSession {
    controller: Arc<WorkerController>,
    tracker: Arc<WatchTimeTracker>,
}

struct ManagerState {
    sessions: HashMap<String, AccountSession>,
    listeners: Vec<StateListener>,
}

fn lock(state: &Mutex<ManagerState>) -> MutexGuard<'_, ManagerState> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

pub struct AccountMinerManager {
    config_builder: ConfigBuilder,
    state: Mutex<ManagerState>,
    log: Option<MinerLogSink>,
}

impl AccountMinerManager {
    pub fn new(config_builder: ConfigBuilder, log: Option<MinerLogSink>) -> Self {
        Self {
            config_builder,
            state: Mutex::new(ManagerState {
                sessions: HashMap::new(),
                listeners: Vec::new(),
            }),
            log,
        }
    }

    pub fn add_state_listener(&self, listener: StateListener) {
        lock(&self.state).listeners.push(listener);
    }

    fn notify(&self, account_id: &str, running: bool) {
        let listeners = lock(&self.state).listeners.clone();
        for listener in listeners {
            if let Err(payload) = catch_unwind(AssertUnwindSafe(|| listener(account_id, running))) {
                emit_miner_log(
                    self.log.as_ref(),
                    MinerLogLevel::Error,
                    &format!(
                        "账号状态监听器异常，{}",
                        sanitize_exception_text(panic_payload_text(&*payload))
                    ),
                );
            }
        }
    }

    pub fn is_running(&self, account_id: &str) -> bool {
        lock(&self.state)
            .sessions
            .get(account_id)
            .is_some_and(|session| session.controller.is_running())
    }

    pub fn running_count(&self) -> usize {
        lock(&self.state)
            .sessions
            .values()
            .filter(|session| session.controller.is_running())
            .count()
    }

    pub fn tracker(&self, account_id: &str) -> Option<Arc<WatchTimeTracker>> {
        lock(&self.state)
            .sessions
            .get(account_id)
            .map(|session| Arc::clone(&session.tracker))
    }

    pub fn is_login_invalidated(&self, account_id: &str) -> bool {
        let session = {
            lock(&self.state)
                .sessions
                .get(account_id)
                .map(|session| Arc::clone(&session.controller))
        };
        session.is_some_and(|controller| {
            controller
                .miner()
                .is_some_and(|miner| miner.login_invalidated())
        })
    }

    pub async fn start(&self, account_id: &str, remark: &str, cookie: &str) -> bool {
        let log = self.log.clone();
        if cookie.trim().is_empty() {
            emit_miner_log(
                log.as_ref(),
                MinerLogLevel::Warning,
                &format!(
                    "账号：{} Cookie 为空，无法启动",
                    if remark.is_empty() {
                        account_id
                    } else {
                        remark
                    }
                ),
            );
            return false;
        }

        let (controller, tracker) = {
            let mut state = lock(&self.state);
            if let Some(session) = state.sessions.get(account_id) {
                if session.controller.is_running() {
                    return false;
                }
            }
            let session = state
                .sessions
                .entry(account_id.to_string())
                .or_insert_with(|| AccountSession {
                    controller: Arc::new(WorkerController::new(log.clone())),
                    tracker: Arc::new(WatchTimeTracker::new()),
                });
            (
                Arc::clone(&session.controller),
                Arc::clone(&session.tracker),
            )
        };

        let mut config = (self.config_builder)(cookie);
        config.cookie = cookie.to_string();
        tracker.reset();
        let room_ids = config.room_ids.clone();
        let thread_count = config.thread_count;
        let started = controller.start(config, account_id.to_string(), Arc::clone(&tracker));
        if started {
            // 这条日志在发起启动的任务里发出，而账号身份只绑定在 miner 自己的任务上；
            // 不补归属它就会因 account_id 为 None 而被按账号过滤掉。
            let label = if remark.is_empty() {
                account_id.chars().take(8).collect::<String>()
            } else {
                remark.to_string()
            };
            account_scope(Some(account_id), async {
                emit_miner_log(
                    log.as_ref(),
                    MinerLogLevel::Info,
                    &format!(
                        "挂宝已启动 账号：{} 房间号：{} 线程数：{}",
                        label,
                        format_room_ids(&room_ids),
                        thread_count
                    ),
                );
            })
            .await;
            self.notify(account_id, true);
        }
        started
    }

    pub fn request_stop(&self, account_id: &str) -> StopRequestResult {
        let controller = {
            lock(&self.state)
                .sessions
                .get(account_id)
                .map(|session| Arc::clone(&session.controller))
        };
        let Some(controller) = controller else {
            return StopRequestResult::NotRunning;
        };
        let result = controller.request_stop();
        if matches!(
            result,
            StopRequestResult::StoppingStarted | StopRequestResult::NotRunning
        ) {
            self.notify(account_id, false);
        }
        result
    }

    pub fn poll_shutdown(&self, account_id: &str) -> PollResult {
        let session = {
            lock(&self.state).sessions.get(account_id).map(|session| {
                (
                    Arc::clone(&session.controller),
                    Arc::clone(&session.tracker),
                )
            })
        };
        let Some((controller, tracker)) = session else {
            return PollResult::NoThread;
        };
        let result = controller.poll_shutdown();
        if result == PollResult::Stopped {
            tracker.pause();
            self.notify(account_id, false);
        }
        result
    }

    /// 只在会话完全停止时回收，避免删除账号后 controller/tracker 常驻内存。
    pub fn discard_session(&self, account_id: &str) {
        let mut state = lock(&self.state);
        let removable = state.sessions.get(account_id).is_some_and(|session| {
            !session.controller.is_running() && !session.controller.has_thread()
        });
        if removable {
            state.sessions.remove(account_id);
        }
    }

    pub fn running_miners(&self) -> Vec<Arc<BilibiliWatchTimeMiner>> {
        lock(&self.state)
            .sessions
            .values()
            .filter(|session| session.controller.is_running())
            .filter_map(|session| session.controller.miner())
            .collect()
    }

    pub fn stop_all(&self, force: bool) -> bool {
        let controllers: Vec<Arc<WorkerController>> = lock(&self.state)
            .sessions
            .values()
            .map(|session| Arc::clone(&session.controller))
            .collect();
        let mut all_ok = true;
        for controller in controllers {
            let Some(miner) = controller.miner() else {
                continue;
            };
            if let Err(payload) = catch_unwind(AssertUnwindSafe(|| miner.stop(force))) {
                emit_miner_log(
                    self.log.as_ref(),
                    MinerLogLevel::Error,
                    &format!(
                        "停止账号会话失败，{}",
                        sanitize_exception_text(panic_payload_text(&*payload))
                    ),
                );
                all_ok = false;
            }
        }
        all_ok
    }

    pub fn shutdown_states(&self) -> HashMap<String, String> {
        lock(&self.state)
            .sessions
            .iter()
            .map(|(account_id, session)| {
                let state = if session.controller.is_running() {
                    "running"
                } else {
                    "idle"
                };
                (account_id.clone(), state.to_string())
            })
            .collect()
    }
}
