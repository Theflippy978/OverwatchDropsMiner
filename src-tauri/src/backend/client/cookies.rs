//! Cookie 的归一化与登录态筛选。

use rand::Rng;

use super::super::utils::{get_cookie_value, join_cookie, parse_cookie, quote_component};

pub const DEFAULT_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/122.0.0.0 Safari/537.36";

pub fn generate_live_buvid() -> String {
    // 取 128 位随机数的低 16 位十进制，避免生成带符号位的负数 ID。
    let numeric = rand::random::<u128>() % 10u128.pow(16);
    format!("AUTO{numeric:016}")
}

pub fn uuid4_string() -> String {
    let mut bytes = [0u8; 16];
    rand::thread_rng().fill(&mut bytes);
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0],
        bytes[1],
        bytes[2],
        bytes[3],
        bytes[4],
        bytes[5],
        bytes[6],
        bytes[7],
        bytes[8],
        bytes[9],
        bytes[10],
        bytes[11],
        bytes[12],
        bytes[13],
        bytes[14],
        bytes[15],
    )
}

pub fn build_cookie_state(
    cookie: &str,
    fallback_buvid3: Option<&str>,
) -> (Vec<(String, String)>, String, String) {
    let mut cookie_map = parse_cookie(cookie);
    if !cookie_map.iter().any(|(key, _)| key == "buvid3") {
        // buvid3 缺失会影响直播接口的会话判定，补一个本地生成的值。
        let buvid3 = fallback_buvid3
            .map(str::to_string)
            .unwrap_or_else(|| format!("{}infoc", uuid4_string()));
        cookie_map.push(("buvid3".to_string(), buvid3));
    }
    let cookie_header = join_cookie(&cookie_map);
    let bili_jct = get_cookie_value(&cookie_header, "bili_jct");
    (cookie_map, cookie_header, bili_jct)
}

pub fn build_default_headers(user_agent: &str, cookie_header: &str) -> Vec<(String, String)> {
    vec![
        ("User-Agent".to_string(), user_agent.to_string()),
        (
            "Referer".to_string(),
            "https://www.bilibili.com/".to_string(),
        ),
        ("Origin".to_string(), "https://www.bilibili.com".to_string()),
        ("Cookie".to_string(), cookie_header.to_string()),
    ]
}

pub fn build_live_headers(
    room_id: i64,
    user_agent: &str,
    cookie_header: &str,
    lite: bool,
) -> Vec<(String, String)> {
    let referer = if lite {
        format!("https://live.bilibili.com/blanc/{room_id}?liteVersion=true")
    } else {
        format!("https://live.bilibili.com/{room_id}")
    };
    vec![
        ("Referer".to_string(), referer),
        (
            "Origin".to_string(),
            "https://live.bilibili.com".to_string(),
        ),
        ("User-Agent".to_string(), user_agent.to_string()),
        ("Cookie".to_string(), cookie_header.to_string()),
    ]
}

pub fn build_mission_headers(
    task_id: &str,
    user_agent: &str,
    cookie_header: &str,
) -> Vec<(String, String)> {
    vec![
        (
            "Referer".to_string(),
            format!(
                "https://www.bilibili.com/blackboard/era/award-exchange.html?task_id={}",
                quote_component(task_id)
            ),
        ),
        ("Origin".to_string(), "https://www.bilibili.com".to_string()),
        ("User-Agent".to_string(), user_agent.to_string()),
        ("Cookie".to_string(), cookie_header.to_string()),
    ]
}
