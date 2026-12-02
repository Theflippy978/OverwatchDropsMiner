//! B 站 API 客户端组装与会话管理。

use std::collections::HashSet;
use std::future::Future;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::future::join_all;
use reqwest::{redirect::Policy, Client, Response};
use serde_json::{json, Value};
use tokio::sync::Mutex;
use tokio::time::sleep;

use super::super::error::AppErr;
use super::super::sanitize::sanitize_exception_text;
use super::super::utils::{is_zero_code, str_or_missing};
use super::cookies::{
    build_cookie_state, build_default_headers, build_live_headers, build_mission_headers,
    generate_live_buvid, uuid4_string, DEFAULT_USER_AGENT,
};
use super::http::{
    emit_log, is_rate_limited_payload, parse_json_response, query_pairs,
    raise_for_status_sanitized, request_with_transient_retry, should_retry_with_fresh_wbi,
    to_header_map, LogLevel, LogSink,
};
use super::live::parse_live_room_info;
use super::live_trace::{
    apply_live_trace_heartbeat_payload, build_live_trace_enter_params,
    build_live_trace_heartbeat_params, build_x25kn_signature,
    live_trace_session_from_enter_payload,
};
use super::models::{LiveTraceSession, MissionRewardClaimResult, MissionRewardInfo, TaskProgress};
use super::profile::{parse_self_info, validate_nav_payload};
use super::rewards::{
    build_reward_receive_body, failed_reward_claim_result, normalize_task_id,
    parse_mission_reward_info, reward_claim_result_from_payload, skipped_reward_claim_result,
    MISSION_RETRY_DELAYS, REWARD_CLAIM_BATCH_SIZE, REWARD_CLAIM_INTERVAL_SECONDS,
};
use super::tasks::{normalize_task_ids, parse_task_progress_payload, resolve_reward_task_ids};
use super::wbi::{parse_wbi_keys_from_nav, sign_wbi_params};

fn now_seconds() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

// 接口消息缺失时按 Python 的 str(None) 输出，显式空串仍保持空串。
fn message_text(payload: &Value) -> String {
    str_or_missing(payload.get("message"), "None")
}

pub struct BilibiliClient {
    cookie_map: Vec<(String, String)>,
    cookie_header: String,
    pub bili_jct: String,
    pub user_agent: String,
    live_buvid: String,
    live_uuid: String,
    wbi_cache: Mutex<Option<(String, String)>>,
    http: Client,
    follow_client: Client,
    log: Option<LogSink>,
    offline_warned_rooms: Mutex<HashSet<i64>>,
}

impl BilibiliClient {
    pub fn new(cookie: &str, log: Option<LogSink>) -> Self {
        let (cookie_map, cookie_header, bili_jct) = build_cookie_state(cookie, None);
        let user_agent = DEFAULT_USER_AGENT.to_string();
        let live_buvid = generate_live_buvid();
        let live_uuid = uuid4_string();
        let http = Client::builder()
            .timeout(Duration::from_secs(20))
            // reqwest 只暴露每 host 空闲池上限，对齐旧版 httpx 的 max_keepalive_connections=64；
            // 旧版 max_connections=256 的总约束 reqwest 无对应旋钮，由线程数上限间接兜底。
            .pool_max_idle_per_host(64)
            .redirect(Policy::none())
            .build()
            .expect("固定请求参数构造 HTTP 客户端失败");
        // 跟随重定向的策略只能建在客户端上，少数接口需要单独一个客户端。
        let follow_client = Client::builder()
            .timeout(Duration::from_secs(20))
            .pool_max_idle_per_host(64)
            .redirect(Policy::limited(20))
            .build()
            .expect("固定请求参数构造 HTTP 客户端失败");
        Self {
            cookie_map,
            cookie_header,
            bili_jct,
            user_agent,
            live_buvid,
            live_uuid,
            wbi_cache: Mutex::new(None),
            http,
            follow_client,
            log,
            offline_warned_rooms: Mutex::new(HashSet::new()),
        }
    }

