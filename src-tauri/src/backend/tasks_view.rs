//! 任务与领奖结果的可读文本格式化。

use std::cmp::Ordering;
use std::sync::LazyLock;

use regex::Regex;
use unicode_normalization::char::canonical_combining_class;

use super::constants::{is_task_status_done, TASK_STATUS_CLAIMED};
use super::watch_time::estimate_remaining_seconds;

const BAR_WIDTH: usize = 20;

static DURATION_TASK_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(.+?)\d+分钟$").expect("时长任务正则为固定字面量，构造失败说明正则实现已变更")
});

/// 检查点进度视图。完成状态由服务端终态优先推导，不信任滞后的本地计数。
#[derive(Debug, Clone, Default)]
pub struct CheckPointView {
    pub sid: String,
    pub alias: String,
    pub status: i32,
    pub cur_value: f64,
    pub limit_value: f64,
    pub award_name: String,
    pub award_count: f64,
}

impl CheckPointView {
    pub fn is_completed(&self) -> bool {
        if self.limit_value > 0.0 && self.cur_value >= self.limit_value {
            return true;
        }
        is_task_status_done(self.status)
    }
}

/// 任务进度视图。完成状态同样以服务端终态优先，避免 cur 滞后时漏判。
#[derive(Debug, Clone, Default)]
pub struct TaskProgressView {
    pub task_id: String,
    pub task_name: String,
    pub status: i32,
    pub cur_value: f64,
    pub limit_value: f64,
    pub check_points: Vec<CheckPointView>,
}

impl TaskProgressView {
    pub fn is_completed(&self) -> bool {
        if self.limit_value > 0.0 && self.cur_value >= self.limit_value {
            return true;
        }
        is_task_status_done(self.status)
    }
}

/// 领奖结果里的错误码可能是整数也可能是字符串：字符串 "0" 与整数 0 不相等，
/// 两者必须分别保存，否则会把远端返回的字符串 0 误判成成功而不显示错误码。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClaimCode {
    Int(i64),
    Text(String),
}

impl ClaimCode {
    fn is_nonzero(&self) -> bool {
        match self {
            Self::Int(value) => *value != 0,
            Self::Text(_) => true,
        }
    }

