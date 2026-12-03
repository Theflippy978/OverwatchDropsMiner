// Tauri 2 惯例：全部 Builder 配置集中在 lib 的 run()，bin 只做入口。
// 原先 main.rs 持有全部逻辑、lib.rs 只有 7 行残缺副本，导致移动端入口
// 下**全部命令**都不存在、dialog 插件未注册（而 capabilities 仍授予
// dialog:default），两处配置也已经开始漂移。
// （这里刻意不写死命令条数：写死数字会在功能增删时腐烂。）
pub mod backend;
pub mod commands;

use std::sync::Arc;

use tauri::{Emitter, Manager};

use crate::backend::app::AppService;
use crate::backend::logging;

/// AppUserModelID：影响任务栏分组与通知归属。
/// 必须与 tauri.conf.json 的 identifier / productName 保持同源语义，
/// 改产品名时容易漏改，故集中在此处。
const APP_USER_MODEL_ID: &str = "OverwatchDropsMiner.GUI.1";

pub fn run() {
    let app = tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            let service = AppService::new();
            {
                let handle = app.handle().clone();
                // 后端只负责产生事件；窗口通道由这一处接线，未注册时后端静默。
                let _ = logging::set_event_sink(Box::new(
                    move |event: &str, data: serde_json::Value| {
                        if let Err(error) = handle.emit(event, data) {
                            eprintln!("转发事件失败: {}", error);
                        }
                    },
                ));
            }
            // 日志批量投递：每 80ms 把攒下的日志作为一条 log-batch 事件发出，
            // 避免多条日志逐条同步过 IPC 争抢 WebView 主线程（实测见 logging.rs）。
            tauri::async_runtime::spawn(async move {
                loop {
                    tokio::time::sleep(std::time::Duration::from_millis(
                        logging::LOG_BATCH_FLUSH_MS,
                    ))
                    .await;
                    logging::flush_log_batch();
                }
            });
            app.manage(Arc::clone(&service));
            // setup 运行在 Tauri 的异步运行时内，再套一层 spawn 可避免
            // 运行时实现变化时轮询任务无处托管。
            tauri::async_runtime::spawn(async move {
                service.start_poll_loop();
            });
            #[cfg(windows)]
            {
                unsafe {
                    // 失败（如已被 WebView2 以 MTA 初始化）不致命，
                    // 但要留下日志——静默忽略会让 COM 相关故障无从排查。
                    let hr = windows::Win32::System::Com::CoInitializeEx(
                        None,
                        windows::Win32::System::Com::COINIT_APARTMENTTHREADED,
                    );
                    if hr.is_err() {
                        eprintln!("[tauri] CoInitializeEx 失败: {:?}", hr);
                    }
                    let app_user_model_id: Vec<u16> = APP_USER_MODEL_ID
                        .encode_utf16()
                        .chain(std::iter::once(0))
                        .collect();
                    // 进程级一次性初始化，不配对 CoUninitialize（进程即将长期运行）
                    let _ = windows::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID(
                        windows::core::PCWSTR(app_user_model_id.as_ptr()),
                    );
                }
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::get_accounts,
            commands::add_account,
            commands::remove_account,
            commands::rename_account,
            commands::reorder_accounts,
            commands::start_miner,
            commands::stop_miner,
            commands::get_account_status,
            commands::save_config,
            commands::load_config,
            commands::set_verbose,
            commands::qr_login,
            commands::qr_poll,
            commands::qr_cancel,
            commands::browser_capture,
            commands::send_notification,
            commands::claim_rewards,
            commands::refresh_tasks,
            commands::auto_fetch_room_id,
            commands::auto_fetch_task_ids,
            commands::auto_fetch_task_ids_mode2,
            commands::export_config,
            commands::import_config,
            commands::sync_config_to_miners,
            commands::shutdown,
            commands::check_update,
            commands::get_build_channel,
            commands::detect_browsers,
        ])
        .build(tauri::generate_context!())
        .expect("error while building tauri application");

    app.run(|_, _| {});
}
