//! 房间号、任务 ID 与页面结构的解析。

use std::cell::Cell;
use std::collections::HashSet;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value};

// 接口字段可能是任意 JSON 类型；下列函数按 Python 的 str / truthiness / int
// 语义解释它们，否则异构字段在签名拼接与文案里会得到不同的结果。
pub fn py_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

pub fn py_str(value: &Value) -> String {
    match value {
        Value::Null => "None".to_string(),
        Value::Bool(b) => {
            if *b {
                "True".to_string()
            } else {
                "False".to_string()
            }
        }
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        // 容器的 str() 是 repr（单引号优先），不能复用错误文案里带双引号的 json.dumps。
        Value::Array(_) | Value::Object(_) => super::notify::py_repr(value),
    }
}

// `value or fallback` 的字符串化：空串、0、false、空容器和 null 都取 fallback。
pub fn str_or(value: Option<&Value>, fallback: &str) -> String {
    match value {
        Some(v) if py_truthy(v) => py_str(v),
        _ => fallback.to_string(),
    }
}

// 字典 .get(key, default) 的语义：只有键缺失才取默认值，显式 null 会被字符串化为 "None"。
pub fn str_or_missing(value: Option<&Value>, default: &str) -> String {
    match value {
        Some(v) => py_str(v),
        None => default.to_string(),
    }
}

pub fn py_int_or(value: Option<&Value>, fallback: i64) -> i64 {
    let Some(value) = value else {
        return fallback;
    };
    if !py_truthy(value) {
        return fallback;
    }
    match value {
        Value::Number(n) => n
            .as_f64()
            .filter(|f| f.is_finite())
            .map(|f| f as i64)
            .unwrap_or(0),
        Value::Bool(b) => i64::from(*b),
        // 字符串只认整数字面量：带小数点的串在 Python 里会让 int() 抛错，此处按 0 收口。
        Value::String(s) => s.trim().parse::<i64>().unwrap_or(0),
        _ => 0,
    }
}

// urllib.parse.quote(s, safe="") 的等价实现：unreserved 字符原样保留，其余按 UTF-8
// 字节做大写百分号编码；服务端的签名校验对这个大小写与字符集敏感。
pub fn quote_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for &byte in s.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            _ => {
                out.push('%');
                out.push_str(&format!("{byte:02X}"));
            }
        }
    }
    out
}

