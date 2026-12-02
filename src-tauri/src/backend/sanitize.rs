//! URL 查询串脱敏：异常文本跨进程进入日志前必须打掉其中的会话凭据。

use std::sync::LazyLock;

use regex::Regex;

// 带前缀的键名逐个列出：\b 不会在 access_token 内部切出 token；分号也是参数
// 终止符，只按 & 截断会漏掉「SESSDATA=a; bili_jct=b」里的后一个凭据。
// corpsecret 由调用方单独处理，不经这条正则。
static SENSITIVE_PARAM_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)\b(csrf_token|csrf|bili_jct|sessdata|access_key|access_token|token|sendkey|qrcode_key|key|benchmark|s)=([^&;\s'"]+)"#,
    )
    .expect("脱敏正则为固定字面量，构造失败说明底层正则实现已变更")
});

pub fn sanitize_url(url: &str) -> String {
    SENSITIVE_PARAM_RE.replace_all(url, "${1}=***").into_owned()
}

pub fn sanitize_exception_text(text: impl AsRef<str>) -> String {
    sanitize_url(text.as_ref())
}