    pub async fn update_cookie(&mut self, cookie: &str) {
        let fallback = self
            .cookie_map
            .iter()
            .find(|(key, _)| key == "buvid3")
            .map(|(_, value)| value.as_str());
        let (cookie_map, cookie_header, bili_jct) = build_cookie_state(cookie, fallback);
        self.cookie_map = cookie_map;
        self.cookie_header = cookie_header;
        self.bili_jct = bili_jct;
        *self.wbi_cache.lock().await = None;
    }

    async fn retry_request<F, Fut>(
        &self,
        request: F,
        method: &str,
        url: &str,
    ) -> Result<Response, AppErr>
    where
        F: Fn() -> Fut,
        Fut: Future<Output = Result<Response, reqwest::Error>>,
    {
        request_with_transient_retry(request, method, url, self.log.as_ref()).await
    }

    pub async fn nav(&self) -> Result<Value, AppErr> {
        let url = "https://api.bilibili.com/x/web-interface/nav";
        let headers = to_header_map(&build_default_headers(
            &self.user_agent,
            &self.cookie_header,
        ))?;
        let response = self
            .retry_request(
                || self.http.get(url).headers(headers.clone()).send(),
                "GET",
                url,
            )
            .await?;
        raise_for_status_sanitized(&response, "GET")?;
        let payload = parse_json_response(response, "GET", url).await?;
        validate_nav_payload(&payload).map_err(|err| AppErr::new("ValueError", err))?;
        Ok(payload)
    }

    pub async fn get_self_info(&self) -> Result<(Option<i64>, String), AppErr> {
        let payload = self.nav().await?;
        Ok(parse_self_info(&payload))
    }

    pub async fn get_wbi_keys(&self) -> Result<(String, String), AppErr> {
        if let Some(keys) = self.wbi_cache.lock().await.as_ref() {
            return Ok(keys.clone());
        }
        // 双检锁单飞：并发 miss 时只发一次导航请求，避免多请求互相覆盖缓存。
        let mut guard = self.wbi_cache.lock().await;
        if let Some(keys) = guard.as_ref() {
            return Ok(keys.clone());
        }
        let payload = self.nav().await?;
        let keys = parse_wbi_keys_from_nav(&payload)?;
        *guard = Some(keys.clone());
        Ok(keys)
    }

    pub async fn sign_wbi(&self, params: &Value) -> Result<Value, AppErr> {
        let (img_key, sub_key) = self.get_wbi_keys().await?;
        Ok(sign_wbi_params(params, &img_key, &sub_key, now_seconds()))
    }

    pub async fn clear_wbi_cache(&self) {
        *self.wbi_cache.lock().await = None;
    }

    pub async fn signed_get_json(
        &self,
        url: &str,
        params: &Value,
        headers: Option<&[(String, String)]>,
        follow_redirects: bool,
        retry_on_wbi_miss: bool,
    ) -> Result<Value, AppErr> {
        let retries = if retry_on_wbi_miss { 2 } else { 1 };
        let default_headers = build_default_headers(&self.user_agent, &self.cookie_header);
        let header_map = to_header_map(headers.unwrap_or(&default_headers))?;
        let mut payload = json!({});
        for retry in 0..retries {
            let signed = self.sign_wbi(params).await?;
            let pairs = query_pairs(&signed);
            let headers = header_map.clone();
            let http = if follow_redirects {
                &self.follow_client
            } else {
                &self.http
            };
            let response = self
                .retry_request(
                    || http.get(url).query(&pairs).headers(headers.clone()).send(),
                    "GET",
                    url,
                )
                .await?;
            raise_for_status_sanitized(&response, "GET")?;
            payload = parse_json_response(response, "GET", url).await?;
            if is_zero_code(payload.get("code")) {
                return Ok(payload);
            }
            if should_retry_with_fresh_wbi(&payload, retry, retry_on_wbi_miss) {
                self.clear_wbi_cache().await;
                continue;
            }
            break;
        }
        Ok(payload)
    }