// json.dumps(obj, ensure_ascii=False) 的等价实现：分隔符带空格，非 ASCII 原样输出。
// 错误文案里直接嵌整份响应，少一个空格就会让逐字对照失败。
pub fn py_json_dumps(value: &Value) -> String {
    match value {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => serde_json::to_string(s).unwrap_or_else(|_| "\"\"".to_string()),
        Value::Array(items) => format!(
            "[{}]",
            items
                .iter()
                .map(py_json_dumps)
                .collect::<Vec<_>>()
                .join(", ")
        ),
        Value::Object(map) => format!(
            "{{{}}}",
            map.iter()
                .map(|(key, value)| format!(
                    "{}: {}",
                    serde_json::to_string(key).unwrap_or_else(|_| "\"\"".to_string()),
                    py_json_dumps(value)
                ))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

pub fn is_zero_code(value: Option<&Value>) -> bool {
    match value {
        Some(Value::Number(n)) => n.as_f64() == Some(0.0),
        // Python 里 False == 0 成立；字符串 "0" == 0 不成立，不能算成功。
        Some(Value::Bool(false)) => true,
        _ => false,
    }
}

pub fn format_room_ids(room_ids: &[i64]) -> String {
    // 紧凑格式不能交给列表的调试打印：其在逗号后会带空格，而按标签取值只认空白前的部分。
    format!(
        "[{}]",
        room_ids
            .iter()
            .map(|room_id| room_id.to_string())
            .collect::<Vec<_>>()
            .join(",")
    )
}

pub fn dedupe_task_ids(value: &str) -> String {
    let mut seen = HashSet::new();
    let mut parts: Vec<&str> = Vec::new();
    for part in value.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        if seen.insert(part) {
            parts.push(part);
        }
    }
    parts.join(",")
}

pub fn normalize_task_ids_text(value: &str) -> String {
    let deduped = dedupe_task_ids(value);
    if deduped.is_empty() {
        return String::new();
    }
    let mut parts: Vec<&str> = deduped.split(',').collect();
    // 排序只用于指纹：任务 ID 是不透明串，按字典序重排会打乱用户看到的时长顺序。
    parts.sort_unstable();
    parts.join(",")
}

pub fn task_ids_fingerprint(task_ids: &Value) -> Vec<String> {
    if let Value::String(text) = task_ids {
        return normalize_task_ids_text(text)
            .split(',')
            .filter(|part| !part.is_empty())
            .map(str::to_string)
            .collect();
    }
    let mut seen = HashSet::new();
    if let Value::Array(items) = task_ids {
        for item in items {
            let cleaned = py_str(item).trim().to_string();
            if !cleaned.is_empty() {
                seen.insert(cleaned);
            }
        }
    }
    let mut result: Vec<String> = seen.into_iter().collect();
    result.sort();
    result
}

pub fn parse_room_ids(raw: &str) -> Result<Vec<i64>, String> {
    let mut room_ids = Vec::new();
    for token in raw.replace('\n', ",").split(',') {
        let cleaned = token.trim();
        if cleaned.is_empty() {
            continue;
        }
        // 非 ASCII 数字（如上标 ²）也可能被判为数字字符，但数值转换会失败，故逐字符排除。
        if !cleaned.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(format!("房间号格式错误: {cleaned}"));
        }
        let room_id = cleaned
            .parse::<i64>()
            .map_err(|_| format!("房间号格式错误: {cleaned}"))?;
        if room_id <= 0 {
            return Err(format!("房间号必须大于 0: {cleaned}"));
        }
        room_ids.push(room_id);
    }
    Ok(room_ids)
}

static TASK_IDS_IN_URL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:^|[?&])task_ids=([^&]+)")
        .expect("task_ids 提取正则为固定字面量，构造失败说明底层正则实现已变更")
});

pub fn parse_task_ids(raw: &str) -> Vec<String> {
    // 先尝试只取粘贴内容里 task_ids 参数的值，再按原有分隔符规则清洗。
    let raw = match TASK_IDS_IN_URL_RE.captures(raw) {
        Some(caps) => caps
            .get(1)
            .map(|m| m.as_str().to_string())
            .unwrap_or_else(|| raw.to_string()),
        None => raw.to_string(),
    };
    let mut task_ids = Vec::new();
    for token in raw.replace('\n', ",").split(',') {
        let cleaned = token.trim();
        if cleaned.is_empty() {
            continue;
        }
        // 参数值可能还粘着后续查询参数，截断到第一个 & 之前。
        let cleaned = cleaned.split('&').next().unwrap_or(cleaned).trim();
        if !cleaned.is_empty() {
            task_ids.push(cleaned.to_string());
        }
    }
    task_ids
}

pub fn parse_url_list(text: &str) -> Vec<String> {
    // 通知地址自带查询参数，& 是地址的一部分，不能像任务 ID 那样截断。
    let mut urls = Vec::new();
    let mut seen = HashSet::new();
    let normalized = text.replace("\r\n", "\n").replace('\n', ",");
    for token in normalized.split(',') {
        let cleaned = token.trim();
        if cleaned.is_empty() || !seen.insert(cleaned.to_string()) {
            continue;
        }
        urls.push(cleaned.to_string());
    }
    urls
}

