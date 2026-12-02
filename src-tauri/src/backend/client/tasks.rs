//! 任务列表与检查点展开。

use std::collections::{HashMap, HashSet};

use serde_json::{json, Value};

use super::super::utils::{is_zero_code, py_str, py_truthy, str_or};
use super::models::{TaskCheckpointProgress, TaskProgress};
use super::task_parsing::{
    coerce_task_int, coerce_task_number, extract_checkpoint_progress_values,
    extract_task_indicator_values, first_present_value, normalize_checkpoint_candidates,
    number_to_f64,
};

fn message_text(payload: &Value) -> String {
    payload
        .get("message")
        .map(py_str)
        .unwrap_or_else(|| "None".to_string())
}

pub fn normalize_task_ids(task_ids: &[String]) -> Vec<String> {
    task_ids
        .iter()
        .map(|task_id| task_id.trim().to_string())
        .filter(|task_id| !task_id.is_empty())
        .collect()
}

pub fn resolve_reward_task_ids(task_ids: &[String], progresses: &[TaskProgress]) -> Vec<String> {
    let mut progress_by_id = HashMap::new();
    for progress in progresses {
        let key = progress.task_id.trim();
        if !key.is_empty() {
            progress_by_id.insert(key.to_string(), progress);
        }
    }

    let mut resolved_ids = Vec::new();
    let mut seen = HashSet::new();
    for task_id in normalize_task_ids(task_ids) {
        let checkpoint_ids: Vec<String> = progress_by_id
            .get(&task_id)
            .map(|progress| {
                progress
                    .check_points
                    .iter()
                    .map(|point| point.sid.trim().to_string())
                    .filter(|sid| !sid.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        // 聚合任务没有检查点时才回退到任务自身 ID，领奖粒度始终是检查点。
        let candidates = if checkpoint_ids.is_empty() {
            vec![task_id]
        } else {
            checkpoint_ids
        };
        for candidate in candidates {
            if seen.insert(candidate.clone()) {
                resolved_ids.push(candidate);
            }
        }
    }
    resolved_ids
}

pub fn parse_task_checkpoints(check_points: &Value) -> Vec<TaskCheckpointProgress> {
    let mut checkpoints = Vec::new();
    for item in normalize_checkpoint_candidates(check_points) {
        let sid = str_or(
            first_present_value(&item, &["sid", "task_id", "id", "checkpoint_id"]).as_ref(),
            "",
        )
        .to_string();
        let alias = str_or(
            first_present_value(&item, &["alias", "task_name", "name", "title"]).as_ref(),
            &sid,
        )
        .to_string();
        let status = coerce_task_int(
            &first_present_value(&item, &["status", "task_status"]).unwrap_or(Value::Null),
        );
        let (cur_value, limit_value) = extract_checkpoint_progress_values(&item);
        let award_name = str_or(
            first_present_value(&item, &["award_name", "reward_name"]).as_ref(),
            "",
        );
        let award_count = coerce_task_number(
            &first_present_value(&item, &["count", "award_count", "num"]).unwrap_or(Value::Null),
        );
        checkpoints.push(TaskCheckpointProgress {
            sid,
            alias,
            status,
            cur_value,
            limit_value,
            award_name,
            award_count,
        });
    }
    checkpoints
}

pub fn parse_task_progress_payload(payload: &Value) -> Result<Vec<TaskProgress>, String> {
    if !is_zero_code(payload.get("code")) {
        return Err(format!("查询任务进度失败: {}", message_text(payload)));
    }

    let data = payload
        .get("data")
        .filter(|v| py_truthy(v))
        .cloned()
        .unwrap_or_else(|| json!({}));
    let task_list: Vec<Value> = match &data {
        Value::Array(items) => items.clone(),
        Value::Object(obj) => ["list", "tasks"]
            .into_iter()
            .find_map(|key| obj.get(key).filter(|v| py_truthy(v)))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default(),
        _ => Vec::new(),
    };

    let mut progresses = Vec::new();
    for item in &task_list {
        if !item.is_object() {
            continue;
        }
        let task_id = str_or(
            first_present_value(item, &["task_id", "sid", "id"]).as_ref(),
            "",
        )
        .to_string();
        let task_name = str_or(
            first_present_value(item, &["task_name", "name", "title", "alias"]).as_ref(),
            &task_id,
        )
        .to_string();
        let status = coerce_task_int(
            &first_present_value(item, &["task_status", "status"]).unwrap_or(Value::Null),
        );
        let (mut cur_value, mut limit_value) =
            extract_task_indicator_values(&item.get("indicators").cloned().unwrap_or(Value::Null));
        let mut check_points =
            parse_task_checkpoints(&item.get("check_points").cloned().unwrap_or(Value::Null));
        if check_points.is_empty() {
            check_points = parse_task_checkpoints(
                &item
                    .get("accumulative_check_points")
                    .cloned()
                    .unwrap_or(Value::Null),
            );
        }
        if number_to_f64(&limit_value) <= 0.0 {
            limit_value = coerce_task_number(
                &first_present_value(item, &["limit", "target", "total"]).unwrap_or(Value::Null),
            );
        }
        if number_to_f64(&cur_value) <= 0.0 {
            cur_value = coerce_task_number(
                &first_present_value(item, &["cur_value", "cur", "progress"])
                    .unwrap_or(Value::Null),
            );
        }
        if number_to_f64(&limit_value) <= 0.0 && !check_points.is_empty() {
            // 只在严格更大时替换：并列（含 NaN 参与比较）保留首个，Python 的 max 并列取首个。
            let best =
                check_points
                    .iter()
                    .fold(None, |best: Option<&TaskCheckpointProgress>, point| {
                        let greater = best.is_none_or(|current| {
                            number_to_f64(&point.limit_value) > number_to_f64(&current.limit_value)
                        });
                        if greater {
                            Some(point)
                        } else {
                            best
                        }
                    });
            if let Some(best) = best {
                cur_value = best.cur_value.clone();
                limit_value = best.limit_value.clone();
            }
        }

        progresses.push(TaskProgress {
            task_id,
            task_name,
            status,
            cur_value,
            limit_value,
            check_points,
            task_type: coerce_task_int(item.get("task_type").unwrap_or(&Value::Null)),
            statistic_type: coerce_task_int(item.get("statistic_type").unwrap_or(&Value::Null)),
            period_type: coerce_task_int(item.get("period_type").unwrap_or(&Value::Null)),
            award_type: coerce_task_int(item.get("award_type").unwrap_or(&Value::Null)),
            can_edit: coerce_task_int(item.get("can_edit").unwrap_or(&Value::Null)),
            is_need_polling: coerce_task_int(item.get("is_need_polling").unwrap_or(&Value::Null)),
        });
    }
    Ok(progresses)
}
