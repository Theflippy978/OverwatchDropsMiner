//! 单账号挂宝主循环与看门狗。

use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::{Duration, Instant};

use futures_util::future::FutureExt;
use tokio::sync::{watch, Mutex as AsyncMutex};
use tokio::time::sleep;

use super::super::account_log_context::account_scope;
use super::super::client::core::BilibiliClient;
use super::super::config::MinerConfig;
use super::super::error::AppErr;
use super::super::notify::MultiPlatformNotifier;
use super::super::sanitize::sanitize_exception_text;
use super::super::utils::format_room_ids;
use super::super::watch_time::WatchTimeTracker;
use super::x25kn_worker::X25KnWorker;
use super::{client_log_sink, emit_miner_log, panic_payload_text, MinerLogLevel, MinerLogSink};

const LOGIN_WATCHDOG_INTERVAL_SECONDS: u64 = 60;

#[derive(Clone)]
pub struct StopEvent {
    tx: Arc<watch::Sender<bool>>,
}

impl Default for StopEvent {
    fn default() -> Self {
        Self::new()
    }
}

impl StopEvent {
    pub fn new() -> Self {
        let (tx, _) = watch::channel(false);
        Self { tx: Arc::new(tx) }
    }

    pub fn is_set(&self) -> bool {
        *self.tx.borrow()
    }

    pub fn set(&self) {
        let _ = self.tx.send(true);
    }

    pub fn subscribe(&self) -> watch::Receiver<bool> {
        self.tx.subscribe()
    }
}

pub(crate) async fn wait_stop_or_timeout(
    receiver: &mut watch::Receiver<bool>,
    timeout: Duration,
) -> bool {
    if *receiver.borrow() {
        return true;
    }
    match tokio::time::timeout(timeout, receiver.changed()).await {
        Ok(Ok(())) => *receiver.borrow(),
        Ok(Err(_)) => true,
        Err(_) => false,
    }
}

#[derive(Clone, Copy)]
struct SessionPlan {
    room_id: i64,
    session_no: i32,
}

struct SessionTask {
    name: String,
    handle: tokio::task::JoinHandle<()>,
}

fn preview_stuck_names(names: &[String]) -> String {
    let mut preview = names.iter().take(5).cloned().collect::<Vec<_>>().join(", ");
    if names.len() > 5 {
        preview.push_str(&format!(" ... 共 {} 个", names.len()));
    }
    preview
}

pub struct BilibiliWatchTimeMiner {
    config: Arc<RwLock<MinerConfig>>,
    watch_tracker: Option<Arc<WatchTimeTracker>>,
    account_id: String,
    stop_event: StopEvent,
    force_stop_requested: AtomicBool,
    login_invalidated: AtomicBool,
    uid: Mutex<Option<i64>>,
    notifier: Arc<MultiPlatformNotifier>,
    clients: AsyncMutex<Vec<Arc<BilibiliClient>>>,
    log: Option<MinerLogSink>,
}

impl BilibiliWatchTimeMiner {
    pub fn new(
        config: MinerConfig,
        watch_tracker: Option<Arc<WatchTimeTracker>>,
        account_id: String,
        log: Option<MinerLogSink>,
    ) -> Self {
        let notifier = Arc::new(MultiPlatformNotifier::new(Some(config.notify_urls.clone())));
        Self {
            config: Arc::new(RwLock::new(config)),
            watch_tracker,
            account_id,
            stop_event: StopEvent::new(),
            force_stop_requested: AtomicBool::new(false),
            login_invalidated: AtomicBool::new(false),
            uid: Mutex::new(None),
            notifier,
            clients: AsyncMutex::new(Vec::new()),
            log,
        }
    }

    pub fn uid(&self) -> Option<i64> {
        self.uid
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .copied()
    }

    pub fn login_invalidated(&self) -> bool {
        self.login_invalidated.load(Ordering::SeqCst)
    }

    pub fn config(&self) -> Arc<RwLock<MinerConfig>> {
        Arc::clone(&self.config)
    }

    pub fn update_notifier(&self, urls: Vec<String>) {
        self.config
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .notify_urls = urls.clone();
        self.notifier.update_urls(Some(urls));
    }

    pub fn stop(&self, force: bool) {
        // force 不改变停止语义，只让收尾阶段用更短的预算。
        if force {
            self.force_stop_requested.store(true, Ordering::SeqCst);
        }
        self.stop_event.set();
    }

    pub async fn run(self: Arc<Self>) -> Result<(), AppErr> {
        let account_id = self.account_id.clone();
        account_scope(Some(&account_id), self.run_impl()).await
    }