    fn display(&self) -> String {
        match self {
            Self::Int(value) => value.to_string(),
            Self::Text(value) => value.clone(),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct RewardClaimResultView {
    pub task_id: String,
    pub task_name: String,
    pub reward_name: String,
    pub success: bool,
    pub skipped: bool,
    pub code: Option<ClaimCode>,
    pub message: String,
}

#[derive(Clone, Copy)]
struct ProgressFields {
    cur: f64,
    limit: f64,
    status: i32,
    is_completed: bool,
}

enum Row {
    Text(String),
    Progress {
        prefix: String,
        fields: ProgressFields,
        suffix: String,
    },
}

fn fields_of_task(task: &TaskProgressView) -> ProgressFields {
    ProgressFields {
        cur: task.cur_value,
        limit: task.limit_value,
        status: task.status,
        is_completed: task.is_completed(),
    }
}

fn fields_of_point(point: &CheckPointView) -> ProgressFields {
    ProgressFields {
        cur: point.cur_value,
        limit: point.limit_value,
        status: point.status,
        is_completed: point.is_completed(),
    }
}

fn text_row(text: impl Into<String>) -> Row {
    Row::Text(text.into())
}

fn progress_row(prefix: String, fields: ProgressFields, suffix: String) -> Row {
    Row::Progress {
        prefix,
        fields,
        suffix,
    }
}

// 6 位有效数字的通用格式：先取一位整数加五位小数的科学形式；舍入可能改变
// 指数，所以指数门槛必须在舍入之后判定，不能用原值先算指数。
fn format_g(value: f64) -> String {
    if !value.is_finite() || value == 0.0 {
        return "0".to_string();
    }
    let sign = if value < 0.0 { "-" } else { "" };
    let scientific = format!("{:.5e}", value.abs());
    let (mantissa, exponent_text) = scientific
        .split_once('e')
        .expect("指数格式由固定格式串产生");
    let exponent: i32 = exponent_text.parse().expect("指数必为整数");
    let digits = mantissa.trim_end_matches('0').trim_end_matches('.');
    let significand: String = digits.chars().filter(|ch| *ch != '.').collect();
    if !(-4..6).contains(&exponent) {
        return format!(
            "{}{}e{}{:02}",
            sign,
            digits,
            if exponent >= 0 { '+' } else { '-' },
            exponent.abs()
        );
    }
    let point = exponent + 1;
    let fixed = if point <= 0 {
        format!("0.{}{}", "0".repeat((-point) as usize), significand)
    } else if point as usize >= significand.len() {
        format!(
            "{}{}",
            significand,
            "0".repeat(point as usize - significand.len())
        )
    } else {
        let offset = point as usize;
        format!("{}.{}", &significand[..offset], &significand[offset..])
    };
    format!("{}{}", sign, fixed)
}

pub(crate) fn format_task_number(value: f64) -> String {
    if !value.is_finite() {
        return "0".to_string();
    }
    // 整数一律输出完整整数串；设 2^53 阈值会把 Python 能精确表达的大整数退化成科学计数法。
    if value.fract() == 0.0 {
        return format!("{}", value as i64);
    }
    format_g(value)
}

pub fn format_seconds_zh(total_seconds: f64) -> String {
    let seconds = if total_seconds.is_finite() && total_seconds > 0.0 {
        total_seconds as i64
    } else {
        0
    };
    let hours = seconds / 3600;
    let remainder = seconds % 3600;
    let minutes = remainder / 60;
    let seconds = remainder % 60;
    if hours > 0 {
        format!("{}小时{:02}分{:02}秒", hours, minutes, seconds)
    } else if minutes > 0 {
        format!("{}分{:02}秒", minutes, seconds)
    } else {
        format!("{}秒", seconds)
    }
}

pub fn format_watch_status_line(
    running: bool,
    bili_cur_minutes: Option<f64>,
    local_elapsed_seconds: f64,
    limit_value: f64,
) -> String {
    let elapsed_text = format_seconds_zh(local_elapsed_seconds);
    let state = if running { "挂宝中" } else { "已暂停" };

    let bili_seg = match bili_cur_minutes {
        Some(value) => format!("有效观看(B站): {}分钟", format_task_number(value)),
        None => "有效观看(B站): --".to_string(),
    };

    let cur = bili_cur_minutes.unwrap_or(0.0);
    let limit = limit_value;
    let remaining_text = if limit > 0.0 && cur < limit {
        match estimate_remaining_seconds(local_elapsed_seconds, cur, limit) {
            Some(remaining) => format_seconds_zh(remaining),
            None => "--".to_string(),
        }
    } else if limit > 0.0 {
        "已达标".to_string()
    } else {
        "--".to_string()
    };

    format!(
        "状态: {} | {} | 本地连接: {} | 预计剩余: {}",
        state, bili_seg, elapsed_text, remaining_text
    )
}

// EAW 的 W/F 字符在等宽字体下占两列，歧义(A)字符按一列算；
// 前缀宽度错一列，后面的进度条与状态列就会整体错位。
fn is_wide(ch: char) -> bool {
    matches!(
        ch as u32,
        0x1100..=0x115F
            | 0x231A..=0x231B
            | 0x2329..=0x232A
            | 0x23E9..=0x23EC
            | 0x23F0
            | 0x23F3
            | 0x25FD..=0x25FE
            | 0x2614..=0x2615
            | 0x2648..=0x2653
            | 0x267F
            | 0x2693
            | 0x26A1
            | 0x26AA..=0x26AB
            | 0x26BD..=0x26BE
            | 0x26C4..=0x26C5
            | 0x26CE
            | 0x26D4
            | 0x26EA
            | 0x26F2..=0x26F3
            | 0x26F5
            | 0x26FA
            | 0x26FD
            | 0x2705
            | 0x270A..=0x270B
            | 0x2728
            | 0x274C
            | 0x274E
            | 0x2753..=0x2755
            | 0x2757
            | 0x2795..=0x2797
            | 0x27B0
            | 0x27BF
            | 0x2B1B..=0x2B1C
            | 0x2B50
            | 0x2B55
            | 0x2E80..=0x2E99
            | 0x2E9B..=0x2EF3
            | 0x2F00..=0x2FD5
            | 0x2FF0..=0x2FFB
            | 0x3000..=0x303E
            | 0x3041..=0x3096
            | 0x3099..=0x30FF
            | 0x3105..=0x312F
            | 0x3131..=0x318E
            | 0x31A0..=0x31BF
            | 0x31C0..=0x31E5
            | 0x31EF..=0x31EF
            | 0x31F0..=0x321F
            | 0x3220..=0x3247
            | 0x3248..=0x324F
            | 0x3250..=0x3289
            | 0x328A..=0x32B0
            | 0x32B1..=0x32BF
            | 0x32C0..=0x32FF
            | 0x3300..=0x33FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xA000..=0xA48C
            | 0xA490..=0xA4C6
            | 0xA960..=0xA97C
            | 0xAC00..=0xD7A3
            | 0xF900..=0xFAFF
            | 0xFE10..=0xFE19
            | 0xFE30..=0xFE6F
            | 0xFF00..=0xFF60
            | 0xFFE0..=0xFFE6
            | 0x16FE0..=0x16FE4
            | 0x17000..=0x187F7
            | 0x18800..=0x18CD5
            | 0x1B000..=0x1B11E
            | 0x1B150..=0x1B152
            | 0x1B164..=0x1B167
            | 0x1B170..=0x1B2FB
            | 0x1F004
            | 0x1F0CF
            | 0x1F18E
            | 0x1F191..=0x1F19A
            | 0x1F200..=0x1F202
            | 0x1F210..=0x1F23B
            | 0x1F240..=0x1F248
            | 0x1F250..=0x1F251
            | 0x1F260..=0x1F265
            | 0x1F300..=0x1F320
            | 0x1F32D..=0x1F335
            | 0x1F337..=0x1F37C
            | 0x1F37E..=0x1F393
            | 0x1F3A0..=0x1F3CA
            | 0x1F3CF..=0x1F3D3
            | 0x1F3E0..=0x1F3F0
            | 0x1F3F4
            | 0x1F3F8..=0x1F43E
            | 0x1F440
            | 0x1F442..=0x1F4FC
            | 0x1F4FF..=0x1F53D
            | 0x1F54B..=0x1F54E
            | 0x1F550..=0x1F567
            | 0x1F57A
            | 0x1F595..=0x1F596
            | 0x1F5A4
            | 0x1F5FB..=0x1F64F
            | 0x1F680..=0x1F6C5
            | 0x1F6CC
            | 0x1F6D0..=0x1F6D2
            | 0x1F6D5..=0x1F6D7
            | 0x1F6EB..=0x1F6EC
            | 0x1F6F4..=0x1F6FC
            | 0x1F7E0..=0x1F7EB
            | 0x1F7F0
            | 0x1F90C..=0x1F93A
            | 0x1F93C..=0x1F945
            | 0x1F947..=0x1F978
            | 0x1F97A..=0x1F9CB
            | 0x1F9CD..=0x1FAFF
            | 0x20000..=0x2FFFD
            | 0x30000..=0x3FFFD
    )
}

pub(crate) fn display_width(text: &str) -> usize {
    text.chars()
        .filter(|ch| canonical_combining_class(*ch) == 0)
        .map(|ch| if is_wide(ch) { 2 } else { 1 })
        .sum()
}

fn pad_display(text: &str, width: usize) -> String {
    let mut result = text.to_string();
    result.push_str(&" ".repeat(width.saturating_sub(display_width(text))));
    result
}

pub(crate) fn short_id(value: &str) -> String {
    let text = value.trim();
    if text.is_empty() {
        return String::new();
    }
    let count = text.chars().count();
    text.chars().skip(count.saturating_sub(4)).collect()
}

fn label_with_id(name: &str, item_id: &str) -> String {
    // or 只按「非空串」选值，全空格也算选中；trim 只在选完之后做，结果允许为空。
    let chosen = if !name.is_empty() {
        name
    } else if !item_id.is_empty() {
        item_id
    } else {
        "未命名任务"
    };
    let label = chosen.trim();
    let short = short_id(item_id);
    if short.is_empty() {
        label.to_string()
    } else {
        format!("{} [{}]", label, short)
    }
}

pub(crate) fn progress_percent(cur: f64, limit: f64) -> i32 {
    if !cur.is_finite() || !limit.is_finite() || limit <= 0.0 {
        return 0;
    }
    ((cur / limit * 100.0) as i64).clamp(0, 100) as i32
}

pub(crate) fn progress_bar(percent: i32) -> String {
    let filled = BAR_WIDTH * percent as usize / 100;
    format!("[{}{}]", "#".repeat(filled), "-".repeat(BAR_WIDTH - filled))
}

fn status_text(fields: ProgressFields, percent: i32) -> String {
    if fields.status == TASK_STATUS_CLAIMED {
        return "✔ 已领取".to_string();
    }
    if fields.is_completed {
        return "✔ 完成".to_string();
    }
    format!("{:>3}%", percent)
}

fn progress_value(fields: ProgressFields) -> String {
    format!(
        "{}/{}",
        format_task_number(fields.cur),
        format_task_number(fields.limit)
    )
}

fn format_progress_inline(fields: ProgressFields, value_width: usize) -> String {
    let mut value = progress_value(fields);
    if value_width > 0 {
        value = format!("{:>width$}", value, width = value_width);
    }
    let percent = progress_percent(fields.cur, fields.limit);
    format!(
        "{}  {} {}",
        value,
        progress_bar(percent),
        status_text(fields, percent)
    )
}

fn same_number(left: f64, right: f64) -> bool {
    (left - right).abs() < 0.000001
}

fn has_meaningful_checkpoints(task: &TaskProgressView) -> bool {
    if task.check_points.len() > 1 {
        return true;
    }
    let Some(point) = task.check_points.first() else {
        return false;
    };
    let alias = point.alias.trim();
    let task_name = task.task_name.trim();
    (!alias.is_empty() && alias != task_name)
        || !same_number(point.cur_value, task.cur_value)
        || !same_number(point.limit_value, task.limit_value)
}

fn format_award_info(point: &CheckPointView) -> String {
    let name = point.award_name.trim();
    if !name.is_empty() && point.award_count > 0.0 {
        format!("{} x{}", name, format_task_number(point.award_count))
    } else {
        name.to_string()
    }
}

fn format_checkpoint_row(point: &CheckPointView) -> Row {
    let label = label_with_id(&point.alias, &point.sid);
    let award = format_award_info(point);
    let suffix = if award.is_empty() {
        String::new()
    } else {
        format!("  {}", award)
    };
    progress_row(format!("   - {}", label), fields_of_point(point), suffix)
}

fn format_task_row(index: usize, task: &TaskProgressView) -> Row {
    let label = label_with_id(&task.task_name, &task.task_id);
    progress_row(
        format!("{}. {}", index, label),
        fields_of_task(task),
        String::new(),
    )
}

fn format_structured_task(index: usize, task: &TaskProgressView) -> Vec<Row> {
    let mut lines = vec![format_task_row(index, task)];
    lines.extend(task.check_points.iter().map(format_checkpoint_row));
    lines
}

fn format_duration_group(index: usize, prefix: &str, tasks: &[&TaskProgressView]) -> Vec<Row> {
    let mut sorted: Vec<&TaskProgressView> = tasks.to_vec();
    sorted.sort_by(|a, b| {
        a.limit_value
            .partial_cmp(&b.limit_value)
            .unwrap_or(Ordering::Equal)
    });
    let cur = sorted
        .iter()
        .map(|task| task.cur_value)
        .fold(f64::NEG_INFINITY, f64::max);
    let mut lines = vec![text_row(format!(
        "{}. {} (当前: {} 分钟)",
        index,
        prefix,
        format_task_number(cur)
    ))];
    for task in sorted {
        let target = format_task_number(task.limit_value);
        lines.push(progress_row(
            format!(
                "   - {}",
                label_with_id(&format!("{}分", target), &task.task_id)
            ),
            fields_of_task(task),
            String::new(),
        ));
    }
    lines
}

enum SequenceItem<'a> {
    Group {
        index: usize,
        prefix: String,
    },
    Task {
        index: usize,
        task: &'a TaskProgressView,
    },
}

fn format_flat_tasks(flat: &[(usize, &TaskProgressView)]) -> Vec<Row> {
    let mut groups: Vec<(String, Vec<&TaskProgressView>)> = Vec::new();
    let mut sequence: Vec<SequenceItem<'_>> = Vec::new();

    for (index, task) in flat {
        if let Some(captures) = DURATION_TASK_RE.captures(&task.task_name) {
            let prefix = captures
                .get(1)
                .map(|matched| matched.as_str().to_string())
                .unwrap_or_default();
            if let Some((_, tasks)) = groups.iter_mut().find(|(name, _)| *name == prefix) {
                tasks.push(task);
            } else {
                groups.push((prefix.clone(), vec![task]));
                sequence.push(SequenceItem::Group {
                    index: *index,
                    prefix,
                });
            }
            continue;
        }
        sequence.push(SequenceItem::Task {
            index: *index,
            task,
        });
    }

    let mut lines = Vec::new();
    for item in sequence {
        match item {
            SequenceItem::Group { index, prefix } => {
                let tasks = groups
                    .iter()
                    .find(|(name, _)| *name == prefix)
                    .map(|(_, tasks)| tasks.as_slice())
                    .expect("分组条目必先于分组任务写入");
                if tasks.len() > 1 {
                    lines.extend(format_duration_group(index, &prefix, tasks));
                } else {
                    lines.push(format_task_row(index, tasks[0]));
                }
            }
            SequenceItem::Task { index, task } => lines.push(format_task_row(index, task)),
        }
    }
    lines
}

fn render_rows(rows: &[Row]) -> Vec<String> {
    let prefix_width = rows
        .iter()
        .filter_map(|row| match row {
            Row::Progress { prefix, .. } => Some(display_width(prefix)),
            Row::Text(_) => None,
        })
        .max()
        .unwrap_or(0);
    let value_width = rows
        .iter()
        .filter_map(|row| match row {
            Row::Progress { fields, .. } => Some(progress_value(*fields).chars().count()),
            Row::Text(_) => None,
        })
        .max()
        .unwrap_or(0);

    rows.iter()
        .map(|row| match row {
            Row::Text(text) => text.clone(),
            Row::Progress {
                prefix,
                fields,
                suffix,
            } => format!(
                "{}  {}{}",
                pad_display(prefix, prefix_width),
                format_progress_inline(*fields, value_width),
                suffix
            ),
        })
        .collect()
}

pub fn format_task_progress(progresses: &[TaskProgressView]) -> String {
    if progresses.is_empty() {
        return "无任务数据".to_string();
    }

    let mut rows: Vec<Row> = Vec::new();
    let mut flat: Vec<(usize, &TaskProgressView)> = Vec::new();
    for (index, task) in progresses.iter().enumerate() {
        if has_meaningful_checkpoints(task) {
            if !flat.is_empty() {
                rows.extend(format_flat_tasks(&flat));
                flat.clear();
            }
            rows.extend(format_structured_task(index + 1, task));
            continue;
        }
        flat.push((index + 1, task));
    }
    if !flat.is_empty() {
        rows.extend(format_flat_tasks(&flat));
    }
    render_rows(&rows).join("\n")
}

pub(crate) fn clean_reward_message(message: &str, skipped: bool) -> String {
    let cleaned = message.trim();
    if cleaned.is_empty() || cleaned == "0" || cleaned == "查看奖励" {
        if skipped {
            "当前不可领取".to_string()
        } else {
            "领取失败".to_string()
        }
    } else {
        cleaned.to_string()
    }
}

pub fn format_reward_claim_results(results: &[RewardClaimResultView]) -> String {
    if results.is_empty() {
        return "无可领取任务数据".to_string();
    }

    let success_count = results
        .iter()
        .filter(|item| item.success && !item.skipped)
        .count();
    let claimed_count = results
        .iter()
        .filter(|item| item.success && item.skipped)
        .count();
    let skipped_count = results
        .iter()
        .filter(|item| item.skipped && !item.success)
        .count();
    let failed_count = results
        .iter()
        .filter(|item| !item.success && !item.skipped)
        .count();

    let mut lines = vec![
        "领取结果".to_string(),
        format!(
            "领取成功 {} 个，已领取 {} 个，跳过 {} 个，失败 {} 个",
            success_count, claimed_count, skipped_count, failed_count
        ),
        String::new(),
    ];
    for item in results {
        let prefix = if item.success && item.skipped {
            "已领取"
        } else if item.success {
            "领取成功"
        } else if item.skipped {
            "跳过"
        } else {
            "失败"
        };
        let name = if !item.task_name.is_empty() {
            item.task_name.as_str()
        } else {
            item.task_id.as_str()
        };
        let reward = if item.reward_name.is_empty() {
            String::new()
        } else {
            format!(" - {}", item.reward_name)
        };
        if item.success {
            lines.push(format!("[{}] {}{}", prefix, name, reward));
            continue;
        }
        let mut message = clean_reward_message(&item.message, item.skipped);
        if let Some(code) = item.code.as_ref().filter(|code| code.is_nonzero()) {
            message = format!("{} （错误码：{}）", message, code.display());
        }
        lines.push(format!("[{}] {}{}: {}", prefix, name, reward, message));
    }
    lines.join("\n")
}
