//! 扫码登录命令：生成二维码、轮询状态与释放会话。

use std::io::Cursor;

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use qrcode::EcLevel;
use serde_json::{json, Value};

use super::AppService;
use crate::backend::client::qr_login::{QrLoginApi, QrLoginStatus};
use crate::backend::utils::py_truthy;

fn make_qr_data_url(url: &str) -> Result<String, String> {
    let code = qrcode::QrCode::with_error_correction_level(url, EcLevel::M)
        .map_err(|error| error.to_string())?;
    let width = code.width();
    let colors = code.into_colors();
    let image = qrcode::render::Renderer::<image::Luma<u8>>::new(&colors, width, 2)
        .module_dimensions(4, 4)
        .build();
    let mut buffer = Cursor::new(Vec::new());
    image::DynamicImage::ImageLuma8(image)
        .write_to(&mut buffer, image::ImageFormat::Png)
        .map_err(|error| error.to_string())?;
    Ok(format!(
        "data:image/png;base64,{}",
        STANDARD.encode(buffer.get_ref())
    ))
}

impl AppService {
    pub async fn qr_login(&self) -> Value {
        self.close_qr();
        let api = match QrLoginApi::new() {
            Ok(api) => api,
            Err(error) => {
                return json!({
                    "error": format!("生成二维码失败: {}", super::safe_error(&error))
                })
            }
        };
        let challenge = match api.generate().await {
            Ok(challenge) => challenge,
            Err(error) => {
                self.close_qr();
                return json!({
                    "error": format!("生成二维码失败: {}", super::safe_error(&error))
                });
            }
        };
        let image = match make_qr_data_url(&challenge.url) {
            Ok(image) => image,
            Err(error) => {
                self.close_qr();
                return json!({
                    "error": format!(
                        "生成二维码失败: {}",
                        super::safe_error_text(error, "QrError")
                    )
                });
            }
        };
        self.set_qr(api, challenge.key.clone());
        json!({
            "qr_url": challenge.url,
            "qr_key": challenge.key,
            "qr_image": image,
        })
    }

    pub async fn qr_poll(&self, params: &Value) -> Value {
        let (api, stored_key) = self.qr_session();
        let requested = params
            .get("qr_key")
            .filter(|value| py_truthy(value))
            .map(crate::backend::utils::py_str)
            .unwrap_or_default();
        let key = if requested.is_empty() {
            stored_key
        } else {
            requested
        };
        let Some(api) = api else {
            return json!({ "error": "二维码会话不存在，请重新生成" });
        };
        if key.is_empty() {
            return json!({ "error": "二维码会话不存在，请重新生成" });
        }
        let result = match api.poll(&key).await {
            Ok(result) => result,
            Err(error) => {
                return json!({
                    "error": format!("查询扫码状态失败: {}", super::safe_error(&error))
                })
            }
        };
        match result.status {
            QrLoginStatus::Unscanned => json!({ "status": "unscanned" }),
            QrLoginStatus::ConfirmedPending => json!({ "status": "scanned" }),
            QrLoginStatus::Expired => {
                self.close_qr();
                json!({ "status": "expired" })
            }
            QrLoginStatus::Success => {
                self.close_qr();
                json!({ "status": "success", "cookie": result.cookie })
            }
        }
    }

    pub async fn qr_cancel(&self) -> Value {
        self.close_qr();
        json!({})
    }
}