    async fn probe_login(&self) -> Result<(Option<i64>, String), AppErr> {
        let cookie = self
            .config
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .cookie
            .clone();
        let client = BilibiliClient::new(&cookie, client_log_sink(self.log.clone()));
        client.get_self_info().await
    }

    async fn run_impl(self: Arc<Self>) -> Result<(), AppErr> {
        self.force_stop_requested.store(false, Ordering::SeqCst);
        self.login_invalidated.store(false, Ordering::SeqCst);

        // 启动探测带一次重试并给出明确文案：瞬时网络错误不应被笼统归为 worker 崩溃，
        // 用户需要区分网络抖动和 Cookie 失效。
        let mut probe_error: Option<AppErr> = None;
        let mut uid: Option<i64> = None;
        let mut uname = String::new();
        for attempt in 0..2 {
            match self.probe_login().await {
                Ok((candidate_uid, candidate_name)) => {
                    uid = candidate_uid;
                    uname = candidate_name;
                    probe_error = None;
                    break;
                }
                Err(err) => {
                    emit_miner_log(
                        self.log.as_ref(),
                        MinerLogLevel::Warning,
                        &format!("启动登录检测失败（第 {}/2 次）：{}", attempt + 1, err),
                    );
                    probe_error = Some(err);
                    if attempt == 0 {
                        sleep(Duration::from_secs(1)).await;
                    }
                }
            }
        }
        if let Some(err) = probe_error {
            return Err(AppErr::new(
                "RuntimeError",
                format!("启动登录检测失败，请检查网络后重试，错误为 {}", err),
            ));
        }
        *self.uid.lock().unwrap_or_else(PoisonError::into_inner) = uid;
        if uid.is_none() {
            self.login_invalidated.store(true, Ordering::SeqCst);
            return Err(AppErr::new("RuntimeError", "Cookie 已失效，无法启动"));
        }
        emit_miner_log(
            self.log.as_ref(),
            MinerLogLevel::Info,
            &format!("登录成功 账号：{} UID：{}", uname, uid.unwrap_or_default()),
        );

        let (room_ids, thread_count, task_ids_present, task_interval, notify_count) = {
            let config = self.config.read().unwrap_or_else(PoisonError::into_inner);
            (
                config.room_ids.clone(),
                config.thread_count,
                !config.task_ids.is_empty(),
                config.task_query_interval_seconds,
                config.notify_urls.len(),
            )
        };
        emit_miner_log(
            self.log.as_ref(),
            MinerLogLevel::Info,
            &format!(
                "开始运行 房间号：{} 线程数：{}",
                format_room_ids(&room_ids),
                thread_count
            ),
        );
        if task_ids_present {
            emit_miner_log(
                self.log.as_ref(),
                MinerLogLevel::Info,
                &format!("任务追踪已开启 间隔：{}s", task_interval),
            );
        } else {
            emit_miner_log(
                self.log.as_ref(),
                MinerLogLevel::Info,
                "任务追踪未开启（未设置任务 ID）",
            );
        }
        if self.notifier.enabled() {
            emit_miner_log(
                self.log.as_ref(),
                MinerLogLevel::Info,
                &format!("通知推送已开启（{} 个地址）", notify_count),
            );
        } else if notify_count > 0 {
            emit_miner_log(
                self.log.as_ref(),
                MinerLogLevel::Warning,
                "通知地址已配置但推送服务不可用",
            );
        }

        let mut plans = Vec::new();
        for room_id in &room_ids {
            for session_no in 1..=thread_count {
                plans.push(SessionPlan {
                    room_id: *room_id,
                    session_no,
                });
            }
        }

        let mut next_login_check =
            Instant::now() + Duration::from_secs(LOGIN_WATCHDOG_INTERVAL_SECONDS);
        let mut sessions: Vec<SessionTask> = Vec::new();

        // 会话启动放在收尾保护内：启动到一半失败时，已启动的会话也必须经由
        // 收尾收到停止信号并被跟踪，否则会一直等错峰再建连。
        let main_loop = async {
            for (index, plan) in plans.iter().enumerate() {
                let name = format!("room-{}-s{}", plan.room_id, plan.session_no);
                let miner = Arc::clone(&self);
                let account_id = self.account_id.clone();
                let log_for_task = self.log.clone();
                let session_plan = *plan;
                let handle = tokio::spawn(async move {
                    account_scope(Some(&account_id), async {
                        // 意外异常只终结当前会话，不做全局停机；其余会话与主循环继续运行。
                        let outcome = AssertUnwindSafe(miner.session_loop(session_plan, index + 1))
                            .catch_unwind()
                            .await;
                        if let Err(payload) = outcome {
                            emit_miner_log(
                                log_for_task.as_ref(),
                                MinerLogLevel::Error,
                                &format!(
                                    "房间号连接异常退出，{}",
                                    sanitize_exception_text(panic_payload_text(&*payload))
                                ),
                            );
                        }
                    })
                    .await;
                });
                sessions.push(SessionTask { name, handle });
            }

            loop {
                if self.stop_event.is_set() {
                    break;
                }
                if !sessions.iter().any(|session| !session.handle.is_finished()) {
                    break;
                }
                if Instant::now() >= next_login_check {
                    match self.probe_login().await {
                        Ok((Some(checked_uid), _)) => {
                            let known_uid = self
                                .uid
                                .lock()
                                .unwrap_or_else(PoisonError::into_inner)
                                .unwrap_or_default();
                            if checked_uid != known_uid {
                                emit_miner_log(
                                    self.log.as_ref(),
                                    MinerLogLevel::Error,
                                    "Cookie 所属账号已变化，正在自动停止",
                                );
                                self.login_invalidated.store(true, Ordering::SeqCst);
                                self.stop_event.set();
                                break;
                            }
                        }
                        Ok((None, _)) => {
                            emit_miner_log(
                                self.log.as_ref(),
                                MinerLogLevel::Error,
                                "Cookie 已失效，正在自动停止",
                            );
                            self.login_invalidated.store(true, Ordering::SeqCst);
                            self.stop_event.set();
                            break;
                        }
                        Err(err) => {
                            emit_miner_log(
                                self.log.as_ref(),
                                MinerLogLevel::Warning,
                                &format!(
                                    "登录状态复检失败，将稍后重试，{}",
                                    sanitize_exception_text(&err)
                                ),
                            );
                        }
                    }
                    next_login_check =
                        Instant::now() + Duration::from_secs(LOGIN_WATCHDOG_INTERVAL_SECONDS);
                }
                // 等停止事件而不是逐个 join：逐个 join 会让一轮耗时随会话数增长，
                // 登录复检被推后到远超复检间隔。
                let mut receiver = self.stop_event.subscribe();
                let _ = wait_stop_or_timeout(&mut receiver, Duration::from_millis(100)).await;
            }
        };
        main_loop.await;

        let force = self.force_stop_requested.load(Ordering::SeqCst);
        self.stop(force);
        let join_timeout = if force { 1.2 } else { 3.0 };
        let join_seconds = if force { 8.0 } else { 20.0 };
        let join_deadline = Instant::now() + Duration::from_secs_f64(join_seconds);
        let mut gave_up = false;
        let mut next_warning_at = Instant::now() + Duration::from_secs_f64(join_timeout);
        loop {
            sessions.retain(|session| !session.handle.is_finished());
            if sessions.is_empty() {
                break;
            }
            if Instant::now() >= join_deadline {
                gave_up = true;
                break;
            }
            // 短等待而非逐个 join：等待方是运行中的持有者任务，短等待不会阻塞其它账号。
            sleep(Duration::from_millis(200)).await;
            if Instant::now() >= next_warning_at {
                let names = sessions
                    .iter()
                    .map(|session| session.name.clone())
                    .collect::<Vec<_>>();
                if !names.is_empty() {
                    emit_miner_log(
                        self.log.as_ref(),
                        MinerLogLevel::Warning,
                        &format!(
                            "停止未完成，仍有线程未退出，{}",
                            preview_stuck_names(&names)
                        ),
                    );
                }
                next_warning_at = Instant::now() + Duration::from_secs_f64(join_timeout);
            }
        }

        if gave_up {
            let names = sessions
                .iter()
                .map(|session| session.name.clone())
                .collect::<Vec<_>>();
            emit_miner_log(
                self.log.as_ref(),
                MinerLogLevel::Error,
                &format!(
                    "等待 {:.1} 秒后仍有 {} 个连接线程未退出，放弃等待并已强制终止残留任务，{}",
                    join_seconds,
                    names.len(),
                    preview_stuck_names(&names)
                ),
            );
            for session in &sessions {
                session.handle.abort();
            }
            for session in sessions {
                let _ = session.handle.await;
            }
        }

        emit_miner_log(self.log.as_ref(), MinerLogLevel::Info, "所有连接已停止");
        self.clients.lock().await.clear();
        Ok(())
    }

