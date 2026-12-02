//! Windows DPAPI 加解密：与账号文件里的 base64 密文格式互通。

#[cfg(windows)]
use base64::engine::general_purpose::STANDARD;
#[cfg(windows)]
use base64::Engine;

#[cfg(windows)]
fn blob_bytes(blob: &windows::Win32::Security::Cryptography::CRYPT_INTEGER_BLOB) -> Vec<u8> {
    if blob.cbData == 0 || blob.pbData.is_null() {
        return Vec::new();
    }
    unsafe { std::slice::from_raw_parts(blob.pbData, blob.cbData as usize).to_vec() }
}

/// 释放 LocalAlloc 缓冲；失败仅告警不中断（不影响加解密与数据）。
/// LocalFree 成功返回 NULL、失败返回原句柄，静默丢弃返回值会丢掉这唯一的失败信号。
#[cfg(windows)]
fn free_local_buffer(ptr: *mut std::ffi::c_void) {
    use windows::Win32::Foundation::{LocalFree, HLOCAL};
    let freed = unsafe { LocalFree(HLOCAL(ptr)) };
    if !freed.0.is_null() {
        crate::backend::logging::emit(
            crate::backend::logging::Level::Warning,
            "LocalFree 释放内存失败",
        );
    }
}

#[cfg(windows)]
fn win_error(err: &windows::core::Error) -> String {
    use std::ffi::c_void;

    use windows::core::PWSTR;
    use windows::Win32::System::Diagnostics::Debug::{
        FormatMessageW, FORMAT_MESSAGE_ALLOCATE_BUFFER, FORMAT_MESSAGE_FROM_SYSTEM,
        FORMAT_MESSAGE_IGNORE_INSERTS,
    };

    // DPAPI 的错误来自 GetLastError，被包装成 0x80070000 | code 的 HRESULT；
    // 直接显示 HRESULT 会得到 0x80070005 这类数值，与系统错误的十进制编号口径不同。
    let hresult = err.code().0 as u32;
    let code = if ((hresult >> 16) & 0x07FF) == 7 {
        hresult & 0xFFFF
    } else {
        hresult
    };

    // 用 Win32 码而非 HRESULT 取消息，并按用户默认语言本地化；结尾的 CRLF
    // 属于 FormatMessage 的排版，拼进错误文案会变成两行。
    let mut buffer = PWSTR::null();
    let flags =
        FORMAT_MESSAGE_ALLOCATE_BUFFER | FORMAT_MESSAGE_FROM_SYSTEM | FORMAT_MESSAGE_IGNORE_INSERTS;
    let size = unsafe {
        FormatMessageW(
            flags,
            None,
            code,
            0,
            PWSTR(&mut buffer as *mut PWSTR as *mut u16),
            0,
            None,
        )
    };
    let message = if size > 0 && !buffer.is_null() {
        let text = String::from_utf16_lossy(unsafe {
            std::slice::from_raw_parts(buffer.0, size as usize)
        });
        let trimmed = text.trim_end().to_string();
        free_local_buffer(buffer.0 as *mut c_void);
        trimmed
    } else {
        err.message()
    };
    format!("[WinError {code}] {message}")
}

#[cfg(windows)]
pub fn protect(plaintext: &str) -> Result<String, String> {
    use std::ffi::c_void;

    use windows::core::PCWSTR;
    use windows::Win32::Security::Cryptography::{
        CryptProtectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };

    let mut raw = plaintext.as_bytes().to_vec();
    let input = CRYPT_INTEGER_BLOB {
        cbData: raw.len() as u32,
        pbData: raw.as_mut_ptr(),
    };
    let mut output = CRYPT_INTEGER_BLOB::default();

    // 无额外熵、不弹 UI：改任意一项都会让已有账号文件里的密文解不开。
    if let Err(err) = unsafe {
        CryptProtectData(
            &input,
            PCWSTR::null(),
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    } {
        return Err(format!("CryptProtectData 失败: {}", win_error(&err)));
    }
    let encrypted = blob_bytes(&output);
    free_local_buffer(output.pbData as *mut c_void);
    Ok(STANDARD.encode(encrypted))
}

#[cfg(windows)]
pub fn unprotect(ciphertext: &str) -> Result<String, String> {
    use std::ffi::c_void;

    use windows::Win32::Security::Cryptography::{
        CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };

    let mut raw = STANDARD
        .decode(ciphertext.as_bytes())
        .map_err(|_| "无效的加密数据".to_string())?;
    let input = CRYPT_INTEGER_BLOB {
        cbData: raw.len() as u32,
        pbData: raw.as_mut_ptr(),
    };
    let mut output = CRYPT_INTEGER_BLOB::default();

    if let Err(err) = unsafe {
        CryptUnprotectData(
            &input,
            None,
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    } {
        return Err(format!("CryptUnprotectData 失败: {}", win_error(&err)));
    }
    let plain = blob_bytes(&output);
    free_local_buffer(output.pbData as *mut c_void);
    String::from_utf8(plain).map_err(|err| err.to_string())
}

#[cfg(not(windows))]
pub fn protect(_plaintext: &str) -> Result<String, String> {
    Err("DPAPI 仅在 Windows 上可用".to_string())
}

#[cfg(not(windows))]
pub fn unprotect(_ciphertext: &str) -> Result<String, String> {
    Err("DPAPI 仅在 Windows 上可用".to_string())
}
