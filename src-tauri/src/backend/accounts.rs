//! 账号存储：accounts.json 的加解密读写与顺序调整。

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use chrono::Local;
use serde_json::{json, Value};
use unicode_normalization::UnicodeNormalization;

use super::dpapi;
use super::logging::{self, Level};
use super::paths::get_accounts_path;
use super::utils::py_str;

/// 命令行与 JSON 两侧传入的文本统一走这里；Rust 的 char 无法表示代理项，
/// UTF-8 解码阶段已经排除那一类字符，只需清洗控制字符与做 NFC 归一化。
pub trait SanitizeInput {
    fn as_sanitize_text(&self) -> String;
}

impl SanitizeInput for str {
    fn as_sanitize_text(&self) -> String {
        self.to_string()
    }
}

impl SanitizeInput for String {
    fn as_sanitize_text(&self) -> String {
        self.clone()
    }
}

impl SanitizeInput for Value {
    fn as_sanitize_text(&self) -> String {
        py_str(self)
    }
}

impl<T: SanitizeInput + ?Sized> SanitizeInput for &T {
    fn as_sanitize_text(&self) -> String {
        (*self).as_sanitize_text()
    }
}

pub fn sanitize_text<V: SanitizeInput>(value: V) -> String {
    let normalized: String = value.as_sanitize_text().nfc().collect();
    normalized
        .chars()
        .filter(|ch| {
            let code = *ch as u32;
            let is_control = code < 0x20 || code == 0x7f;
            !is_control || matches!(ch, '\n' | '\r' | '\t')
        })
        .collect()
}

pub fn count_unsafe_chars(value: impl AsRef<str>) -> usize {
    value
        .as_ref()
        .chars()
        .filter(|ch| {
            let code = *ch as u32;
            (code < 0x20 || code == 0x7f) && !matches!(ch, '\n' | '\r' | '\t')
        })
        .count()
}

fn value_str(value: Option<&Value>) -> String {
    value.map(py_str).unwrap_or_default()
}

fn number_value(value: Option<&Value>) -> Option<f64> {
    match value {
        Some(Value::Number(number)) => number.as_f64(),
        Some(Value::String(text)) => text.trim().parse::<f64>().ok(),
        Some(Value::Bool(flag)) => Some(if *flag { 1.0 } else { 0.0 }),
        _ => None,
    }
}

