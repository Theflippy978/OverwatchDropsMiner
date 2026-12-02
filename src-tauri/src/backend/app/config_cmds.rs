//! 配置命令：文本字段进出、导入导出、verbose 热切换与运行中配置同步。

use serde_json::{json, Value};

use super::{clamp_int, param_bool, param_str, read_config, AppService};
use crate::backend::config::{load_config_data, save_config_data, values_from_config_data};
use crate::backend::constants::{
    MAX_TOTAL_CONNECTIONS, RECONNECT_DELAY_DEFAULT_SECONDS, RECONNECT_DELAY_MAX_SECONDS,
    RECONNECT_DELAY_MIN_SECONDS, TASK_QUERY_INTERVAL_DEFAULT_SECONDS,
    TASK_QUERY_INTERVAL_MAX_SECONDS, TASK_QUERY_INTERVAL_MIN_SECONDS, THREAD_COUNT_DEFAULT,
    THREAD_COUNT_MIN,
};
use crate::backend::utils::{dedupe_task_ids, parse_room_ids, parse_task_ids, parse_url_list};

impl AppService {
    pub async fn save_config(&self, params: &Value) -> Value {
        let config = params.get("config").cloned().unwrap_or(json!({}));
        let verbose = param_bool(&config, "verbose", false);
        let rooms_text = param_str(&config, "rooms_text").trim().to_string();
        let room_ids = if rooms_text.is_empty() {
            Vec::new()
        } else {
            match parse_room_ids(&rooms_text) {
                Ok(ids) => ids,
                Err(error) => {
                    return json!({ "error": super::safe_error_text(error, "ValueError") })
                }
            }
        };
        let task_ids_text = dedupe_task_ids(&param_str(&config, "task_ids_text"));
        let task_ids = if task_ids_text.is_empty() {
            Vec::new()
        } else {
            parse_task_ids(&task_ids_text)
        };
        let notify_urls_text = param_str(&config, "notify_urls_text").trim().to_string();
        let notify_urls = if notify_urls_text.is_empty() {
            Vec::new()
        } else {
            parse_url_list(&notify_urls_text)
        };
        let next = super::ConfigData {
            room_ids,
            thread_count: clamp_int(
                config.get("thread_count_text"),
                THREAD_COUNT_DEFAULT,
                THREAD_COUNT_MIN,
                MAX_TOTAL_CONNECTIONS,
            ),
            reconnect_delay_seconds: clamp_int(
                config.get("reconnect_delay_text"),
                RECONNECT_DELAY_DEFAULT_SECONDS,
                RECONNECT_DELAY_MIN_SECONDS,
                RECONNECT_DELAY_MAX_SECONDS,
            ),
            task_ids,
            task_query_interval_seconds: clamp_int(
                config.get("task_query_interval_text"),
                TASK_QUERY_INTERVAL_DEFAULT_SECONDS,
                TASK_QUERY_INTERVAL_MIN_SECONDS,
                TASK_QUERY_INTERVAL_MAX_SECONDS,
            ),
            notify_urls,
            notify_on_task_complete: param_bool(&config, "notify_on_task_complete", true),
            auto_claim_rewards: param_bool(&config, "auto_claim_rewards", false),
            verbose,
        };
        *super::write_config(&self.config) = next;
        self.apply_verbose(verbose);
        if let Err(error) = self.save_config_file() {
            return json!({ "error": super::safe_error_text(error, "OSError") });
        }
        self.config_response()
    }

    pub async fn load_config(&self) -> Value {
        self.config_response()
    }

    pub async fn set_verbose(&self, params: &Value) -> Value {
        let verbose = param_bool(params, "verbose", false);
        // 勾选即时生效若只改内存，config.json 仍是旧值：重启后前端读磁盘显示未勾选，
        // 后端却按内存里的旧值继续输出详细日志，两处状态无法收敛。故一并落盘。
        {
            let mut data = super::write_config(&self.config);
            data.verbose = verbose;
        }
        self.apply_verbose(verbose);
        if let Err(error) = self.save_config_file() {
            return json!({ "error": super::safe_error_text(error, "OSError") });
        }
        json!({})
    }