    pub async fn signed_post_json(
        &self,
        url: &str,
        params: &Value,
        body: &Value,
        headers: Option<&[(String, String)]>,
        retry_on_wbi_miss: bool,
    ) -> Result<Value, AppErr> {
        let retries = if retry_on_wbi_miss { 2 } else { 1 };
        let default_headers = build_default_headers(&self.user_agent, &self.cookie_header);
        let header_map = to_header_map(headers.unwrap_or(&default_headers))?;
        let mut payload = json!({});
        for retry in 0..retries {
            let signed = self.sign_wbi(params).await?;
            let pairs = query_pairs(&signed);
            let headers = header_map.clone();
            let response = self
                .retry_request(
                    || {
                        self.http
                            .post(url)
                            .query(&pairs)
                            .json(body)
                            .headers(headers.clone())
                            .send()
                    },
                    "POST",
                    url,
                )
                .await?;
            raise_for_status_sanitized(&response, "POST")?;
            payload = parse_json_response(response, "POST", url).await?;
            if is_zero_code(payload.get("code")) {
                return Ok(payload);
            }
            if should_retry_with_fresh_wbi(&payload, retry, retry_on_wbi_miss) {
                self.clear_wbi_cache().await;
                continue;
            }
            break;
        }
        Ok(payload)
    }

    pub async fn signed_post_query_json(
        &self,
        url: &str,
        params: &Value,
        headers: Option<&[(String, String)]>,
        follow_redirects: bool,
        retry_on_wbi_miss: bool,
    ) -> Result<Value, AppErr> {
        let retries = if retry_on_wbi_miss { 2 } else { 1 };
        let default_headers = build_default_headers(&self.user_agent, &self.cookie_header);
        let header_map = to_header_map(headers.unwrap_or(&default_headers))?;
        let mut payload = json!({});
        for retry in 0..retries {
            let signed = self.sign_wbi(params).await?;
            let pairs = query_pairs(&signed);
            let headers = header_map.clone();
            let http = if follow_redirects {
                &self.follow_client
            } else {
                &self.http
            };
            let response = self
                .retry_request(
                    || http.post(url).query(&pairs).headers(headers.clone()).send(),
                    "POST",
                    url,
                )
                .await?;
            raise_for_status_sanitized(&response, "POST")?;
            payload = parse_json_response(response, "POST", url).await?;
            if is_zero_code(payload.get("code")) {
                return Ok(payload);
            }
            if should_retry_with_fresh_wbi(&payload, retry, retry_on_wbi_miss) {
                self.clear_wbi_cache().await;
                continue;
            }
            break;
        }
        Ok(payload)
    }

    pub async fn signed_post_form_json(
        &self,
        url: &str,
        params: &Value,
        body: &Value,
        headers: Option<&[(String, String)]>,
        retry_on_wbi_miss: bool,
    ) -> Result<Value, AppErr> {
        let retries = if retry_on_wbi_miss { 2 } else { 1 };
        let default_headers = build_default_headers(&self.user_agent, &self.cookie_header);
        let header_map = to_header_map(headers.unwrap_or(&default_headers))?;
        let form = query_pairs(body);
        let mut payload = json!({});
        for retry in 0..retries {
            let signed = self.sign_wbi(params).await?;
            let pairs = query_pairs(&signed);
            let headers = header_map.clone();
            let response = self
                .retry_request(
                    || {
                        self.http
                            .post(url)
                            .query(&pairs)
                            .form(&form)
                            .headers(headers.clone())
                            .send()
                    },
                    "POST",
                    url,
                )
                .await?;
            raise_for_status_sanitized(&response, "POST")?;
            payload = parse_json_response(response, "POST", url).await?;
            if is_zero_code(payload.get("code")) {
                return Ok(payload);
            }
            if should_retry_with_fresh_wbi(&payload, retry, retry_on_wbi_miss) {
                self.clear_wbi_cache().await;
                continue;
            }
            break;
        }
        Ok(payload)
    }

    pub async fn get_live_room_info(
        &self,
        room_id: i64,
    ) -> Result<super::models::LiveRoomInfo, AppErr> {
        let params = json!({"room_id": room_id, "web_location": "444.8"});
        let headers = build_live_headers(room_id, &self.user_agent, &self.cookie_header, false);
        let payload = self
            .signed_get_json(
                "https://api.live.bilibili.com/xlive/web-room/v1/index/getInfoByRoom",
                &params,
                Some(&headers),
                false,
                true,
            )
            .await?;
        parse_live_room_info(&payload, room_id).map_err(|err| AppErr::new("ValueError", err))
    }

