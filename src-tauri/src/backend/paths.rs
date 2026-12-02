//! 配置目录与状态文件路径：隔离模式优先，其余情况回落到本机应用数据目录。

use std::env;
use std::path::{Component, PathBuf};

pub const CONFIG_DIR_ENV_VAR: &str = "OW_CONFIG_DIR";
pub const APP_DATA_DIR_NAME: &str = "OverwatchDropsMiner";
pub const ACCOUNTS_FILE_NAME: &str = "accounts.json";
pub const UPDATE_STATE_FILE_NAME: &str = "update_check.json";

fn env_trimmed(key: &str) -> String {
    env::var(key).unwrap_or_default().trim().to_string()
}

pub fn is_isolated() -> bool {
    !env_trimmed(CONFIG_DIR_ENV_VAR).is_empty()
}

fn home_dir() -> Option<PathBuf> {
    env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(PathBuf::from))
}

fn expand_user(path: &str) -> PathBuf {
    if path == "~" || path.starts_with("~/") || path.starts_with("~\\") {
        if let Some(home) = home_dir() {
            let rest = path[1..].trim_start_matches(['/', '\\']);
            return home.join(rest);
        }
    }
    PathBuf::from(path)
}

fn lexical_resolve(path: PathBuf) -> PathBuf {
    let path = if path.is_absolute() {
        path
    } else {
        env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    };
    // 已存在的路径解析符号链接；尚不存在时退化为词法规范化，
    // 否则首次启动建目录前就会因 canonicalize 失败而拿不到配置目录。
    if path.exists() {
        if let Ok(canonical) = std::fs::canonicalize(&path) {
            return canonical;
        }
    }
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => out.push(prefix.as_os_str()),
            Component::RootDir => out.push(std::path::MAIN_SEPARATOR.to_string()),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(part) => out.push(part),
        }
    }
    out
}

pub fn get_config_dir() -> PathBuf {
    let configured = env_trimmed(CONFIG_DIR_ENV_VAR);
    if !configured.is_empty() {
        return lexical_resolve(expand_user(&configured));
    }
    let appdata = env_trimmed("APPDATA");
    if !appdata.is_empty() {
        return PathBuf::from(appdata).join(APP_DATA_DIR_NAME);
    }
    home_dir().unwrap_or_default().join(APP_DATA_DIR_NAME)
}

pub fn get_accounts_path() -> PathBuf {
    get_config_dir().join(ACCOUNTS_FILE_NAME)
}

// 自动更新检查的节流状态刻意不并入配置：那是用户可见、可导入导出的内容，
// 混进「上次检查时间」会让导出带上无关字段，导入还会重置检查节奏。
pub fn get_update_state_path() -> PathBuf {
    get_config_dir().join(UPDATE_STATE_FILE_NAME)
}