fn extract_json_object_after_marker(raw: &str, marker: &str) -> Result<Value, String> {
    let marker_index = raw
        .find(marker)
        .ok_or_else(|| format!("未找到标记: {marker}"))?;
    let search_from = marker_index + marker.len();
    let object_start = raw[search_from..]
        .find('{')
        .map(|offset| search_from + offset)
        .ok_or_else(|| format!("标记后未找到 JSON 对象: {marker}"))?;

    let mut depth = 0i32;
    let mut in_string = false;
    let mut escape = false;
    let mut object_end = None;
    for (offset, ch) in raw[object_start..].char_indices() {
        let index = object_start + offset;
        if in_string {
            if escape {
                escape = false;
            } else if ch == '\\' {
                escape = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' => in_string = true,
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    object_end = Some(index + 1);
                    break;
                }
            }
            _ => {}
        }
    }
    let object_end = object_end.ok_or_else(|| format!("标记后的 JSON 对象不完整: {marker}"))?;
    if object_end <= object_start {
        return Err(format!("标记后的 JSON 对象不完整: {marker}"));
    }
    serde_json::from_str(&raw[object_start..object_end]).map_err(|e| e.to_string())
}

// 活动页可以构造极深嵌套，递归解析会先触底；加深度上限把这种页面按「无法解析」处理，
// 触底必须让整次提取返回空，只截断当前分支会留下误导性的部分任务列表。
const MAX_TREE_DEPTH: usize = 512;

fn task_group_position(position_boxes: &[Value], index: usize) -> Option<(f64, f64)> {
    let box_value = position_boxes.get(index)?;
    let left = box_value.get("left")?.as_f64()?;
    let top = box_value.get("top")?.as_f64()?;
    Some((left, top))
}

fn is_same_panel_column(prev: Option<(f64, f64)>, cur: Option<(f64, f64)>) -> bool {
    match (prev, cur) {
        (Some((prev_left, prev_top)), Some((cur_left, cur_top))) => {
            (prev_top - cur_top).abs() <= 10.0 && (prev_left - cur_left).abs() >= 200.0
        }
        _ => false,
    }
}

fn partition_task_group_indexes(
    task_groups: &[Value],
    panels: &[Value],
    position_boxes: &[Value],
) -> Vec<Vec<usize>> {
    if panels.is_empty() {
        return Vec::new();
    }
    if task_groups.len() <= panels.len() {
        return (0..task_groups.len()).map(|index| vec![index]).collect();
    }

    let mut blocks: Vec<Vec<usize>> = Vec::new();
    for index in 0..task_groups.len() {
        let prev_position = if index == 0 {
            None
        } else {
            task_group_position(position_boxes, index - 1)
        };
        let cur_position = task_group_position(position_boxes, index);
        if !blocks.is_empty() && is_same_panel_column(prev_position, cur_position) {
            blocks.last_mut().expect("blocks 非空").push(index);
        } else {
            blocks.push(vec![index]);
        }
    }
    if blocks.len() == panels.len() {
        return blocks;
    }

    // 缺少明确的父子关系时保底按顺序分配：前面的标签页各取一组，最后一个合并剩余任务。
    let mut partitioned: Vec<Vec<usize>> =
        (0..usize::min(panels.len().saturating_sub(1), task_groups.len()))
            .map(|index| vec![index])
            .collect();
    let remaining_start = partitioned.len();
    if remaining_start < task_groups.len() {
        partitioned.push((remaining_start..task_groups.len()).collect());
    }
    partitioned
}

fn extract_task_ids_from_task_group(task_group: &Value, seen: &mut HashSet<String>) -> Vec<String> {
    let mut task_ids = Vec::new();
    let Some(tasklist) = task_group.get("tasklist").and_then(Value::as_array) else {
        return task_ids;
    };
    for task in tasklist {
        let Some(task_obj) = task.as_object() else {
            continue;
        };
        let task_id = str_or(task_obj.get("taskId"), "").trim().to_string();
        if task_id.is_empty() || !seen.insert(task_id.clone()) {
            continue;
        }
        task_ids.push(task_id);
    }
    task_ids
}

