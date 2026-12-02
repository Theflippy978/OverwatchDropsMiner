//! WBI 签名参数生成与缓存。

use hmac::digest::Digest;
use md5::Md5;
use serde_json::{Map, Value};

use super::super::error::AppErr;
use super::super::utils::{py_str, py_truthy, quote_component, str_or_missing};

// 混钥索引是签名协议本身：改一个数字会让全部请求被服务端判为无效签名，且返回里
// 看不出原因。它只用于签名，故与跨模块取值边界分开存放。
const WBI_MIXIN_KEY_ENC_TAB: [usize; 64] = [
    46, 47, 18, 2, 53, 8, 23, 32, 15, 50, 10, 31, 58, 3, 45, 35, 27, 43, 5, 49, 33, 9, 42, 19, 29,
    28, 14, 39, 12, 38, 41, 13, 37, 48, 7, 16, 24, 55, 40, 61, 26, 17, 0, 1, 60, 51, 30, 4, 22, 25,
    54, 21, 56, 59, 6, 63, 57, 62, 11, 36, 20, 34, 44, 52,
];

pub fn get_mixin_key(img_key: &str, sub_key: &str) -> String {
    let raw = format!("{img_key}{sub_key}");
    // 接口偶发返回短 key，索引可能越界；越界位按空字符处理，签名流程不因此中断。
    let joined: String = WBI_MIXIN_KEY_ENC_TAB
        .iter()
        .filter_map(|&index| raw.chars().nth(index))
        .collect();
    joined.chars().take(32).collect()
}

pub fn encode_query(params: &[(String, String)]) -> String {
    params
        .iter()
        .map(|(key, value)| {
            // 这几个字符在服务端会先被规范化，不先剔除会让签名串与服务端重算的不一致。
            let filtered: String = value.chars().filter(|ch| !"!'()*".contains(*ch)).collect();
            format!("{}={}", quote_component(key), quote_component(&filtered))
        })
        .collect::<Vec<_>>()
        .join("&")
}

fn key_from_url(url: &str) -> String {
    let last_segment = url.rsplit('/').next().unwrap_or(url);
    last_segment
        .split('.')
        .next()
        .unwrap_or(last_segment)
        .to_string()
}

pub fn parse_wbi_keys_from_nav(payload: &Value) -> Result<(String, String), AppErr> {
    const MISSING_WBI_IMG: &str = "nav 返回缺少 wbi_img";
    // 真值但非对象时 Python 会对其调 .get 抛 AttributeError，与缺字段的 ValueError 不是同一异常族。
    let data = match payload.get("data") {
        Some(value) if py_truthy(value) && !value.is_object() => {
            return Err(AppErr::new("AttributeError", MISSING_WBI_IMG));
        }
        other => other.cloned().unwrap_or_default(),
    };
    let wbi_img = match data.get("wbi_img") {
        Some(value) if py_truthy(value) && !value.is_object() => {
            return Err(AppErr::new("AttributeError", MISSING_WBI_IMG));
        }
        other => other.cloned().unwrap_or_default(),
    };
    let img_url = str_or_missing(wbi_img.get("img_url"), "");
    let sub_url = str_or_missing(wbi_img.get("sub_url"), "");
    if img_url.is_empty() || sub_url.is_empty() {
        return Err(AppErr::new("ValueError", MISSING_WBI_IMG));
    }
    let img_key = key_from_url(&img_url);
    let sub_key = key_from_url(&sub_url);
    if img_key.is_empty() || sub_key.is_empty() {
        return Err(AppErr::new("ValueError", "wbi key 解析失败"));
    }
    Ok((img_key, sub_key))
}

pub fn sign_wbi_params(params: &Value, img_key: &str, sub_key: &str, timestamp: i64) -> Value {
    let mixin_key = get_mixin_key(img_key, sub_key);
    let mut signed: Map<String, Value> = params.as_object().cloned().unwrap_or_default();
    signed.insert("wts".to_string(), Value::Number(timestamp.into()));
    // 签名串按键名排序；w_rid 本身不参与这一轮，否则服务端重算必然不同。
    let mut sorted: Vec<(String, String)> = signed
        .iter()
        .map(|(key, value)| (key.clone(), py_str(value)))
        .collect();
    sorted.sort_by(|left, right| left.0.cmp(&right.0));
    let query = encode_query(&sorted);
    let digest = format!(
        "{:x}",
        Md5::digest(format!("{query}{mixin_key}").as_bytes())
    );
    signed.insert("w_rid".to_string(), Value::String(digest));
    Value::Object(signed)
}
