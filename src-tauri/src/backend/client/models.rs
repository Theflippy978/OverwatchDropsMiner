//! B 站接口响应数据结构。

use serde::Serialize;
use serde_json::Value;

use super::super::constants::{is_task_status_done, TASK_STATUS_CLAIMED, TASK_STATUS_PENDING};
use super::task_parsing::number_to_f64;

#[derive(Debug, Clone, Serialize)]
pub struct LiveRoomInfo {
    pub room_id: i64,
    pub ruid: i64,
    pub parent_area_id: i64,
    pub area_id: i64,
    pub live_status: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct LiveTraceSession {
    pub room_id: i64,
    pub ruid: i64,
    pub parent_area_id: i64,
    pub area_id: i64,
    pub seq_id: i64,
    pub ets: i64,
    pub heartbeat_interval: i64,
    pub secret_key: String,
    pub secret_rule: Vec<i64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TaskCheckpointProgress {
    pub sid: String,
    pub alias: String,
    pub status: i64,
    pub cur_value: Value,
    pub limit_value: Value,
    pub award_name: String,
    pub award_count: Value,
}

impl TaskCheckpointProgress {
    pub fn is_completed(&self) -> bool {
        let limit = number_to_f64(&self.limit_value);
        let cur = number_to_f64(&self.cur_value);
        if limit > 0.0 {
            // 服务端终态优先于本地计数，cur 滞后时不能漏判已完成。
            return is_task_status_done(self.status as i32) || cur >= limit;
        }
        is_task_status_done(self.status as i32)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct TaskProgress {
    pub task_id: String,
    pub task_name: String,
    pub status: i64,
    pub cur_value: Value,
    pub limit_value: Value,
    pub check_points: Vec<TaskCheckpointProgress>,
    pub task_type: i64,
    pub statistic_type: i64,
    pub period_type: i64,
    pub award_type: i64,
    pub can_edit: i64,
    pub is_need_polling: i64,
}

impl TaskProgress {
    pub fn is_completed(&self) -> bool {
        let limit = number_to_f64(&self.limit_value);
        let cur = number_to_f64(&self.cur_value);
        if limit > 0.0 {
            return is_task_status_done(self.status as i32) || cur >= limit;
        }
        // 没有可用进度指标时只信任明确的终态。
        is_task_status_done(self.status as i32)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct MissionRewardInfo {
    pub task_id: String,
    pub task_name: String,
    pub status: i64,
    pub message: String,
    pub act_id: String,
    pub act_name: String,
    pub reward_name: String,
}

impl MissionRewardInfo {
    pub fn is_claimable(&self) -> bool {
        self.status == TASK_STATUS_PENDING as i64
    }

    pub fn is_claimed(&self) -> bool {
        self.status == TASK_STATUS_CLAIMED as i64
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct MissionRewardClaimResult {
    pub task_id: String,
    pub task_name: String,
    pub reward_name: String,
    pub status: i64,
    pub message: String,
    pub success: bool,
    pub skipped: bool,
    pub code: Option<Value>,
}
