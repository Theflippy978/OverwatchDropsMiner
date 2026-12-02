//! 本机浏览器探测与标签归一。

use std::path::PathBuf;
use std::sync::OnceLock;

fn local_appdata_path(relative: &str) -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|root| PathBuf::from(root).join(relative))
}

pub fn find_browser_binary(name: &str) -> Option<PathBuf> {
    let paths: Vec<PathBuf> = if name == "edge" {
        [
            Some(PathBuf::from(
                r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
            )),
            Some(PathBuf::from(
                r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
            )),
            // 用户级安装（无管理员权限安装时）此前缺失会让显式指定的浏览器路径落空。
            local_appdata_path(r"Microsoft\Edge\Application\msedge.exe"),
        ]
        .into_iter()
        .flatten()
        .collect()
    } else {
        [
            Some(PathBuf::from(
                r"C:\Program Files\Google\Chrome\Application\chrome.exe",
            )),
            Some(PathBuf::from(
                r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
            )),
            local_appdata_path(r"Google\Chrome\Application\chrome.exe"),
        ]
        .into_iter()
        .flatten()
        .collect()
    };
    paths.into_iter().find(|path| path.exists())
}

pub fn find_browser(name: &str) -> bool {
    find_browser_binary(name).is_some()
}

#[cfg(windows)]
fn detect_default_browser() -> Option<String> {
    use windows::core::PCWSTR;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ,
        REG_VALUE_TYPE,
    };

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn u16_slice(bytes: &[u8]) -> &[u16] {
        // 注册表返回的是 UTF-16 字节流，长度字段按字节计数。
        unsafe { std::slice::from_raw_parts(bytes.as_ptr() as *const u16, bytes.len() / 2) }
    }

    let mut progids: Vec<String> = Vec::new();
    for scheme in ["https", "http"] {
        let subkey = wide(&format!(
            r"Software\Microsoft\Windows\Shell\Associations\UrlAssociations\{}\UserChoice",
            scheme
        ));
        let value_name = wide("ProgId");
        unsafe {
            let mut hkey = HKEY::default();
            if RegOpenKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(subkey.as_ptr()),
                0,
                KEY_READ,
                &mut hkey,
            )
            .is_err()
            {
                continue;
            }
            let mut kind = REG_VALUE_TYPE::default();
            let mut len = 0u32;
            if RegQueryValueExW(
                hkey,
                PCWSTR(value_name.as_ptr()),
                None,
                Some(&mut kind),
                None,
                Some(&mut len),
            )
            .is_err()
            {
                let _ = RegCloseKey(hkey);
                continue;
            }
            let mut buffer = vec![0u8; len as usize];
            let result = RegQueryValueExW(
                hkey,
                PCWSTR(value_name.as_ptr()),
                None,
                Some(&mut kind),
                Some(buffer.as_mut_ptr()),
                Some(&mut len),
            );
            let _ = RegCloseKey(hkey);
            if result.is_ok() {
                progids.push(
                    String::from_utf16_lossy(u16_slice(&buffer[..len as usize])).to_lowercase(),
                );
            }
        }
    }

    for progid in progids {
        if progid.contains("chrome") && !progid.contains("edge") {
            return Some("chrome".to_string());
        }
        if progid.contains("edge") || progid.contains("msedge") {
            return Some("edge".to_string());
        }
    }
    None
}

#[cfg(not(windows))]
fn detect_default_browser() -> Option<String> {
    None
}

pub fn available_browsers() -> Vec<String> {
    ["chrome", "edge"]
        .iter()
        .filter(|browser| find_browser(browser))
        .map(|browser| browser.to_string())
        .collect()
}

pub fn browser_label(browser: &str) -> String {
    match browser {
        "chrome" => "Google Chrome".to_string(),
        "edge" => "Microsoft Edge".to_string(),
        other => other.to_string(),
    }
}

pub fn browser_try_order(preferred: Option<&str>) -> Vec<String> {
    let available = available_browsers();
    if available.is_empty() {
        return Vec::new();
    }
    if let Some(preferred) = preferred {
        if available.iter().any(|item| item == preferred) {
            let mut order = vec![preferred.to_string()];
            order.extend(available.iter().filter(|item| *item != preferred).cloned());
            return order;
        }
    }
    if let Some(default) = detect_default_browser() {
        if available.contains(&default) {
            let mut order = vec![default.clone()];
            order.extend(
                available
                    .iter()
                    .filter(|item| item.as_str() != default.as_str())
                    .cloned(),
            );
            return order;
        }
    }
    available
}

static LIVE_URL_PATTERNS: OnceLock<Vec<regex::Regex>> = OnceLock::new();

pub fn extract_room_id_from_live_url(text: &str) -> Option<i64> {
    if text.is_empty() {
        return None;
    }
    let patterns = LIVE_URL_PATTERNS.get_or_init(|| {
        [
            r"https?://live\.bilibili\.com/blanc/(\d+)",
            r"https?://live\.bilibili\.com/(\d+)",
            r"live\.bilibili\.com/blanc/(\d+)",
            r"live\.bilibili\.com/(\d+)",
        ]
        .iter()
        .map(|pattern| regex::Regex::new(pattern).expect("live URL pattern is fixed"))
        .collect()
    });
    for pattern in patterns {
        let Some(captures) = pattern.captures(text) else {
            continue;
        };
        let Ok(room_id) = captures[1].parse::<i64>() else {
            continue;
        };
        if room_id > 0 {
            return Some(room_id);
        }
    }
    None
}