fn collect_eva_component_props(
    node: &Value,
    state: &mut Map<String, Value>,
    overflowed: &Cell<bool>,
    depth: usize,
) {
    if depth > MAX_TREE_DEPTH {
        overflowed.set(true);
        return;
    }
    if let Value::Array(items) = node {
        for item in items {
            collect_eva_component_props(item, state, overflowed, depth + 1);
        }
        return;
    }
    let Some(obj) = node.as_object() else {
        return;
    };
    if obj.get("type").and_then(Value::as_str) == Some("Component") {
        if let (Some(name), Some(props)) =
            (obj.get("name").and_then(Value::as_str), obj.get("props"))
        {
            if props.is_object() {
                state
                    .entry(name.to_string())
                    .or_insert_with(|| Value::Array(Vec::new()))
                    .as_array_mut()
                    .expect("该 entry 恒为数组")
                    .push(props.clone());
            }
        }
    }
    let Some(slots) = obj.get("slots").and_then(Value::as_array) else {
        return;
    };
    for slot in slots {
        if let Some(children) = slot.get("children") {
            collect_eva_component_props(children, state, overflowed, depth + 1);
        }
    }
}

fn find_eva_components(
    node: &Value,
    name: &str,
    stop_at: &[&str],
    descend_into_matches: bool,
    overflowed: &Cell<bool>,
    depth: usize,
) -> Vec<Value> {
    let mut matches = Vec::new();
    if depth > MAX_TREE_DEPTH {
        overflowed.set(true);
        return matches;
    }
    if let Value::Array(items) = node {
        for item in items {
            matches.extend(find_eva_components(
                item,
                name,
                stop_at,
                descend_into_matches,
                overflowed,
                depth + 1,
            ));
        }
        return matches;
    }
    let Some(obj) = node.as_object() else {
        return matches;
    };
    let node_name = obj.get("name").and_then(Value::as_str);
    let is_component = obj.get("type").and_then(Value::as_str) == Some("Component");
    if is_component && node_name == Some(name) {
        matches.push(node.clone());
        if !descend_into_matches {
            return matches;
        }
    }
    if is_component && node_name.is_some_and(|n| stop_at.contains(&n)) {
        return matches;
    }

    if let Some(children) = obj.get("children").and_then(Value::as_array) {
        for child in children {
            matches.extend(find_eva_components(
                child,
                name,
                stop_at,
                descend_into_matches,
                overflowed,
                depth + 1,
            ));
        }
    }
    if let Some(slots) = obj.get("slots").and_then(Value::as_array) {
        for slot in slots {
            if let Some(children) = slot.get("children") {
                matches.extend(find_eva_components(
                    children,
                    name,
                    stop_at,
                    descend_into_matches,
                    overflowed,
                    depth + 1,
                ));
            }
        }
    }
    matches
}

fn task_group_label(panel: &Value, index: usize) -> String {
    let fallback = format!("任务组 {}", index + 1);
    let empty = Map::new();
    let tab_item = panel
        .get("tabItem")
        .and_then(Value::as_object)
        .unwrap_or(&empty);
    let tab_props = tab_item
        .get("tabItemProps")
        .and_then(Value::as_object)
        .unwrap_or(&empty);
    let activated_props = tab_item
        .get("activatedTabItemProps")
        .and_then(Value::as_object)
        .unwrap_or(&empty);
    let tab_text = tab_props
        .get("textContent")
        .and_then(Value::as_object)
        .unwrap_or(&empty);
    let activated_text = activated_props
        .get("textContent")
        .and_then(Value::as_object)
        .unwrap_or(&empty);

    let chosen = [tab_text.get("content"), activated_text.get("content")]
        .into_iter()
        .find(|value| value.is_some_and(py_truthy))
        .flatten();
    let label = match chosen {
        Some(value) => py_str(value),
        None => fallback.clone(),
    };
    let label = label.trim();
    if label.is_empty() {
        fallback
    } else {
        label.to_string()
    }
}