    pub async fn room_entry_action(&self, room_id: i64) -> Result<(), AppErr> {
        if self.bili_jct.is_empty() {
            return Err(AppErr::new(
                "ValueError",
                "cookie 缺少 bili_jct，无法上报 roomEntryAction",
            ));
        }
        let params = json!({"csrf": self.bili_jct});
        let body = json!({"room_id": room_id, "platform": "pc"});
        let headers = build_live_headers(room_id, &self.user_agent, &self.cookie_header, false);
        let payload = self
            .signed_post_json(
                "https://api.live.bilibili.com/xlive/web-room/v1/index/roomEntryAction",
                &params,
                &body,
                Some(&headers),
                true,
            )
            .await?;
        if !is_zero_code(payload.get("code")) {
            return Err(AppErr::new(
                "ValueError",
                format!(
                    "roomEntryAction 失败 房间号：{room_id}，{}",
                    message_text(&payload)
                ),
            ));
        }
        Ok(())
    }

    pub async fn live_trace_enter(&self, room_id: i64) -> Result<LiveTraceSession, AppErr> {
        if self.bili_jct.is_empty() {
            return Err(AppErr::new(
                "ValueError",
                "cookie 缺少 bili_jct，无法初始化 x25Kn 心跳",
            ));
        }
        let room = self.get_live_room_info(room_id).await?;
        if room.live_status != 1 {
            // 离线房间每次重连都会走到这里：按房间只告警一次，避免刷满日志。
            let mut warned = self.offline_warned_rooms.lock().await;
            if warned.insert(room.room_id) {
                emit_log(
                    self.log.as_ref(),
                    LogLevel::Warning,
                    &format!(
                        "房间号：{} 当前状态非开播 直播状态：{}，计时可能不会增长",
                        room.room_id, room.live_status
                    ),
                );
            }
        }
        let params = build_live_trace_enter_params(
            &room,
            &self.live_buvid,
            &self.live_uuid,
            &self.user_agent,
            &self.bili_jct,
            now_millis(),
        );
        let headers = build_live_headers(room.room_id, &self.user_agent, &self.cookie_header, true);
        let payload = self
            .signed_post_query_json(
                "https://live-trace.bilibili.com/xlive/data-interface/v1/x25Kn/E",
                &params,
                Some(&headers),
                false,
                true,
            )
            .await?;
        if !is_zero_code(payload.get("code")) {
            return Err(AppErr::new(
                "ValueError",
                format!(
                    "x25Kn/E 失败 房间号：{}，{}",
                    room.room_id,
                    message_text(&payload)
                ),
            ));
        }
        live_trace_session_from_enter_payload(&payload, &room)
    }

    pub async fn live_trace_heartbeat(
        &self,
        mut session: LiveTraceSession,
    ) -> Result<LiveTraceSession, AppErr> {
        if self.bili_jct.is_empty() {
            return Err(AppErr::new(
                "ValueError",
                "cookie 缺少 bili_jct，无法发送 x25Kn/X",
            ));
        }
        if session.secret_key.is_empty() || session.secret_rule.is_empty() {
            return Err(AppErr::new(
                "ValueError",
                "x25Kn 会话缺少 secret_key/secret_rule",
            ));
        }

        let next_seq = session.seq_id + 1;
        let expected_interval = session.heartbeat_interval.max(1);
        // 固定间隔上报，避免双路径重试放大抖动；实际间隔只用于失败定位。
        let duration_used = expected_interval;
        let ts_ms = now_millis();
        let actual_elapsed = (ts_ms / 1000 - session.ets).max(1);

        let signature = build_x25kn_signature(
            &self.live_buvid,
            &self.live_uuid,
            session.parent_area_id,
            session.area_id,
            next_seq,
            session.room_id,
            session.ets,
            duration_used,
            ts_ms,
            &session.secret_key,
            &session.secret_rule,
        )?;
        let params = build_live_trace_heartbeat_params(
            &session,
            &self.live_buvid,
            &self.live_uuid,
            &self.user_agent,
            &self.bili_jct,
            &signature,
            next_seq,
            duration_used,
            ts_ms,
        );
        let headers =
            build_live_headers(session.room_id, &self.user_agent, &self.cookie_header, true);
        let payload = self
            .signed_post_query_json(
                "https://live-trace.bilibili.com/xlive/data-interface/v1/x25Kn/X",
                &params,
                Some(&headers),
                true,
                true,
            )
            .await?;
        if !is_zero_code(payload.get("code")) {
            return Err(AppErr::new(
                "ValueError",
                format!(
                    "x25Kn/X 失败 房间号：{}，{} (已用时长：{}, 期望间隔：{}, 实际间隔：{})",
                    session.room_id,
                    message_text(&payload),
                    duration_used,
                    expected_interval,
                    actual_elapsed
                ),
            ));
        }
        apply_live_trace_heartbeat_payload(&mut session, &payload, next_seq)?;
        Ok(session)
    }

