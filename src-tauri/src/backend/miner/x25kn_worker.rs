//! 单账号 x25Kn 连接 worker 的状态机。

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::Duration;

use serde_json::{json, Value};
use tokio::sync::watch;

use super::super::account_log_context::account_scope;
use super::super::client::core::BilibiliClient;
use super::super::client::models::{LiveTraceSession, TaskProgress};
use super::super::config::MinerConfig;
use super::super::error::AppErr;
use super::super::notify::MultiPlatformNotifier;
use super::super::sanitize::sanitize_exception_text;
use super::super::utils::task_ids_fingerprint;
use super::super::watch_time::WatchTimeTracker;
use super::miner::{wait_stop_or_timeout, StopEvent};
use super::{emit_miner_log, MinerLogLevel, MinerLogSink};

type TaskSnapshot = HashMap<String, (f64, f64, i64)>;

async fn wait_stop_signal(receiver: &mut watch::Receiver<bool>) -> bool {
    if *receiver.borrow() {
        return true;
    }
    match receiver.changed().await {
        Ok(()) => *receiver.borrow(),
        Err(_) => true,
    }
}

pub struct X25KnWorker {
    pub uid: i64,
    client: Arc<BilibiliClient>,
    notifier: Arc<MultiPlatformNotifier>,
    config: Arc<RwLock<MinerConfig>>,
    room_id: i64,
    session_id: String,
    primary_session: bool,
    stop_event: StopEvent,
    watch_tracker: Option<Arc<WatchTimeTracker>>,
    account_id: String,
    log: Option<MinerLogSink>,
    // 跨重连保留：断线重连会新建监控循环，放在局部变量会重复推送「任务完成」并重复打印进度。
    last_task_snapshot: Mutex<TaskSnapshot>,
    notified_completed_ids: Mutex<HashSet<String>>,
    task_ids_fingerprint: Mutex<Vec<String>>,
}

