//! 直播接口请求。

use serde_json::{json, Value};

use super::super::utils::{is_zero_code, py_int_or, py_str, py_truthy};
use super::models::LiveRoomInfo;

fn message_text(payload: &Value) -> String {
    payload
        .get("message")
        .map(py_str)
        .unwrap_or_else(|| "None".to_string())
}

pub fn parse_live_room_info(payload: &Value, room_id: i64) -> Result<LiveRoomInfo, String> {
    if !is_zero_code(payload.get("code")) {
        return Err(format!(
            "获取直播间信息失败 房间号：{room_id}，{}",
            message_text(payload)
        ));
    }

    let data = payload
        .get("data")
        .filter(|v| py_truthy(v))
        .cloned()
        .unwrap_or_else(|| json!({}));
    let room_info = data
        .get("room_info")
        .filter(|v| py_truthy(v))
        .cloned()
        .unwrap_or_else(|| json!({}));

    let real_room_id = py_int_or(room_info.get("room_id"), room_id);
    let ruid = py_int_or(room_info.get("uid"), 0);
    let parent_area_id = py_int_or(room_info.get("parent_area_id"), 0);
    let area_id = py_int_or(room_info.get("area_id"), 0);
    let live_status = py_int_or(room_info.get("live_status"), 0);

    if real_room_id <= 0 || ruid <= 0 {
        return Err(format!("直播间信息不完整 房间号：{room_id}"));
    }
    if parent_area_id <= 0 || area_id <= 0 {
        return Err(format!(
            "直播分区信息缺失 房间号：{room_id} 父分区：{parent_area_id} 分区：{area_id}"
        ));
    }
    Ok(LiveRoomInfo {
        room_id: real_room_id,
        ruid,
        parent_area_id,
        area_id,
        live_status,
    })
}
