//! 带异常类名的错误：跨进程文案要拼出异常类型名，裸字符串承载不了。

use std::fmt;

#[derive(Debug, Clone)]
pub struct AppErr {
    pub class: &'static str,
    pub message: String,
}

impl AppErr {
    pub fn new(class: &'static str, message: impl Into<String>) -> Self {
        Self {
            class,
            message: message.into(),
        }
    }

    pub fn class(&self) -> &'static str {
        self.class
    }
}

impl fmt::Display for AppErr {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        // 只输出消息本身，对齐直接字符串化的语义；类名只在显式取 class() 的文案里出现。
        formatter.write_str(&self.message)
    }
}

impl PartialEq<&str> for AppErr {
    fn eq(&self, other: &&str) -> bool {
        self.message == *other
    }
}

impl AsRef<str> for AppErr {
    fn as_ref(&self) -> &str {
        &self.message
    }
}