    pub async fn export_config(&self, params: &Value) -> Value {
        let path = param_str(params, "path");
        if path.is_empty() {
            return json!({ "error": "未指定导出路径" });
        }
        let payload = self.config_payload(true);
        let target = std::path::PathBuf::from(&path);
        match save_config_data(&target, &payload) {
            Ok(()) => json!({ "path": path }),
            Err(error) => json!({ "error": format!("导出配置失败: {error}") }),
        }
    }

    pub async fn import_config(&self, params: &Value) -> Value {
        let path = param_str(params, "path");
        if path.is_empty() {
            return json!({ "error": "未指定配置文件路径" });
        }
        let target = std::path::PathBuf::from(&path);
        let data = match load_config_data(&target) {
            Ok(data) => data,
            Err(error) => return json!({ "error": format!("导入配置失败: {error}") }),
        };
        let values = values_from_config_data(&data);
        let room_ids = if values.rooms_text.is_empty() {
            Vec::new()
        } else {
            match parse_room_ids(&values.rooms_text) {
                Ok(ids) => ids,
                Err(error) => return json!({ "error": format!("导入配置失败: {error}") }),
            }
        };
        let task_ids = if values.task_ids_text.is_empty() {
            Vec::new()
        } else {
            parse_task_ids(&values.task_ids_text)
        };
        let notify_urls = if values.notify_urls_text.is_empty() {
            Vec::new()
        } else {
            parse_url_list(&values.notify_urls_text)
        };
        let verbose = values.verbose;
        let next = super::ConfigData {
            room_ids,
            thread_count: clamp_int(
                Some(&serde_json::Value::String(values.thread_count_text)),
                THREAD_COUNT_DEFAULT,
                THREAD_COUNT_MIN,
                MAX_TOTAL_CONNECTIONS,
            ),
            reconnect_delay_seconds: clamp_int(
                Some(&serde_json::Value::String(values.reconnect_delay_text)),
                RECONNECT_DELAY_DEFAULT_SECONDS,
                RECONNECT_DELAY_MIN_SECONDS,
                RECONNECT_DELAY_MAX_SECONDS,
            ),
            task_ids,
            task_query_interval_seconds: clamp_int(
                Some(&serde_json::Value::String(values.task_query_interval_text)),
                TASK_QUERY_INTERVAL_DEFAULT_SECONDS,
                TASK_QUERY_INTERVAL_MIN_SECONDS,
                TASK_QUERY_INTERVAL_MAX_SECONDS,
            ),
            notify_urls,
            notify_on_task_complete: values.notify_on_task_complete,
            auto_claim_rewards: values.auto_claim_rewards,
            verbose,
        };
        *super::write_config(&self.config) = next;
        self.apply_verbose(verbose);
        if let Err(error) = self.save_config_file() {
            return json!({ "error": format!("导入配置失败: {error}") });
        }
        self.config_response()
    }

    pub async fn sync_config_to_miners(&self) -> Value {
        let running = self.miners.running_miners();
        if running.is_empty() {
            return json!({});
        }
        let data = read_config(&self.config).clone();
        for miner in running {
            let config = miner.config();
            {
                let mut config = config.write().unwrap_or_else(|error| error.into_inner());
                if data.reconnect_delay_seconds > 0 {
                    config.reconnect_delay_seconds = data.reconnect_delay_seconds;
                }
                if data.task_query_interval_seconds > 0 {
                    config.task_query_interval_seconds = data.task_query_interval_seconds;
                }
                config.notify_on_task_complete = data.notify_on_task_complete;
                if data.task_ids != config.task_ids {
                    config.task_ids = data.task_ids.clone();
                }
            }
            if data.notify_urls
                != miner
                    .config()
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .notify_urls
            {
                miner.update_notifier(data.notify_urls.clone());
            }
        }
        json!({})
    }
}
