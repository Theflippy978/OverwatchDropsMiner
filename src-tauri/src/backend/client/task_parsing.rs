//! 任务字段的候选键归一。

use serde_json::{Number, Value};

use super::super::utils::{py_str, str_or};

pub fn number_to_f64(value: &Value) -> f64 {
    match value {
        Value::Number(n) => n.as_f64().unwrap_or(0.0),
        Value::Bool(b) if *b => 1.0,
        _ => 0.0,
    }
}

pub fn first_present_value(mapping: &Value, keys: &[&str]) -> Option<Value> {
    let obj = mapping.as_object()?;
    for &key in keys {
        if let Some(value) = obj.get(key) {
            if !value.is_null() && value.as_str() != Some("") {
                return Some(value.clone());
            }
        }
    }
    None
}

pub fn coerce_task_number(value: &Value) -> Value {
    match value {
        Value::Null => Value::Number(Number::from(0)),
        Value::Bool(_) | Value::Number(_) => value.clone(),
        _ => {
            let text = py_str(value);
            let text = text.trim();
            if text.is_empty() {
                return Value::Number(Number::from(0));
            }
            match text.parse::<f64>() {
                Ok(number) if number.is_finite() => {
                    if number.fract() == 0.0 {
                        Value::Number(Number::from(number as i64))
                    } else {
                        Value::Number(Number::from_f64(number).unwrap_or_else(|| Number::from(0)))
                    }
                }
                _ => Value::Number(Number::from(0)),
            }
        }
    }
}

pub fn coerce_task_int(value: &Value) -> i64 {
    let number = number_to_f64(&coerce_task_number(value));
    if number.is_finite() {
        number as i64
    } else {
        0
    }
}

pub fn normalize_progress_candidates(values: &Value) -> Vec<Value> {
    match values {
        Value::Object(_) => vec![values.clone()],
        Value::Array(items) => items.iter().filter(|v| v.is_object()).cloned().collect(),
        _ => Vec::new(),
    }
}

pub fn normalize_checkpoint_candidates(values: &Value) -> Vec<Value> {
    if let Value::Array(items) = values {
        return items.iter().filter(|v| v.is_object()).cloned().collect();
    }
    let Value::Object(obj) = values else {
        return Vec::new();
    };
    for key in ["check_points", "checkpoints", "items", "nodes"] {
        if let Some(Value::Array(nested)) = obj.get(key) {
            return nested.iter().filter(|v| v.is_object()).cloned().collect();
        }
    }
    vec![values.clone()]
}

const WATCH_TYPES: &[&str] = &["watch_time", "watch", "live_watch", "duration", "live_time"];

pub fn extract_task_indicator_values(indicators: &Value) -> (Value, Value) {
    let candidates = normalize_progress_candidates(indicators);
    if candidates.is_empty() {
        return (
            Value::Number(Number::from(0)),
            Value::Number(Number::from(0)),
        );
    }

    let mut best_cur = Value::Number(Number::from(0));
    let mut best_limit = Value::Number(Number::from(0));
    let mut watch_cur = Value::Number(Number::from(0));
    let mut watch_limit = Value::Number(Number::from(0));

    for indicator in &candidates {
        let indicator_type = str_or(
            first_present_value(indicator, &["type", "indicator_type", "indicator_id"]).as_ref(),
            "",
        )
        .to_lowercase();
        let cur_value = coerce_task_number(
            &first_present_value(indicator, &["cur_value", "cur", "current", "progress"])
                .unwrap_or(Value::Null),
        );
        let limit_value = coerce_task_number(
            &first_present_value(indicator, &["limit", "target", "total", "max", "max_value"])
                .unwrap_or(Value::Null),
        );
        if WATCH_TYPES.contains(&indicator_type.as_str()) {
            if number_to_f64(&limit_value) >= number_to_f64(&watch_limit) {
                watch_cur = cur_value;
                watch_limit = limit_value;
            }
        } else if number_to_f64(&limit_value) >= number_to_f64(&best_limit) {
            best_cur = cur_value;
            best_limit = limit_value;
        }
    }

    if number_to_f64(&watch_limit) > 0.0 {
        (watch_cur, watch_limit)
    } else {
        (best_cur, best_limit)
    }
}

pub fn extract_checkpoint_progress_values(checkpoint: &Value) -> (Value, Value) {
    for key in ["list", "indicators", "indicator"] {
        let nested = checkpoint.get(key).cloned().unwrap_or(Value::Null);
        let (cur_value, limit_value) = extract_task_indicator_values(&nested);
        if number_to_f64(&limit_value) > 0.0 {
            return (cur_value, limit_value);
        }
    }

    let cur_value = coerce_task_number(
        &first_present_value(checkpoint, &["cur_value", "cur", "current", "progress"])
            .unwrap_or(Value::Null),
    );
    let limit_value = coerce_task_number(
        &first_present_value(
            checkpoint,
            &["limit", "target", "total", "max", "max_value"],
        )
        .unwrap_or(Value::Null),
    );
    (cur_value, limit_value)
}