    pub async fn get_task_progress(
        &self,
        task_ids: &[String],
    ) -> Result<Vec<TaskProgress>, AppErr> {
        let normalized_ids = normalize_task_ids(task_ids);
        if normalized_ids.is_empty() {
            return Ok(Vec::new());
        }
        if self.bili_jct.is_empty() {
            return Err(AppErr::new(
                "ValueError",
                "cookie 缺少 bili_jct，无法查询任务进度",
            ));
        }
        let params = json!({
            "csrf": self.bili_jct,
            "task_ids": normalized_ids.join(","),
            "web_location": "0.0",
        });
        let headers = vec![
            (
                "Referer".to_string(),
                "https://www.bilibili.com/".to_string(),
            ),
            ("Origin".to_string(), "https://www.bilibili.com".to_string()),
            ("User-Agent".to_string(), self.user_agent.clone()),
            ("Cookie".to_string(), self.cookie_header.clone()),
        ];
        let payload = self
            .signed_get_json(
                "https://api.bilibili.com/x/task/totalv2",
                &params,
                Some(&headers),
                false,
                true,
            )
            .await?;
        parse_task_progress_payload(&payload).map_err(|err| AppErr::new("ValueError", err))
    }

    pub async fn get_mission_reward_info(
        &self,
        task_id: &str,
    ) -> Result<MissionRewardInfo, AppErr> {
        let normalized_id = normalize_task_id(task_id)?;
        let mut payload = json!({});
        for (attempt, delay) in MISSION_RETRY_DELAYS.iter().enumerate() {
            if *delay > 0.0 {
                sleep(Duration::from_secs_f64(*delay)).await;
            }
            let params = json!({"task_id": normalized_id});
            let headers =
                build_mission_headers(&normalized_id, &self.user_agent, &self.cookie_header);
            payload = self
                .signed_get_json(
                    "https://api.bilibili.com/x/activity_components/mission/info",
                    &params,
                    Some(&headers),
                    false,
                    true,
                )
                .await?;
            if is_zero_code(payload.get("code")) || !is_rate_limited_payload(&payload) {
                break;
            }
            let attempt_no = attempt + 1;
            if attempt_no < MISSION_RETRY_DELAYS.len() {
                emit_log(
                    self.log.as_ref(),
                    LogLevel::Warning,
                    &format!(
                        "查询领奖信息触发限频 任务ID：{} 第 {}/{} 次，稍后重试",
                        normalized_id,
                        attempt_no,
                        MISSION_RETRY_DELAYS.len()
                    ),
                );
            } else {
                emit_log(
                    self.log.as_ref(),
                    LogLevel::Warning,
                    &format!(
                        "查询领奖信息持续限频 任务ID：{} 第 {}/{} 次，停止重试",
                        normalized_id,
                        attempt_no,
                        MISSION_RETRY_DELAYS.len()
                    ),
                );
            }
        }
        parse_mission_reward_info(&payload, &normalized_id)
    }