fn extract_task_groups_from_eva_layer_tree(
    layer_tree: &Value,
    overflowed: &Cell<bool>,
) -> Vec<Value> {
    let mut groups = Vec::new();
    let tabs_components = find_eva_components(layer_tree, "EvaTabs", &[], true, overflowed, 0);
    for tabs_component in tabs_components {
        let tabs_props = tabs_component
            .get("props")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let active_panel_id = str_or(tabs_props.get("activatedTabPanelId"), "");
        let slots = tabs_component.get("slots").cloned().unwrap_or(Value::Null);
        let panels =
            find_eva_components(&slots, "EvaTabs.Panel", &["EvaTabs"], false, overflowed, 0);
        for (index, panel_component) in panels.iter().enumerate() {
            let Some(panel) = panel_component.get("props").filter(|v| v.is_object()) else {
                continue;
            };
            let mut task_ids = Vec::new();
            let mut seen = HashSet::new();
            let panel_slots = panel_component.get("slots").cloned().unwrap_or(Value::Null);
            let task_components = find_eva_components(
                &panel_slots,
                "EraTasklistPc",
                &["EvaTabs", "EvaTabs.Panel"],
                false,
                overflowed,
                0,
            );
            for task_component in task_components {
                if let Some(props) = task_component.get("props").filter(|v| v.is_object()) {
                    task_ids.extend(extract_task_ids_from_task_group(props, &mut seen));
                }
            }
            if task_ids.is_empty() {
                continue;
            }
            groups.push(serde_json::json!({
                "label": task_group_label(panel, index),
                "task_ids": task_ids,
                "active": str_or(panel.get("id"), "") == active_panel_id,
            }));
        }
    }
    groups
}

fn extract_task_groups_from_state(state: &Value) -> Vec<Value> {
    let Some(task_groups) = state.get("EraTasklistPc").and_then(Value::as_array) else {
        return Vec::new();
    };
    let Some(panels) = state.get("EvaTabs.Panel").and_then(Value::as_array) else {
        return Vec::new();
    };

    if panels.is_empty() {
        // 页面把任务列表扁平化后没有 Tab 结构；整份任务归一组，否则自动获取恒为空。
        let mut task_ids = Vec::new();
        let mut seen = HashSet::new();
        for task_group in task_groups {
            if task_group.is_object() {
                task_ids.extend(extract_task_ids_from_task_group(task_group, &mut seen));
            }
        }
        if task_ids.is_empty() {
            return Vec::new();
        }
        return vec![serde_json::json!({
            "label": "直播间任务",
            "task_ids": task_ids,
            "active": true,
        })];
    }

    let empty: Vec<Value> = Vec::new();
    let position_boxes = state
        .get("EvaPositionBox")
        .and_then(Value::as_array)
        .unwrap_or(&empty);
    let mut active_panel_id = String::new();
    if let Some(first_tab) = state
        .get("EvaTabs")
        .and_then(Value::as_array)
        .and_then(|tabs| tabs.first())
        .filter(|v| v.is_object())
    {
        active_panel_id = str_or(first_tab.get("activatedTabPanelId"), "");
    }

    let indexes_by_panel = partition_task_group_indexes(task_groups, panels, position_boxes);
    let mut groups = Vec::new();
    for (index, panel_value) in panels.iter().enumerate() {
        let Some(panel) = panel_value.as_object() else {
            continue;
        };
        let Some(indexes) = indexes_by_panel.get(index) else {
            continue;
        };
        let panel_id = str_or(panel.get("id"), "");
        let mut task_ids = Vec::new();
        let mut seen = HashSet::new();
        for &task_group_index in indexes {
            let Some(task_group) = task_groups.get(task_group_index).filter(|v| v.is_object())
            else {
                continue;
            };
            task_ids.extend(extract_task_ids_from_task_group(task_group, &mut seen));
        }
        if task_ids.is_empty() {
            continue;
        }
        groups.push(serde_json::json!({
            "label": task_group_label(panel_value, index),
            "task_ids": task_ids,
            "active": panel_id == active_panel_id,
        }));
    }
    groups
}

