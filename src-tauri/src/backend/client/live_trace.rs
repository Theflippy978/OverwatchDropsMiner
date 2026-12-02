//! x25Kn 追踪 HMAC 链与请求参数生成。

use hmac::{Hmac, Mac};
use md5::Md5;
use serde_json::{json, Value};
use sha1::Sha1;
use sha2::{Sha224, Sha256, Sha384, Sha512};

use super::super::error::AppErr;
use super::super::utils::{py_truthy, str_or};
use super::models::{LiveRoomInfo, LiveTraceSession};

/// 紧凑 JSON：序列化不带空格、非 ASCII 原样输出，正是签名串要求的格式。
pub fn compact_json(value: &Value) -> String {
    serde_json::to_string(value).unwrap_or_default()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

// Python 的 int() 解析不了就抛 ValueError；签名链字段静默回退 0 会生成无效签名或错误心跳节奏。
fn py_int(value: &Value) -> Result<i64, AppErr> {
    match value {
        Value::Number(n) => n
            .as_f64()
            .filter(|f| f.is_finite())
            .map(|f| f as i64)
            .ok_or_else(|| AppErr::new("ValueError", format!("无法解析整数: {value}"))),
        Value::Bool(b) => Ok(i64::from(*b)),
        Value::String(s) => s
            .trim()
            .parse::<i64>()
            .map_err(|_| AppErr::new("ValueError", format!("无法解析整数: {s}"))),
        _ => Err(AppErr::new("ValueError", format!("无法解析整数: {value}"))),
    }
}

// data.get(k) or fallback 的语义：假值取 fallback，真值必须能被 int() 解析。
fn py_int_or_strict(value: Option<&Value>, fallback: i64) -> Result<i64, AppErr> {
    match value.filter(|v| py_truthy(v)) {
        Some(v) => py_int(v),
        None => Ok(fallback),
    }
}

macro_rules! hmac_hex {
    ($hasher:ty, $key:expr, $data:expr) => {{
        let mut mac = Hmac::<$hasher>::new_from_slice($key).expect("HMAC 接受任意长度密钥");
        mac.update($data);
        hex(&mac.finalize().into_bytes()).into_bytes()
    }};
}

/// 规则号到摘要算法的映射是签名协议的一部分；返回的是十六进制串的字节。
pub fn hmac_by_rule(data: &[u8], secret_key: &str, rule: i64) -> Result<Vec<u8>, AppErr> {
    let key = secret_key.as_bytes();
    match rule {
        0 => Ok(hmac_hex!(Md5, key, data)),
        1 => Ok(hmac_hex!(Sha1, key, data)),
        2 => Ok(hmac_hex!(Sha256, key, data)),
        3 => Ok(hmac_hex!(Sha224, key, data)),
        4 => Ok(hmac_hex!(Sha512, key, data)),
        5 => Ok(hmac_hex!(Sha384, key, data)),
        _ => Err(AppErr::new(
            "ValueError",
            format!("不支持的 secret_rule: {rule}"),
        )),
    }
}

/// 服务端下发的 secret_key 是签名根密钥；它只参与 HMAC，不进入任何日志文案。
// 参数逐项对应签名协议的字段，包一层结构只为压 lint 反而增加间接层。
#[allow(clippy::too_many_arguments)]
pub fn build_x25kn_signature(
    live_buvid: &str,
    live_uuid: &str,
    parent_area_id: i64,
    area_id: i64,
    seq_id: i64,
    room_id: i64,
    ets: i64,
    duration: i64,
    ts_ms: i64,
    secret_key: &str,
    secret_rule: &[i64],
) -> Result<String, AppErr> {
    let payload = json!({
        "platform": "web",
        "parent_id": parent_area_id,
        "area_id": area_id,
        "seq_id": seq_id,
        "room_id": room_id,
        "buvid": live_buvid,
        "uuid": live_uuid,
        "ets": ets,
        "time": duration,
        "ts": ts_ms,
    });
    let mut current = compact_json(&payload).into_bytes();
    for rule in secret_rule {
        current = hmac_by_rule(&current, secret_key, *rule)?;
    }
    String::from_utf8(current)
        .map_err(|err| AppErr::new("ValueError", format!("x25Kn 签名结果无效: {err}")))
}

pub fn build_live_trace_enter_params(
    room: &LiveRoomInfo,
    live_buvid: &str,
    live_uuid: &str,
    user_agent: &str,
    csrf: &str,
    ts_ms: i64,
) -> Value {
    json!({
        "id": compact_json(&json!([room.parent_area_id, room.area_id, 0, room.room_id])),
        "device": compact_json(&json!([live_buvid, live_uuid])),
        "ruid": room.ruid,
        "ts": ts_ms,
        "is_patch": 0,
        "heart_beat": "[]",
        "ua": user_agent,
        "web_location": "444.8",
        "csrf": csrf,
    })
}

pub fn live_trace_session_from_enter_payload(
    payload: &Value,
    room: &LiveRoomInfo,
) -> Result<LiveTraceSession, AppErr> {
    let data = payload
        .get("data")
        .filter(|value| py_truthy(value))
        .cloned()
        .unwrap_or_else(|| json!({}));

    let mut heartbeat_interval = py_int_or_strict(data.get("heartbeat_interval"), 60)?;
    let ets = py_int_or_strict(data.get("timestamp"), 0)?;
    let secret_key = str_or(data.get("secret_key"), "");
    let secret_rule: Vec<i64> = data
        .get("secret_rule")
        .filter(|value| py_truthy(value))
        .and_then(Value::as_array)
        .map(|items| items.iter().map(py_int).collect::<Result<Vec<_>, _>>())
        .transpose()?
        .unwrap_or_default();

    if secret_key.is_empty() || secret_rule.is_empty() {
        return Err(AppErr::new(
            "ValueError",
            format!("x25Kn/E 返回缺少签名参数 房间号：{}", room.room_id),
        ));
    }
    if heartbeat_interval <= 0 {
        heartbeat_interval = 60;
    }
    if ets <= 0 {
        return Err(AppErr::new(
            "ValueError",
            format!("x25Kn/E 返回 timestamp 无效 房间号：{}", room.room_id),
        ));
    }

    Ok(LiveTraceSession {
        room_id: room.room_id,
        ruid: room.ruid,
        parent_area_id: room.parent_area_id,
        area_id: room.area_id,
        seq_id: 0,
        ets,
        heartbeat_interval,
        secret_key,
        secret_rule,
    })
}

// 参数逐项对应心跳请求字段，保持与进入参数构造一致的调用形态。
#[allow(clippy::too_many_arguments)]
pub fn build_live_trace_heartbeat_params(
    session: &LiveTraceSession,
    live_buvid: &str,
    live_uuid: &str,
    user_agent: &str,
    csrf: &str,
    signature: &str,
    next_seq: i64,
    duration: i64,
    ts_ms: i64,
) -> Value {
    json!({
        "s": signature,
        "id": compact_json(&json!([
            session.parent_area_id, session.area_id, next_seq, session.room_id
        ])),
        "device": compact_json(&json!([live_buvid, live_uuid])),
        "ruid": session.ruid,
        "ets": session.ets,
        "benchmark": session.secret_key,
        "time": duration,
        "ts": ts_ms,
        "trackid": -99998,
        "ua": user_agent,
        "web_location": "444.8",
        "csrf": csrf,
    })
}

pub fn apply_live_trace_heartbeat_payload(
    session: &mut LiveTraceSession,
    payload: &Value,
    next_seq: i64,
) -> Result<(), AppErr> {
    let data = payload
        .get("data")
        .filter(|value| py_truthy(value))
        .cloned()
        .unwrap_or_else(|| json!({}));
    let fallback_interval = if session.heartbeat_interval != 0 {
        session.heartbeat_interval
    } else {
        60
    };
    let mut heartbeat_interval =
        py_int_or_strict(data.get("heartbeat_interval"), fallback_interval)?;
    if heartbeat_interval <= 0 {
        heartbeat_interval = 60;
    }

    session.seq_id = next_seq;
    session.ets = py_int_or_strict(data.get("timestamp"), session.ets)?;
    session.heartbeat_interval = heartbeat_interval;

    let next_secret_key = str_or(data.get("secret_key"), "");
    let trimmed = next_secret_key.trim();
    if !trimmed.is_empty() {
        session.secret_key = trimmed.to_string();
    }
    if let Some(items) = data.get("secret_rule").and_then(Value::as_array) {
        if !items.is_empty() {
            session.secret_rule = items.iter().map(py_int).collect::<Result<Vec<_>, _>>()?;
        }
    }
    Ok(())
}
