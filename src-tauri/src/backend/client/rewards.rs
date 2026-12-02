//! 领奖请求与结果判定。

use serde_json::{json, Value};

use super::super::constants::TASK_STATUS_CLAIMED;
use super::super::error::AppErr;
use super::super::utils::{is_zero_code, py_str, py_truthy, str_or};
use super::models::{MissionRewardClaimResult, MissionRewardInfo};

// 批内并发、批间按固定间隔节流；相邻两批的起点间隔不小于该值，否则服务端会限频。
pub const MISSION_RETRY_DELAYS: [f64; 3] = [0.0, 1.5, 3.0];
pub const REWARD_CLAIM_INTERVAL_SECONDS: f64 = 1.2;
pub const REWARD_CLAIM_BATCH_SIZE: usize = 4;

pub fn normalize_task_id(task_id: &str) -> Result<String, AppErr> {
    let normalized = task_id.trim();
    if normalized.is_empty() {
        return Err(AppErr::new("ValueError", "task_id 不能为空"));
    }
    Ok(normalized.to_string())
}

// 错误文案直接嵌接口消息，键缺失时按 Python 的 None 字符串化输出。
fn message_text(payload: &Value) -> String {
    payload
        .get("message")
        .map(py_str)
        .unwrap_or_else(|| "None".to_string())
}

fn parse_reward_status(raw: &Value) -> i64 {
    match raw {
        // 布尔是整数的子类，直接转换会让 False 落成 0（可领取），必须单独挡掉。
        Value::Bool(_) => -1,
        Value::Number(n) => n.as_i64().unwrap_or_else(|| {
            n.as_f64()
                .filter(|f| f.is_finite())
                .map(|f| f as i64)
                .unwrap_or(-1)
        }),
        // 带小数点的串无法解析成整数；不能回退到 0，否则会带空 act_id 发无效领取。
        Value::String(s) => s.trim().parse::<i64>().unwrap_or(-1),
        _ => -1,
    }
}

pub fn parse_mission_reward_info(
    payload: &Value,
    normalized_id: &str,
) -> Result<MissionRewardInfo, AppErr> {
    if !is_zero_code(payload.get("code")) {
        return Err(AppErr::new(
            "ValueError",
            format!("查询领奖信息失败: {}", message_text(payload)),
        ));
    }

    let data = payload
        .get("data")
        .filter(|v| py_truthy(v))
        .cloned()
        .unwrap_or_else(|| json!({}));
    let reward_info = data
        .get("reward_info")
        .filter(|v| py_truthy(v))
        .cloned()
        .unwrap_or_else(|| json!({}));
    let Some(raw_status) = data.get("status") else {
        // status 缺失时不能默认按 0 处理，那会被判成可领取并触发无效领取。
        return Err(AppErr::new(
            "ValueError",
            format!(
                "领奖信息缺少 status 字段，任务ID：{normalized_id}，返回消息：{}",
                message_text(payload)
            ),
        ));
    };

    Ok(MissionRewardInfo {
        task_id: str_or(data.get("task_id"), normalized_id),
        task_name: str_or(data.get("task_name"), normalized_id),
        status: parse_reward_status(raw_status),
        message: str_or(data.get("message"), ""),
        act_id: str_or(data.get("act_id"), ""),
        act_name: str_or(data.get("act_name"), ""),
        reward_name: str_or(reward_info.get("award_name"), ""),
    })
}

pub fn build_reward_receive_body(info: &MissionRewardInfo, csrf: &str) -> Value {
    json!({
        "task_id": info.task_id,
        "activity_id": info.act_id,
        "activity_name": info.act_name,
        "task_name": info.task_name,
        "reward_name": info.reward_name,
        "gaia_vtoken": "",
        "receive_from": "missionPage",
        "csrf": csrf,
        "csrf_token": csrf,
    })
}

pub fn skipped_reward_claim_result(info: &MissionRewardInfo) -> Option<MissionRewardClaimResult> {
    if info.is_claimed() {
        return Some(MissionRewardClaimResult {
            task_id: info.task_id.clone(),
            task_name: info.task_name.clone(),
            reward_name: info.reward_name.clone(),
            status: info.status,
            message: if info.message.is_empty() {
                "已领取".to_string()
            } else {
                info.message.clone()
            },
            success: true,
            skipped: true,
            code: None,
        });
    }
    if !info.is_claimable() {
        return Some(MissionRewardClaimResult {
            task_id: info.task_id.clone(),
            task_name: info.task_name.clone(),
            reward_name: info.reward_name.clone(),
            status: info.status,
            message: if info.message.is_empty() {
                "当前状态不可领取".to_string()
            } else {
                info.message.clone()
            },
            success: false,
            skipped: true,
            code: None,
        });
    }
    None
}

pub fn reward_claim_result_from_payload(
    info: &MissionRewardInfo,
    payload: &Value,
) -> MissionRewardClaimResult {
    let code = payload.get("code").cloned();
    let raw_message = str_or(payload.get("message"), "");
    let (status, message, success) = if is_zero_code(payload.get("code")) {
        let message = if raw_message.is_empty() || raw_message == "0" {
            "领取成功".to_string()
        } else {
            raw_message
        };
        (TASK_STATUS_CLAIMED as i64, message, true)
    } else {
        let message = if raw_message.is_empty() {
            "领取失败".to_string()
        } else {
            raw_message
        };
        (info.status, message, false)
    };
    MissionRewardClaimResult {
        task_id: info.task_id.clone(),
        task_name: info.task_name.clone(),
        reward_name: info.reward_name.clone(),
        status,
        message,
        success,
        skipped: false,
        code,
    }
}

pub fn failed_reward_claim_result(
    task_id: &str,
    message: impl Into<String>,
) -> MissionRewardClaimResult {
    MissionRewardClaimResult {
        task_id: task_id.to_string(),
        task_name: task_id.to_string(),
        reward_name: String::new(),
        status: -1,
        message: message.into(),
        success: false,
        skipped: false,
        code: None,
    }
}