fn uuid4_hex() -> String {
    let mut bytes = rand::random::<[u8; 16]>();
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub const REORDER_REJECTED: &str =
    "排序未生效：提交的账号集合与当前不一致（可能已被其它操作改动），请刷新后重试";

/// 非法 UTF-8 字节逐个丢弃：按替换字符读回会让备注里多出可见的 U+FFFD，
/// 而逐字节跳过与「按原样读入后清洗代理字符」的结果一致。
fn decode_salvage(bytes: &[u8]) -> (String, usize) {
    let mut text = String::new();
    let mut rest = bytes;
    let mut invalid = 0usize;
    while !rest.is_empty() {
        match std::str::from_utf8(rest) {
            Ok(valid) => {
                text.push_str(valid);
                break;
            }
            Err(error) => {
                let valid_up_to = error.valid_up_to();
                text.push_str(std::str::from_utf8(&rest[..valid_up_to]).expect("已判定为合法前缀"));
                let skip = error.error_len().unwrap_or(rest.len() - valid_up_to);
                invalid += skip;
                rest = &rest[valid_up_to + skip..];
            }
        }
    }
    (text, invalid)
}

#[derive(Clone, Debug)]
pub struct Account {
    pub id: String,
    pub remark: String,
    pub encrypted_cookie: String,
    pub created_at: f64,
}

impl Account {
    /// 命令层需要区分解密失败时用 try_cookie；此处给只读访问一个直接的字符串。
    pub fn cookie(&self) -> String {
        self.try_cookie().unwrap_or_default()
    }

    pub fn try_cookie(&self) -> Result<String, String> {
        dpapi::unprotect(&self.encrypted_cookie)
    }

    pub fn to_value(&self) -> Value {
        json!({
            "id": self.id,
            "remark": self.remark,
            "encrypted_cookie": self.encrypted_cookie,
            "created_at": self.created_at,
        })
    }

    pub fn from_value(data: &Value) -> Option<Self> {
        Some(Self {
            id: value_str(data.get("id")),
            remark: value_str(data.get("remark")),
            encrypted_cookie: value_str(data.get("encrypted_cookie")),
            created_at: number_value(data.get("created_at"))?,
        })
    }
}

pub struct AccountStore {
    path: PathBuf,
    accounts: Mutex<Vec<Account>>,
}

impl Default for AccountStore {
    fn default() -> Self {
        Self::new()
    }
}

impl AccountStore {
    pub fn new() -> Self {
        Self::with_path(get_accounts_path())
    }

    /// 指定路径构造并加载；与 `new()` 的差别只是路径来源。
    pub fn load(path: impl Into<PathBuf>) -> Result<Self, String> {
        let store = Self::with_path(path.into());
        store.reload()?;
        Ok(store)
    }

    pub fn with_path(path: PathBuf) -> Self {
        let store = Self {
            path,
            accounts: Mutex::new(Vec::new()),
        };
        let _ = store.reload();
        store
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn reload(&self) -> Result<(), String> {
        if !self.path.exists() {
            *self.lock()? = Vec::new();
            return Ok(());
        }
        let bytes = match fs::read(&self.path) {
            Ok(bytes) => bytes,
            Err(error) => {
                self.quarantine(&format!("账号配置文件无法读取（{error}）"));
                return Ok(());
            }
        };
        let (raw, invalid) = decode_salvage(&bytes);
        if invalid > 0 {
            logging::emit(
                Level::Warning,
                format!(
                    "账号文件含 {invalid} 处非法 UTF-8 字节，已按原样读入并清洗，报错为 stream did not contain valid UTF-8"
                ),
            );
        }
        let data: Value = if raw.trim().is_empty() {
            Value::Array(Vec::new())
        } else {
            match serde_json::from_str(&raw) {
                Ok(data) => data,
                Err(error) => {
                    self.quarantine(&format!("账号配置文件内容损坏（{error}）"));
                    return Ok(());
                }
            }
        };
        let mut accounts = Vec::new();
        let mut repaired = 0usize;
        if let Value::Array(items) = data {
            for item in items {
                let Some(account) = Account::from_value(&item) else {
                    continue;
                };
                let unsafe_count = count_unsafe_chars(&account.remark);
                repaired += unsafe_count;
                accounts.push(Account {
                    remark: sanitize_text(&account.remark),
                    ..account
                });
            }
        }
        if repaired > 0 {
            // 清洗只发生在内存里；落盘留给下一次写操作，避免 load 变成隐式写。
            logging::emit(
                Level::Warning,
                format!("已清洗 {repaired} 个账号备注中的非法字符，下次保存后写回磁盘"),
            );
        }
        *self.lock()? = accounts;
        Ok(())
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, Vec<Account>>, String> {
        self.accounts.lock().map_err(|error| error.to_string())
    }

    fn quarantine(&self, reason: &str) {
        let timestamp = Local::now().format("%Y%m%d-%H%M%S");
        let name = self
            .path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("accounts.json");
        let backup = self
            .path
            .with_file_name(format!("{name}.corrupt-{timestamp}"));
        match fs::rename(&self.path, &backup) {
            Ok(()) => logging::emit(
                Level::Warning,
                format!("{reason}，已备份为 {}", backup.display()),
            ),
            Err(_) => logging::emit(
                Level::Warning,
                format!("{reason}，且备份失败（{}）", backup.display()),
            ),
        }
        if let Ok(mut accounts) = self.lock() {
            accounts.clear();
        }
    }

    fn save_locked(&self, accounts: &[Account]) -> Result<(), String> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        let items: Vec<Value> = accounts.iter().map(Account::to_value).collect();
        let payload = serde_json::to_string_pretty(&Value::Array(items))
            .map_err(|error| error.to_string())?
            .replace('\n', "\r\n");
        let name = self
            .path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| "账号文件路径无效".to_string())?;
        let tmp = self
            .path
            .with_file_name(format!("{name}.tmp{}", std::process::id()));
        let result = (|| -> Result<(), String> {
            let mut file = File::create(&tmp).map_err(|error| error.to_string())?;
            file.write_all(payload.as_bytes())
                .map_err(|error| error.to_string())?;
            file.sync_all().map_err(|error| error.to_string())?;
            drop(file);
            fs::rename(&tmp, &self.path).map_err(|error| error.to_string())
        })();
        if result.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        result
    }

    pub fn save(&self) -> Result<(), String> {
        let accounts = self.lock()?;
        self.save_locked(&accounts)
    }

    pub fn list_accounts(&self) -> Vec<Account> {
        self.lock()
            .map(|accounts| accounts.clone())
            .unwrap_or_default()
    }

    pub fn get(&self, account_id: &str) -> Option<Account> {
        self.lock()
            .ok()?
            .iter()
            .find(|account| account.id == account_id)
            .cloned()
    }

    /// 命令层用 try_add 接住 DPAPI 与落盘失败；只读调用方用 add 直接拿账号。
    pub fn add(&self, cookie: &str, remark: &str) -> Account {
        self.try_add(cookie, remark)
            .unwrap_or_else(|error| panic!("添加账号失败: {error}"))
    }

    pub fn try_add(&self, cookie: &str, remark: &str) -> Result<Account, String> {
        let account = Account {
            id: uuid4_hex(),
            remark: sanitize_text(remark),
            encrypted_cookie: dpapi::protect(cookie.trim())?,
            // 从文件读出的账号缺省 0，但新建账号用当前时间，与落盘格式一致。
            created_at: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs_f64(),
        };
        let mut accounts = self.lock()?;
        accounts.push(account.clone());
        if let Err(error) = self.save_locked(&accounts) {
            accounts.pop();
            return Err(error);
        }
        Ok(account)
    }

    pub fn update(
        &self,
        account_id: &str,
        remark: Option<&str>,
        cookie: Option<&str>,
    ) -> Result<Option<Account>, String> {
        let mut accounts = self.lock()?;
        let Some(index) = accounts.iter().position(|item| item.id == account_id) else {
            return Ok(None);
        };
        let previous = accounts[index].clone();
        if let Some(remark) = remark {
            accounts[index].remark = sanitize_text(remark);
        }
        if let Some(cookie) = cookie {
            if !cookie.trim().is_empty() {
                accounts[index].encrypted_cookie = dpapi::protect(cookie.trim())?;
            }
        }
        if let Err(error) = self.save_locked(&accounts) {
            accounts[index] = previous;
            return Err(error);
        }
        Ok(Some(accounts[index].clone()))
    }

    pub fn remove(&self, account_id: &str) -> Result<bool, String> {
        let mut accounts = self.lock()?;
        let Some(index) = accounts.iter().position(|item| item.id == account_id) else {
            return Ok(false);
        };
        let removed = accounts.remove(index);
        if let Err(error) = self.save_locked(&accounts) {
            accounts.insert(index, removed);
            return Err(error);
        }
        Ok(true)
    }

    pub fn reorder(&self, ordered_ids: &[String]) -> Result<(), String> {
        let mut accounts = self.lock()?;
        let current: Vec<String> = accounts.iter().map(|item| item.id.clone()).collect();
        if ordered_ids.iter().collect::<HashSet<_>>().len() != ordered_ids.len() {
            return Err(REORDER_REJECTED.to_string());
        }
        if ordered_ids.iter().collect::<HashSet<_>>() != current.iter().collect::<HashSet<_>>() {
            return Err(REORDER_REJECTED.to_string());
        }
        if ordered_ids == current.as_slice() {
            return Ok(());
        }
        let previous = accounts.clone();
        let by_id: std::collections::HashMap<&str, Account> = accounts
            .iter()
            .map(|account| (account.id.as_str(), account.clone()))
            .collect();
        let reordered: Vec<Account> = ordered_ids
            .iter()
            .filter_map(|id| by_id.get(id.as_str()).cloned())
            .collect();
        *accounts = reordered;
        if let Err(error) = self.save_locked(&accounts) {
            *accounts = previous;
            return Err(error);
        }
        Ok(())
    }
}
