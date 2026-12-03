//! 终端显示宽度估算与截断：CJK 与 emoji 按两列计。
//!
//! 不引入 `unicode-width` 依赖：这里只处理项目实际会显示的中文路径与常见 emoji，
//! 覆盖东亚宽字符、全角字符与 emoji 的主要区间；其余字符按一列计。

/// 估算字符占用的终端列数。
fn char_width(character: char) -> usize {
    let code = u32::from(character);
    if is_wide(code) { 2 } else { 1 }
}

/// 东亚宽字符与 emoji 的常见区间。
fn is_wide(code: u32) -> bool {
    matches!(code,
        0x1100..=0x115F
        | 0x2E80..=0xA4CF
        | 0xAC00..=0xD7A3
        | 0xF900..=0xFAFF
        | 0xFE10..=0xFE19
        | 0xFE30..=0xFE6F
        | 0xFF00..=0xFF60
        | 0xFFE0..=0xFFE6
        | 0x1F300..=0x1FAFF
        | 0x20000..=0x3FFFD
    )
}

/// 字符串的终端显示宽度（列数）。
#[must_use]
pub fn display_width(text: &str) -> usize {
    text.chars().map(char_width).sum()
}

/// 截断到最多 `max_width` 列，超限时用 `…` 结尾，不切断字符。
///
/// 返回值的显示宽度不超过 `max_width`；`max_width` 为 0 时返回空串。
#[must_use]
pub fn truncate_to_width(text: &str, max_width: usize) -> String {
    if display_width(text) <= max_width {
        return text.to_owned();
    }
    if max_width == 0 {
        return String::new();
    }

    let (end, _) = prefix_fit(text, max_width.saturating_sub(1));
    let mut result = String::with_capacity(end + 3);
    result.push_str(&text[..end]);
    result.push('…');
    result
}

/// 路径中段省略：保留开头（盘符 / 根）与结尾（文件名），中间用 `…` 替代。
///
/// 用于仪表盘与汇总中「只做定位、不需复现」的位置；命令本体永远不用本函数。
/// 结尾占比略高，因为文件名比中间目录更能标识文件。
#[must_use]
pub fn truncate_path(text: &str, max_width: usize) -> String {
    if display_width(text) <= max_width {
        return text.to_owned();
    }
    if max_width <= 1 {
        return truncate_to_width(text, max_width);
    }

    let budget = max_width - 1; // 留给 `…`
    let head_budget = budget / 3;
    let tail_budget = budget - head_budget;

    let (head_end, _) = prefix_fit(text, head_budget);
    let (tail_start, _) = suffix_fit(text, tail_budget);

    // 极端情况下首尾可能重叠（例如文本全是宽字符且预算极小），退化为普通截断。
    if head_end > tail_start {
        return truncate_to_width(text, max_width);
    }

    let mut result = String::with_capacity(head_end + (text.len() - tail_start) + 3);
    result.push_str(&text[..head_end]);
    result.push('…');
    result.push_str(&text[tail_start..]);
    result
}

/// 从开头取不超过 `max_width` 列的最长前缀，返回字节终点与实际列宽。
fn prefix_fit(text: &str, max_width: usize) -> (usize, usize) {
    let mut used = 0;
    let mut end = 0;
    for (index, character) in text.char_indices() {
        let width = char_width(character);
        if used + width > max_width {
            break;
        }
        used += width;
        end = index + character.len_utf8();
    }
    (end, used)
}

/// 从结尾取不超过 `max_width` 列的最长后缀，返回字节起点与实际列宽。
fn suffix_fit(text: &str, max_width: usize) -> (usize, usize) {
    let mut used = 0;
    let mut start = text.len();
    for (index, character) in text.char_indices().rev() {
        let width = char_width(character);
        if used + width > max_width {
            break;
        }
        used += width;
        start = index;
    }
    (start, used)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ascii_width_is_char_count() {
        assert_eq!(display_width("abc"), 3);
        assert_eq!(truncate_to_width("abcdef", 4), "abc…");
    }

    #[test]
    fn cjk_and_emoji_count_as_two_columns() {
        assert_eq!(display_width("中文"), 4);
        assert_eq!(display_width("🚧"), 2);
        assert_eq!(truncate_to_width("中文abc", 5), "中文…");
    }

    #[test]
    fn never_splits_a_character() {
        let result = truncate_to_width("🚧🚧🚧", 3);
        assert_eq!(result, "🚧…");
        assert_eq!(display_width(&result), 3);
    }

    #[test]
    fn short_text_is_unchanged() {
        assert_eq!(truncate_to_width("短", 10), "短");
        assert_eq!(truncate_to_width("", 0), "");
    }

    #[test]
    fn truncate_path_keeps_head_and_filename() {
        let path = "D:\\projects\\media-box\\test-assets\\2026\\batch-03\\a.mkv";
        let shown = truncate_path(path, 30);
        assert!(shown.starts_with("D:\\"), "{shown}");
        assert!(shown.ends_with("a.mkv"), "{shown}");
        assert!(shown.contains('…'), "{shown}");
        assert!(display_width(&shown) <= 30, "{shown}");
    }

    #[test]
    fn truncate_path_handles_cjk_and_narrow_budget() {
        let shown = truncate_path("中文目录\\很长的文件名.mkv", 10);
        // 宽字符每个占两列、`…` 占一列，总宽只能是奇数，无法恰好填满 10 列；
        // 契约是「不超过上限」，不是「精确等于」。
        assert!(display_width(&shown) <= 10, "{shown}");
        assert!(shown.contains('…'), "{shown}");
        assert!(shown.starts_with('中'), "应保留开头：{shown}");
        assert!(shown.ends_with("mkv"), "应保留文件名：{shown}");
    }

    #[test]
    fn truncate_path_prioritizes_filename_when_budget_is_tiny() {
        // 预算只够一个字符时优先保留文件名结尾（文档约定结尾占比更高）。
        assert_eq!(truncate_path("abc", 2), "…c");
    }
}
