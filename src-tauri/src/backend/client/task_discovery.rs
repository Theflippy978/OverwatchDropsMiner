//! 房间任务 ID 的自动发现。

use std::time::Duration;

use reqwest::{redirect::Policy, Client};
use serde_json::Value;

use super::super::error::AppErr;
use super::super::sanitize::sanitize_exception_text;
use super::super::utils::extract_bili_live_task_groups;
use super::cookies::DEFAULT_USER_AGENT;
use super::http::{raise_for_status_sanitized, reqwest_error_class, to_header_map};

pub const LIVE_ROOM_URL: &str = "https://live.bilibili.com/{room_id}";

/// 从直播间静态页面提取任务组；请求超时 15s、连接 5s，跟随重定向。
pub async fn fetch_live_task_groups(room_id: i64) -> Result<Vec<Value>, AppErr> {
    if room_id <= 0 {
        return Err(AppErr::new(
            "ValueError",
            "room_id must be greater than zero",
        ));
    }
    let url = LIVE_ROOM_URL.replace("{room_id}", &room_id.to_string());
    let headers = vec![
        ("User-Agent".to_string(), DEFAULT_USER_AGENT.to_string()),
        (
            "Referer".to_string(),
            "https://live.bilibili.com/".to_string(),
        ),
    ];
    let client = Client::builder()
        .timeout(Duration::from_secs(15))
        .connect_timeout(Duration::from_secs(5))
        .redirect(Policy::limited(20))
        .build()
        .map_err(|err| {
            AppErr::new(
                reqwest_error_class(&err),
                sanitize_exception_text(err.to_string()),
            )
        })?;
    let response = client
        .get(&url)
        .headers(to_header_map(&headers)?)
        .send()
        .await
        .map_err(|err| {
            AppErr::new(
                reqwest_error_class(&err),
                sanitize_exception_text(err.to_string()),
            )
        })?;
    raise_for_status_sanitized(&response, "GET")?;
    let html = response.text().await.map_err(|err| {
        AppErr::new(
            reqwest_error_class(&err),
            sanitize_exception_text(err.to_string()),
        )
    })?;
    Ok(extract_bili_live_task_groups(&html))
}