fn extract_task_groups_from_flat_tasklists(
    layer_tree: &Value,
    overflowed: &Cell<bool>,
) -> Vec<Value> {
    // 页面不再保留 Tab 层级、任务全在扁平 EraTasklistPc 中时按标签页归组会落空。
    let mut task_ids = Vec::new();
    let mut seen = HashSet::new();
    for component in find_eva_components(layer_tree, "EraTasklistPc", &[], true, overflowed, 0) {
        if let Some(props) = component.get("props").filter(|v| v.is_object()) {
            task_ids.extend(extract_task_ids_from_task_group(props, &mut seen));
        }
    }
    if task_ids.is_empty() {
        return Vec::new();
    }
    vec![serde_json::json!({
        "label": "直播间任务",
        "task_ids": task_ids,
        "active": true,
    })]
}

fn extract_bili_live_task_groups_impl(page_html: &str, overflowed: &Cell<bool>) -> Vec<Value> {
    // 服务端把组件 props 渲染在 layerTree 中，脚本随后才按组件名合并到运行时状态；
    // 这里直接完成同样的归组，纯 HTTP 拿到的静态页面也能走同一套逻辑。
    let page_data =
        extract_json_object_after_marker(page_html, "window.__BILIACT_EVAPAGEDATA__ =").ok();
    if let Some(layer_tree) = page_data
        .as_ref()
        .and_then(|data| data.get("layerTree"))
        .filter(|tree| !tree.is_null())
    {
        let groups = extract_task_groups_from_eva_layer_tree(layer_tree, overflowed);
        if !groups.is_empty() {
            return groups;
        }

        // 过渡页面的组件顺序是扁平的，但没有 Tab 父子层级。
        let mut eva_state = Map::new();
        collect_eva_component_props(layer_tree, &mut eva_state, overflowed, 0);
        let groups = extract_task_groups_from_state(&Value::Object(eva_state));
        if !groups.is_empty() {
            return groups;
        }

        let groups = extract_task_groups_from_flat_tasklists(layer_tree, overflowed);
        if !groups.is_empty() {
            return groups;
        }
    }

    // 有些页面的组件 props 直接落在静态状态里；上面的标记缺失时再按该状态归组。
    let state = match extract_json_object_after_marker(page_html, "window.__initialState =") {
        Ok(state) => state,
        Err(_) => return Vec::new(),
    };
    extract_task_groups_from_state(&state)
}

pub fn extract_bili_live_task_groups(page_html: &str) -> Vec<Value> {
    // 深度触底等价于 Python 的 RecursionError：整次提取作废，不能保留前面分支的部分结果。
    let overflowed = Cell::new(false);
    let groups = extract_bili_live_task_groups_impl(page_html, &overflowed);
    if overflowed.get() {
        return Vec::new();
    }
    groups
}

static COOKIE_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\s*([^=;\s]+)\s*=\s*([^;\r\n]*)")
        .expect("Cookie 解析正则为固定字面量，构造失败说明底层正则实现已变更")
});

pub fn parse_cookie(cookie_text: &str) -> Vec<(String, String)> {
    // 重复键保留首次出现的位置、用末次出现的值覆盖，与字典语义一致。
    let mut cookie_map: Vec<(String, String)> = Vec::new();
    for caps in COOKIE_PATTERN.captures_iter(cookie_text) {
        let key = caps
            .get(1)
            .expect("捕获组 1 必存在")
            .as_str()
            .trim()
            .to_string();
        let value = caps
            .get(2)
            .expect("捕获组 2 必存在")
            .as_str()
            .trim()
            .to_string();
        if let Some(entry) = cookie_map.iter_mut().find(|(k, _)| *k == key) {
            entry.1 = value;
        } else {
            cookie_map.push((key, value));
        }
    }
    cookie_map
}

pub fn get_cookie_value(cookie_text: &str, key: &str) -> String {
    parse_cookie(cookie_text)
        .into_iter()
        .find(|(k, _)| k == key)
        .map(|(_, value)| value)
        .unwrap_or_default()
}

pub fn join_cookie(cookie_map: &[(String, String)]) -> String {
    cookie_map
        .iter()
        .map(|(key, value)| {
            // 值里的分号或换行会破坏 Cookie 头结构，直接剔除。
            let cleaned = value.replace(['\r', '\n', ';'], "");
            format!("{key}={cleaned}")
        })
        .collect::<Vec<_>>()
        .join("; ")
}
