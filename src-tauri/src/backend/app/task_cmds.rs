//! 任务与领奖命令：进度查询、任务文本化、奖励领取。

use serde_json::{json, Value};
use tokio::time::{timeout, Duration};

use super::AppService;
use crate::backend::client::core::BilibiliClient;
use crate::backend::client::models::{MissionRewardClaimResult, TaskProgress};
use crate::backend::client::task_parsing::number_to_f64;
use crate::backend::constants::TASK_STATUS_CLAIMED;
use crate::backend::tasks_view::{
    format_reward_claim_results, format_task_progress, CheckPointView, ClaimCode,
    RewardClaimResultView, TaskProgressView,
};

fn task_view(task: &TaskProgress) -> (Value, TaskProgressView) {
    let mut rewards = Vec::new();
    let mut check_points = Vec::new();
    let mut point_views = Vec::new();
    for point in &task.check_points {
        let name = point.award_name.trim();
        if name.is_empty() {
            continue;
        }
        let count = (number_to_f64(&point.award_count) as i64).max(1);
        rewards.push(json!({ "name": name, "icon": "", "count": count }));

        let sid = point.sid.trim();
        if sid.is_empty() {
            continue;
        }
        let cur = number_to_f64(&point.cur_value);
        let limit = number_to_f64(&point.limit_value);
        check_points.push(json!({
            "sid": sid,
            "alias": point.alias.trim(),
            "status": point.status as i32,
            "is_completed": point.is_completed(),
            "cur_value": cur,
            "limit_value": limit,
            "award_name": name,
            "award_count": count,
        }));
        point_views.push(CheckPointView {
            sid: sid.to_string(),
            alias: point.alias.trim().to_string(),
            status: point.status as i32,
            cur_value: cur,
            limit_value: limit,
            award_name: name.to_string(),
            award_count: count as f64,
        });
    }

    let status_code = task.status as i32;
    let completed = task.is_completed();
    let status_text = if status_code == TASK_STATUS_CLAIMED {
        "已领取"
    } else if completed {
        "已完成"
    } else {
        "进行中"
    };
    let progress = number_to_f64(&task.cur_value);
    let target = number_to_f64(&task.limit_value);
    let title = if task.task_name.is_empty() {
        "未知任务"
    } else {
        task.task_name.as_str()
    };
    let serialized = json!({
        "task_id": task.task_id,
        "title": title,
        "progress": progress,
        "target": target,
        "status": status_text,
        "rewards": rewards,
        "check_points": check_points,
    });
    let view = TaskProgressView {
        task_id: task.task_id.clone(),
        task_name: task.task_name.clone(),
        status: status_code,
        cur_value: progress,
        limit_value: target,
        check_points: point_views,
    };
    (serialized, view)
}

fn claim_code(code: Option<&Value>) -> Option<ClaimCode> {
    match code {
        Some(Value::Number(number)) if number.is_i64() => {
            Some(ClaimCode::Int(number.as_i64().unwrap_or_default()))
        }
        Some(Value::String(text)) => Some(ClaimCode::Text(text.clone())),
        _ => None,
    }
}

fn claim_view(item: &MissionRewardClaimResult) -> (Value, RewardClaimResultView) {
    let reward_name = if !item.reward_name.is_empty() {
        item.reward_name.clone()
    } else {
        item.task_name.clone()
    };
    let serialized = json!({
        "task_id": item.task_id,
        "reward_name": reward_name,
        "success": item.success,
        "skipped": item.skipped,
        "status": item.status,
        "message": item.message,
    });
    let view = RewardClaimResultView {
        task_id: item.task_id.clone(),
        task_name: item.task_name.clone(),
        reward_name: item.reward_name.clone(),
        success: item.success,
        skipped: item.skipped,
        code: claim_code(item.code.as_ref()),
        message: item.message.clone(),
    };
    (serialized, view)
}

impl AppService {
    pub async fn refresh_tasks(&self, params: &Value) -> Value {
        let account_id = super::param_str(params, "account_id");
        let (cookie, task_ids) = match self.resolve_task_context(&account_id) {
            Ok(context) => context,
            Err(error) => return error,
        };
        let client = BilibiliClient::new(&cookie, crate::backend::logging::client_log_sink());
        let progresses =
            match timeout(Duration::from_secs(60), client.get_task_progress(&task_ids)).await {
                Ok(Ok(progresses)) => progresses,
                Ok(Err(error)) => return json!({ "error": super::safe_error(&error) }),
                Err(_) => {
                    return json!({ "error": "查询任务进度超时（60 秒），请检查网络后重试" });
                }
            };
        if let Some(best) = progresses.iter().max_by(|left, right| {
            number_to_f64(&left.limit_value).total_cmp(&number_to_f64(&right.limit_value))
        }) {
            let cur = number_to_f64(&best.cur_value);
            let limit = number_to_f64(&best.limit_value);
            if cur.is_finite() && limit.is_finite() {
                if let Ok(mut values) = self.progress.lock() {
                    values.insert(account_id, (cur, limit));
                }
            }
        }
        let mut tasks = Vec::new();
        let mut views = Vec::new();
        for task in &progresses {
            let (serialized, view) = task_view(task);
            tasks.push(serialized);
            views.push(view);
        }
        json!({ "tasks": tasks, "text": format_task_progress(&views) })
    }

    pub async fn claim_rewards(&self, params: &Value) -> Value {
        let account_id = super::param_str(params, "account_id");
        let (cookie, task_ids) = match self.resolve_task_context(&account_id) {
            Ok(context) => context,
            Err(error) => return error,
        };
        let client = BilibiliClient::new(&cookie, crate::backend::logging::client_log_sink());
        let results = match timeout(
            Duration::from_secs(180),
            client.receive_all_mission_rewards(&task_ids),
        )
        .await
        {
            Ok(Ok(results)) => results,
            Ok(Err(error)) => return json!({ "error": super::safe_error(&error) }),
            Err(_) => {
                let text = "领取奖励超时（180 秒），可能已部分领取，请先手动刷新确认";
                return json!({
                    "error": text,
                    "success": false,
                    "results": [],
                    "text": text,
                });
            }
        };
        let mut items = Vec::new();
        let mut views = Vec::new();
        for item in &results {
            let (serialized, view) = claim_view(item);
            items.push(serialized);
            views.push(view);
        }
        let success = !items.is_empty()
            && items.iter().all(|item| {
                item.get("success")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
            });
        json!({
            "success": success,
            "results": items,
            "text": format_reward_claim_results(&views),
        })
    }
}