    pub async fn receive_mission_reward(
        &self,
        info: &MissionRewardInfo,
    ) -> Result<MissionRewardClaimResult, AppErr> {
        if let Some(skipped) = skipped_reward_claim_result(info) {
            return Ok(skipped);
        }
        if self.bili_jct.is_empty() {
            return Err(AppErr::new(
                "ValueError",
                "cookie 缺少 bili_jct，无法领取奖励",
            ));
        }
        let body = build_reward_receive_body(info, &self.bili_jct);
        let mut payload = json!({});
        for (attempt, delay) in MISSION_RETRY_DELAYS.iter().enumerate() {
            if *delay > 0.0 {
                sleep(Duration::from_secs_f64(*delay)).await;
            }
            let mut headers =
                build_mission_headers(&info.task_id, &self.user_agent, &self.cookie_header);
            headers.push((
                "Content-Type".to_string(),
                "application/x-www-form-urlencoded".to_string(),
            ));
            payload = self
                .signed_post_form_json(
                    "https://api.bilibili.com/x/activity_components/mission/receive",
                    &json!({}),
                    &body,
                    Some(&headers),
                    true,
                )
                .await?;
            if is_zero_code(payload.get("code")) || !is_rate_limited_payload(&payload) {
                break;
            }
            let attempt_no = attempt + 1;
            if attempt_no < MISSION_RETRY_DELAYS.len() {
                emit_log(
                    self.log.as_ref(),
                    LogLevel::Warning,
                    &format!(
                        "领取奖励触发限频 任务ID：{} 第 {}/{} 次，稍后重试",
                        info.task_id,
                        attempt_no,
                        MISSION_RETRY_DELAYS.len()
                    ),
                );
            } else {
                emit_log(
                    self.log.as_ref(),
                    LogLevel::Warning,
                    &format!(
                        "领取奖励持续限频 任务ID：{} 第 {}/{} 次，停止重试",
                        info.task_id,
                        attempt_no,
                        MISSION_RETRY_DELAYS.len()
                    ),
                );
            }
        }
        Ok(reward_claim_result_from_payload(info, &payload))
    }

    async fn claim_one(&self, task_id: &str) -> MissionRewardClaimResult {
        match self.get_mission_reward_info(task_id).await {
            Ok(info) => match self.receive_mission_reward(&info).await {
                Ok(result) => result,
                Err(err) => failed_reward_claim_result(task_id, sanitize_exception_text(&err)),
            },
            Err(err) => failed_reward_claim_result(task_id, sanitize_exception_text(&err)),
        }
    }

    pub async fn receive_all_mission_rewards(
        &self,
        task_ids: &[String],
    ) -> Result<Vec<MissionRewardClaimResult>, AppErr> {
        let normalized_ids = normalize_task_ids(task_ids);
        if normalized_ids.is_empty() {
            return Ok(Vec::new());
        }

        let reward_task_ids = match self.get_task_progress(&normalized_ids).await {
            Ok(progresses) => {
                let resolved = resolve_reward_task_ids(&normalized_ids, &progresses);
                if resolved != normalized_ids {
                    emit_log(
                        self.log.as_ref(),
                        LogLevel::Info,
                        &format!(
                            "领奖任务已展开 任务组数：{} 领奖任务数：{}",
                            normalized_ids.len(),
                            resolved.len()
                        ),
                    );
                }
                resolved
            }
            Err(err) => {
                emit_log(
                    self.log.as_ref(),
                    LogLevel::Warning,
                    &format!(
                        "领取前查询子任务失败，将使用原任务 ID {}",
                        sanitize_exception_text(&err)
                    ),
                );
                resolve_reward_task_ids(&normalized_ids, &[])
            }
        };

        // 限频只作用在发起领取的那一刻：批内并发，只保证相邻批次起点间隔。
        let mut results = Vec::new();
        let total = reward_task_ids.len();
        for start in (0..total).step_by(REWARD_CLAIM_BATCH_SIZE) {
            let end = (start + REWARD_CLAIM_BATCH_SIZE).min(total);
            let claims: Vec<_> = reward_task_ids[start..end]
                .iter()
                .map(|task_id| self.claim_one(task_id))
                .collect();
            results.extend(join_all(claims).await);
            if start + REWARD_CLAIM_BATCH_SIZE < total {
                sleep(Duration::from_secs_f64(REWARD_CLAIM_INTERVAL_SECONDS)).await;
            }
        }
        Ok(results)
    }
}