impl X25KnWorker {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        client: Arc<BilibiliClient>,
        notifier: Arc<MultiPlatformNotifier>,
        config: Arc<RwLock<MinerConfig>>,
        uid: i64,
        room_id: i64,
        session_id: String,
        primary_session: bool,
        stop_event: StopEvent,
        watch_tracker: Option<Arc<WatchTimeTracker>>,
        account_id: String,
        log: Option<MinerLogSink>,
    ) -> Self {
        Self {
            uid,
            client,
            notifier,
            config,
            room_id,
            session_id,
            primary_session,
            stop_event,
            watch_tracker,
            account_id,
            log,
            last_task_snapshot: Mutex::new(HashMap::new()),
            notified_completed_ids: Mutex::new(HashSet::new()),
            task_ids_fingerprint: Mutex::new(Vec::new()),
        }
    }

    pub async fn stop(&self) {
        self.stop_event.set();
        if let Some(tracker) = &self.watch_tracker {
            tracker.pause();
        }
    }

    fn ctx(&self) -> String {
        if self.session_id.is_empty() {
            format!("房间号：{}", self.room_id)
        } else {
            format!("房间号：{} 会话：{}", self.room_id, self.session_id)
        }
    }

    // 中文标签而非 key=value：前端只按标签着色，字段数量与含义都不同，标签是稳定契约。
    fn emit(&self, level: MinerLogLevel, message: &str, primary_only: bool) {
        let actual = if primary_only && !self.primary_session {
            MinerLogLevel::Debug
        } else {
            level
        };
        emit_miner_log(self.log.as_ref(), actual, message);
    }

    pub async fn run_forever(&self) {
        while !self.stop_event.is_set() {
            let result = self.run_once().await;
            if let Err(err) = result {
                let sanitized = sanitize_exception_text(&err);
                let detail = if sanitized.trim().is_empty() {
                    format!("'{}: {}'", err.class(), err.message)
                } else {
                    sanitized
                };
                self.emit(
                    MinerLogLevel::Warning,
                    &format!("房间号：{} x25Kn 运行异常，{}", self.room_id, detail),
                    true,
                );
            }
            if !self.stop_event.is_set() {
                let delay = self
                    .config
                    .read()
                    .unwrap_or_else(PoisonError::into_inner)
                    .reconnect_delay_seconds;
                let mut receiver = self.stop_event.subscribe();
                let _ =
                    wait_stop_or_timeout(&mut receiver, Duration::from_secs(delay.max(1) as u64))
                        .await;
            }
        }
    }

    async fn run_once(&self) -> Result<(), AppErr> {
        enum Outcome {
            Stop,
            Heartbeat(Result<(), AppErr>),
            Monitor(Result<(), AppErr>),
        }

        let mut heartbeat = Box::pin(self.trace_heartbeat_loop());
        let mut monitor = Box::pin(self.task_monitor_loop());
        let mut stop_receiver = self.stop_event.subscribe();
        let outcome = tokio::select! {
            _ = wait_stop_signal(&mut stop_receiver) => Outcome::Stop,
            result = &mut heartbeat => Outcome::Heartbeat(result),
            result = &mut monitor, if self.primary_session => Outcome::Monitor(result),
        };

        match outcome {
            Outcome::Stop => Ok(()),
            Outcome::Heartbeat(Err(err)) | Outcome::Monitor(Err(err)) => {
                emit_miner_log(
                    self.log.as_ref(),
                    MinerLogLevel::Error,
                    &format!(
                        "{} 子任务异常退出，{}",
                        self.ctx(),
                        sanitize_exception_text(&err)
                    ),
                );
                Err(err)
            }
            Outcome::Heartbeat(Ok(())) | Outcome::Monitor(Ok(())) => {
                Err(AppErr::new("RuntimeError", "x25Kn 子任务意外退出"))
            }
        }
    }

    async fn enter_session(&self) -> Result<LiveTraceSession, AppErr> {
        self.client.room_entry_action(self.room_id).await?;
        self.client.live_trace_enter(self.room_id).await
    }

    async fn trace_heartbeat_loop(&self) -> Result<(), AppErr> {
        let mut session: Option<LiveTraceSession> = None;
        let mut wait_seconds: i64 = 60;
        while !self.stop_event.is_set() {
            let attempt = match session.take() {
                None => match self.enter_session().await {
                    Ok(new_session) => {
                        wait_seconds = new_session.heartbeat_interval.max(5);
                        if let Some(tracker) = &self.watch_tracker {
                            tracker.resume();
                        }
                        self.emit(
                            MinerLogLevel::Info,
                            &format!("房间号：{} 观看时长上报已启动", self.room_id),
                            true,
                        );
                        Ok(new_session)
                    }
                    Err(err) => Err(err),
                },
                Some(current) => match self.client.live_trace_heartbeat(current).await {
                    Ok(new_session) => {
                        wait_seconds = new_session.heartbeat_interval.max(5);
                        if let Some(tracker) = &self.watch_tracker {
                            // resume 幂等：多房间共享同一 tracker 时，健康房间心跳成功
                            // 即恢复被无关房间失败冻结的本地估算。
                            tracker.resume();
                        }
                        emit_miner_log(
                            self.log.as_ref(),
                            MinerLogLevel::Debug,
                            &format!(
                                "{} x25Kn heartbeat success 序号：{} ETS：{} 间隔：{}s",
                                self.ctx(),
                                new_session.seq_id,
                                new_session.ets,
                                wait_seconds
                            ),
                        );
                        Ok(new_session)
                    }
                    Err(err) => Err(err),
                },
            };
            match attempt {
                Ok(new_session) => session = Some(new_session),
                Err(err) => {
                    let sanitized = sanitize_exception_text(&err.message);
                    let detail = if sanitized.trim().is_empty() {
                        format!("'{}: {}'", err.class(), err.message)
                    } else {
                        sanitized
                    };
                    if let Some(tracker) = &self.watch_tracker {
                        tracker.pause();
                    }
                    self.emit(
                        MinerLogLevel::Warning,
                        &format!(
                            "房间号：{} 观看时长上报失败[{}]，{}",
                            self.room_id,
                            err.class(),
                            detail
                        ),
                        true,
                    );
                    session = None;
                    let reconnect = self
                        .config
                        .read()
                        .unwrap_or_else(PoisonError::into_inner)
                        .reconnect_delay_seconds;
                    wait_seconds = i64::from(reconnect.max(5));
                }
            }
            let mut receiver = self.stop_event.subscribe();
            if wait_stop_or_timeout(
                &mut receiver,
                Duration::from_secs(wait_seconds.max(1) as u64),
            )
            .await
            {
                return Ok(());
            }
        }
        Ok(())
    }

    async fn task_monitor_loop(&self) -> Result<(), AppErr> {
        loop {
            if self.stop_event.is_set() {
                return Ok(());
            }
            let (task_ids, interval, reconnect, notify_on_complete) = {
                let config = self.config.read().unwrap_or_else(PoisonError::into_inner);
                (
                    config.task_ids.clone(),
                    config.task_query_interval_seconds,
                    config.reconnect_delay_seconds,
                    config.notify_on_task_complete,
                )
            };
            let fingerprint =
                task_ids_fingerprint(&Value::Array(task_ids.iter().map(|id| json!(id)).collect()));
            {
                let mut current = self
                    .task_ids_fingerprint
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                if fingerprint != *current {
                    *current = fingerprint;
                    // 只清空，不重新绑定：快照与去重集合必须始终是实例持有的那一组。
                    self.last_task_snapshot
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .clear();
                    self.notified_completed_ids
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .clear();
                }
            }

            let mut wait_seconds = interval.max(10);
            if task_ids.is_empty() {
                let mut receiver = self.stop_event.subscribe();
                if wait_stop_or_timeout(
                    &mut receiver,
                    Duration::from_secs(wait_seconds.max(1) as u64),
                )
                .await
                {
                    return Ok(());
                }
                continue;
            }

            match self.client.get_task_progress(&task_ids).await {
                Ok(progresses) => {
                    if progresses.is_empty() {
                        emit_miner_log(
                            self.log.as_ref(),
                            MinerLogLevel::Warning,
                            "未获取到任务进度，请检查任务 ID 是否正确",
                        );
                    } else {
                        for task in &progresses {
                            let key = task.task_id.clone();
                            let current = (
                                task.cur_value.as_f64().unwrap_or(0.0),
                                task.limit_value.as_f64().unwrap_or(0.0),
                                task.status,
                            );
                            let previous = self
                                .last_task_snapshot
                                .lock()
                                .unwrap_or_else(PoisonError::into_inner)
                                .get(&key)
                                .copied();
                            let completed = task.is_completed();
                            {
                                let mut notified = self
                                    .notified_completed_ids
                                    .lock()
                                    .unwrap_or_else(PoisonError::into_inner);
                                // 周期任务重置后进度归零、状态复位：清出去重集合让下个周期再通知。
                                if previous.is_some() && notified.contains(&key) && !completed {
                                    notified.remove(&key);
                                }
                                if previous != Some(current) {
                                    self.emit(
                                        MinerLogLevel::Info,
                                        &format!(
                                            "任务进度 {} {}/{}",
                                            task.task_name, task.cur_value, task.limit_value
                                        ),
                                        true,
                                    );
                                    self.last_task_snapshot
                                        .lock()
                                        .unwrap_or_else(PoisonError::into_inner)
                                        .insert(key.clone(), current);
                                }
                                if notify_on_complete && completed && !notified.contains(&key) {
                                    notified.insert(key.clone());
                                    self.emit(
                                        MinerLogLevel::Info,
                                        &format!(
                                            "任务完成 {} ({}/{})",
                                            task.task_name, task.cur_value, task.limit_value
                                        ),
                                        true,
                                    );
                                    self.dispatch_task_complete_notification(task.clone());
                                }
                            }
                        }
                    }
                }
                Err(err) => {
                    emit_miner_log(
                        self.log.as_ref(),
                        MinerLogLevel::Debug,
                        &format!("查询任务进度失败，{}", sanitize_exception_text(&err)),
                    );
                    wait_seconds = reconnect.max(10);
                }
            }

            let mut receiver = self.stop_event.subscribe();
            if wait_stop_or_timeout(
                &mut receiver,
                Duration::from_secs(wait_seconds.max(1) as u64),
            )
            .await
            {
                return Ok(());
            }
        }
    }

    fn dispatch_task_complete_notification(&self, task: TaskProgress) {
        let notifier = Arc::clone(&self.notifier);
        let room_id = self.room_id;
        let account_id = self.account_id.clone();
        let log = self.log.clone();
        tokio::spawn(async move {
            account_scope(Some(&account_id), async {
                if !notifier.enabled() {
                    return;
                }
                let title = "直播掉宝任务完成";
                let body = format!(
                    "房间号：{}\n任务: {}\n进度: {}/{}",
                    room_id, task.task_name, task.cur_value, task.limit_value
                );
                let sent = notifier.notify(title, &body).await;
                if sent {
                    emit_miner_log(
                        log.as_ref(),
                        MinerLogLevel::Info,
                        &format!("已发送通知，{}", task.task_name),
                    );
                }
            })
            .await;
        });
    }
}