    async fn session_loop(&self, plan: SessionPlan, thread_index: usize) {
        // 1s 错峰是 128 连接下实测出的下限：更密会触发服务端限流或打满本地代理。
        if thread_index > 1 {
            let mut receiver = self.stop_event.subscribe();
            if wait_stop_or_timeout(
                &mut receiver,
                Duration::from_secs((thread_index - 1) as u64),
            )
            .await
            {
                return;
            }
        }
        if self.stop_event.is_set() {
            return;
        }

        let cookie = self
            .config
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .cookie
            .clone();
        let mut client = BilibiliClient::new(&cookie, client_log_sink(self.log.clone()));
        let client = {
            let mut clients = self.clients.lock().await;
            // 建 client 期间配置里的 Cookie 可能已被热更新；注册与更新共用这把锁。
            let latest = self
                .config
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .cookie
                .clone();
            client.update_cookie(&latest).await;
            let client = Arc::new(client);
            clients.push(Arc::clone(&client));
            client
        };

        let existing_uid = self
            .uid
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .copied();
        let uid = match existing_uid {
            Some(uid) => uid,
            None => match client.get_self_info().await {
                Ok((Some(uid), _)) => {
                    let mut guard = self.uid.lock().unwrap_or_else(PoisonError::into_inner);
                    if guard.is_none() {
                        *guard = Some(uid);
                    }
                    guard.unwrap_or(uid)
                }
                Ok((None, _)) => {
                    emit_miner_log(
                        self.log.as_ref(),
                        MinerLogLevel::Error,
                        &format!(
                            "房间号：{} 连接：#{} 获取用户信息返回空 UID，本次连接退出",
                            plan.room_id, plan.session_no
                        ),
                    );
                    let mut clients = self.clients.lock().await;
                    if let Some(index) = clients
                        .iter()
                        .position(|current| Arc::ptr_eq(current, &client))
                    {
                        clients.remove(index);
                    }
                    return;
                }
                Err(err) => {
                    emit_miner_log(
                        self.log.as_ref(),
                        MinerLogLevel::Error,
                        &format!(
                            "房间号：{} 连接：#{} 获取用户信息失败，本次连接退出，{}",
                            plan.room_id,
                            plan.session_no,
                            sanitize_exception_text(&err)
                        ),
                    );
                    let mut clients = self.clients.lock().await;
                    if let Some(index) = clients
                        .iter()
                        .position(|current| Arc::ptr_eq(current, &client))
                    {
                        clients.remove(index);
                    }
                    return;
                }
            },
        };

        let stop_event = StopEvent::new();
        let worker = Arc::new(X25KnWorker::new(
            Arc::clone(&client),
            Arc::clone(&self.notifier),
            Arc::clone(&self.config),
            uid,
            plan.room_id,
            format!("s{}", plan.session_no),
            plan.session_no == 1,
            stop_event,
            if plan.session_no == 1 {
                self.watch_tracker.clone()
            } else {
                None
            },
            self.account_id.clone(),
            self.log.clone(),
        ));
        let worker_for_task = Arc::clone(&worker);
        let account_id = self.account_id.clone();
        let worker_handle = tokio::spawn(async move {
            account_scope(Some(&account_id), worker_for_task.run_forever()).await;
        });
        // 上方「开始运行」已概括总量，逐连接明细降为 DEBUG，避免 60 线程刷满日志。
        emit_miner_log(
            self.log.as_ref(),
            MinerLogLevel::Debug,
            &format!("房间号：{} 连接：#{} 已启动", plan.room_id, plan.session_no),
        );

        loop {
            let mut receiver = self.stop_event.subscribe();
            if wait_stop_or_timeout(&mut receiver, Duration::from_secs(1)).await {
                break;
            }
        }

        let stop_ok = AssertUnwindSafe(worker.stop()).catch_unwind().await.is_ok();
        worker_handle.abort();
        let joined = tokio::time::timeout(Duration::from_secs(5), worker_handle)
            .await
            .is_ok();
        if !stop_ok || !joined {
            emit_miner_log(
                self.log.as_ref(),
                MinerLogLevel::Debug,
                &format!(
                    "停止 worker 失败 房间号：{} 会话：{}",
                    plan.room_id, plan.session_no
                ),
            );
        }
        let mut clients = self.clients.lock().await;
        if let Some(index) = clients
            .iter()
            .position(|current| Arc::ptr_eq(current, &client))
        {
            clients.remove(index);
        }
    }
}
