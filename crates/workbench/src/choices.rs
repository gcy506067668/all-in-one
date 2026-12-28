//! Strict detector for Agent interactive multiple-choice prompts (such as `agy --acp`'s
//! `ask_question` output). Shared between `aio-workbench` (to pause auto-draining queued
//! prompts while the Agent awaits a user choice) and `aio-app` (to render clickable option cards).

use std::sync::Arc;

use crate::TimelineItem;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChoiceOption {
    pub number: usize,
    pub label: String,
    pub recommended: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChoiceQuestion {
    pub prompt: String,
    pub options: Vec<ChoiceOption>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InteractiveChoicePrompt {
    pub preamble: String,
    pub questions: Vec<ChoiceQuestion>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChoiceMarkerStyle {
    /// `- [1] ...` / `* [1] ...` (exact `agy --acp` `ask_question` output).
    BulletBracket,
    /// Bare `[1] ...` without bullet prefix (can also appear in citations/footnotes).
    BareBracket,
    /// `1. ...` or `1) ...`.
    PlainNumber,
}

struct RawChoiceBlock {
    start_line: usize,
    end_line: usize,
    options: Vec<ChoiceOption>,
    has_bullet_bracket: bool,
    has_recommended: bool,
}

/// Returns `true` when the latest assistant text reply in `timeline` ends with a structured
/// interactive choice prompt awaiting user selection (shared by `settle_turn` and composer UI).
pub fn last_assistant_reply_awaits_choice(timeline: &[Arc<TimelineItem>]) -> bool {
    for item in timeline.iter().rev() {
        match item.as_ref() {
            TimelineItem::AssistantMessage { text, .. } => {
                if !text.trim().is_empty() {
                    return parse_interactive_choices(text).is_some();
                }
            }
            TimelineItem::UserMessage { .. } => break,
            _ => {}
        }
    }
    false
}

/// Detects single- or multi-question interactive multiple-choice prompts emitted by agents.
///
/// Design invariant (precision-first to avoid hijacking ordinary Markdown numbered reports):
/// - Explicit bracketed options (`- [1] ...`, `- [2] ...`, `[1] ...`, as emitted by `agy --acp`
///   `ask_question`) are matched when preceded by a non-empty prompt and reaching the end of the
///   message.
/// - Plain numbered lists (`1. ...`, `2. ...`) are ONLY matched when they do not resemble a
///   documentation/changelog section (no Markdown headings, links, bold key-value report headers,
///   or long multi-sentence paragraphs) AND either carry `(Recommended)` / `（推荐）` or are
///   immediately preceded by a single question explicitly asking the user to pick an option.
pub fn parse_interactive_choices(text: &str) -> Option<InteractiveChoicePrompt> {
    let lines: Vec<&str> = text.lines().collect();
    if lines.len() < 2 {
        return None;
    }

    let mut end = lines.len();
    while end > 0 && lines[end - 1].trim().is_empty() {
        end -= 1;
    }
    if end < 2 {
        return None;
    }

    let mut blocks: Vec<RawChoiceBlock> = Vec::new();
    let mut i = 0;
    while i < end {
        let trimmed = lines[i].trim();
        if let Some((1, first_rest, first_style)) = parse_choice_line(trimmed) {
            let start_line = i;
            let mut options: Vec<ChoiceOption> = Vec::new();
            let mut has_bullet_bracket = first_style == ChoiceMarkerStyle::BulletBracket;
            let mut has_recommended = false;
            let mut cur_num: usize = 1;
            let mut cur_text = first_rest.to_owned();
            let mut cont_lines = 0usize;
            let mut last_opt_line = i;
            i += 1;

            while i < end {
                let t = lines[i].trim();
                if t.is_empty() {
                    let mut look = i + 1;
                    while look < end && lines[look].trim().is_empty() {
                        look += 1;
                    }
                    if look < end
                        && let Some((next_num, _, _)) = parse_choice_line(lines[look].trim())
                        && next_num == cur_num + 1
                    {
                        i = look;
                        continue;
                    }
                    break;
                }

                if let Some((num, rest, style)) = parse_choice_line(t) {
                    if num == cur_num + 1 && options.len() < 8 {
                        let (label, rec) = strip_recommended_tag(&cur_text);
                        if label.is_empty() {
                            options.clear();
                            break;
                        }
                        has_recommended |= rec;
                        options.push(ChoiceOption {
                            number: cur_num,
                            label,
                            recommended: rec,
                        });
                        has_bullet_bracket |= style == ChoiceMarkerStyle::BulletBracket;
                        cur_num = num;
                        cur_text = rest.to_owned();
                        cont_lines = 0;
                        last_opt_line = i;
                        i += 1;
                        continue;
                    }
                    break;
                }

                let next_starts_new_block = (i + 1..end)
                    .find(|&k| !lines[k].trim().is_empty())
                    .and_then(|k| parse_choice_line(lines[k].trim()))
                    .is_some_and(|(n, _, _)| n == 1);
                if cont_lines < 2
                    && !t.ends_with('?')
                    && !t.ends_with('？')
                    && !is_choice_footer_instruction(t)
                    && !next_starts_new_block
                {
                    cur_text.push(' ');
                    cur_text.push_str(t);
                    cont_lines += 1;
                    last_opt_line = i;
                    i += 1;
                    continue;
                }
                break;
            }

            let (label, rec) = strip_recommended_tag(&cur_text);
            if !label.is_empty() {
                has_recommended |= rec;
                options.push(ChoiceOption {
                    number: cur_num,
                    label,
                    recommended: rec,
                });
            }

            if options.len() >= 2 && options.len() <= 8 {
                blocks.push(RawChoiceBlock {
                    start_line,
                    end_line: last_opt_line + 1,
                    options,
                    has_bullet_bracket,
                    has_recommended,
                });
                i = last_opt_line + 1;
                continue;
            }
        }
        i += 1;
    }

    let last_end = blocks.last()?.end_line;
    if last_end < end {
        return None;
    }

    let mut preamble = String::new();
    let mut questions = Vec::with_capacity(blocks.len());
    let mut prev_end = 0usize;

    for (idx, block) in blocks.into_iter().enumerate() {
        let header_slice = &lines[prev_end..block.start_line];
        let (block_preamble, prompt) = if idx == 0 {
            split_preamble_and_question(header_slice)
        } else {
            (String::new(), header_slice.join("\n").trim().to_owned())
        };
        if idx == 0 {
            preamble = block_preamble;
        }
        if prompt.is_empty() {
            return None;
        }

        if !block.has_bullet_bracket {
            // Plain `1. ...` lists and bare `[1] ...` citations/footnotes must pass strict
            // report/reference rejection and explicit choice cue verification.
            if prompt.trim_start().starts_with('#')
                || looks_like_report_list(&block.options, block.has_recommended)
            {
                return None;
            }
            if !block.has_recommended && !prompt_explicitly_asks_choice(&prompt) {
                return None;
            }
        }

        questions.push(ChoiceQuestion {
            prompt,
            options: block.options,
        });
        prev_end = block.end_line;
    }

    if questions.is_empty() {
        return None;
    }

    Some(InteractiveChoicePrompt {
        preamble,
        questions,
    })
}

fn looks_like_report_list(options: &[ChoiceOption], has_recommended: bool) -> bool {
    options.iter().any(|opt| {
        let label = opt.label.trim();
        if label.contains("](file://")
            || label.contains("](http://")
            || label.contains("](https://")
            || label.contains("```")
            || label.starts_with('#')
        {
            return true;
        }
        if !has_recommended {
            // Long multi-sentence explanations or bold report headings like `**主要改动**：...`
            // are prose reports, not clickable option pills.
            if label.chars().count() > 160 {
                return true;
            }
            if label.starts_with("**")
                && (label.contains("**：") || label.contains("**:"))
            {
                return true;
            }
        }
        false
    })
}

/// Checks ONLY the immediate question line right above a plain numbered list (never an earlier
/// preamble paragraph) for an explicit choice request.
fn prompt_explicitly_asks_choice(prompt: &str) -> bool {
    let trimmed = prompt.trim();
    if trimmed.lines().count() > 3 || trimmed.chars().count() > 200 {
        return false;
    }
    let asks_question = trimmed.ends_with('？') || trimmed.ends_with('?');
    let lower = trimmed.to_ascii_lowercase();
    let has_choice_cue = trimmed.contains("请选择")
        || trimmed.contains("请确认")
        || trimmed.contains("选哪")
        || trimmed.contains("哪种")
        || trimmed.contains("哪一种")
        || trimmed.contains("哪一个")
        || trimmed.contains("哪个")
        || trimmed.contains("倾向")
        || trimmed.contains("偏好")
        || trimmed.contains("选 Other")
        || trimmed.contains("还是")
        || lower.contains("which ")
        || lower.contains("prefer")
        || lower.contains("choose")
        || lower.contains("select one");
    asks_question && has_choice_cue
}

fn split_preamble_and_question(lines: &[&str]) -> (String, String) {
    let mut end = lines.len();
    while end > 0 && lines[end - 1].trim().is_empty() {
        end -= 1;
    }
    if end == 0 {
        return (String::new(), String::new());
    }
    let mut q_start = end;
    while q_start > 0 && !lines[q_start - 1].trim().is_empty() {
        q_start -= 1;
    }
    let prompt = lines[q_start..end].join("\n").trim().to_owned();
    let preamble = lines[..q_start].join("\n").trim().to_owned();
    (preamble, prompt)
}

fn is_choice_footer_instruction(trimmed: &str) -> bool {
    let lower = trimmed.to_ascii_lowercase();
    trimmed.starts_with("请回复")
        || trimmed.starts_with("回复编号")
        || trimmed.starts_with("请输入编号")
        || trimmed.starts_with("请直接回复")
        || lower.starts_with("reply with ")
        || lower.starts_with("respond with ")
}

fn parse_choice_line(trimmed: &str) -> Option<(usize, &str, ChoiceMarkerStyle)> {
    let (has_bullet, s) = if let Some(rest) = trimmed
        .strip_prefix("- ")
        .or_else(|| trimmed.strip_prefix("* "))
        .or_else(|| trimmed.strip_prefix("• "))
    {
        (true, rest.trim_start())
    } else {
        (false, trimmed)
    };

    // Bracket style: `- [1] ...` or `[1] ...` (must have whitespace after `]` so Markdown
    // reference links `[1]: https://...` and inline links `[1](url)` are never misparsed).
    if let Some(after_open) = s.strip_prefix('[')
        && let Some((num_str, rest)) = after_open.split_once(']')
        && let Ok(num) = num_str.trim().parse::<usize>()
        && rest.starts_with(char::is_whitespace)
    {
        let body = rest.trim();
        if !body.is_empty() {
            let style = if has_bullet {
                ChoiceMarkerStyle::BulletBracket
            } else {
                ChoiceMarkerStyle::BareBracket
            };
            return Some((num, body, style));
        }
    }

    // Plain numbered style: `1. ...` or `1) ...`
    let digit_len = s.bytes().take_while(u8::is_ascii_digit).count();
    if digit_len > 0 && digit_len <= 2 {
        let num = s[..digit_len].parse::<usize>().ok()?;
        let rest = &s[digit_len..];
        if let Some(body) = rest.strip_prefix(". ").or_else(|| rest.strip_prefix(") ")) {
            let body = body.trim();
            if !body.is_empty() {
                return Some((num, body, ChoiceMarkerStyle::PlainNumber));
            }
        }
    }

    None
}

fn strip_recommended_tag(raw: &str) -> (String, bool) {
    let trimmed = raw.trim();
    for prefix in ["(Recommended)", "（Recommended）", "(推荐)", "（推荐）"] {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            return (rest.trim().to_owned(), true);
        }
    }
    for suffix in ["(Recommended)", "（Recommended）", "(推荐)", "（推荐）"] {
        if let Some(rest) = trimmed.strip_suffix(suffix) {
            return (rest.trim().to_owned(), true);
        }
    }
    (trimmed.to_owned(), false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_agy_multi_question_ask_question_output() {
        let msg = "\
MCP 与 Skill 的底层配置方式你更倾向哪种?

- [1] (Recommended) 读写各 Agent 原生配置 + 一键双端同步
- [2] 仅管理当前选中的单个 Agent 原生配置
- [3] 由 AIO 独立托管配置

第一期希望包含哪些核心能力与入口?

- [1] (Recommended) 设置页新增独立「MCP 与 Skills」模块
- [2] (Recommended) MCP 支持可视化表单
- [3] (Recommended) Skill 支持列表管理
- [4] 在对话输入框里支持快捷引用";

        let parsed = parse_interactive_choices(msg).expect("must parse ask_question");
        assert_eq!(parsed.questions.len(), 2);
        assert_eq!(parsed.questions[0].options.len(), 3);
        assert_eq!(parsed.questions[1].options.len(), 4);
        assert!(parsed.questions[0].options[0].recommended);
        assert!(parsed.questions[1].options[2].recommended);
        assert!(!parsed.questions[1].options[3].recommended);
    }

    #[test]
    fn rejects_ordinary_numbered_reports_even_when_preamble_contains_question_or_wish() {
        let report_with_wish = "\
你希望的优化已经完成，改动说明如下：

1. 修复了代理表单对齐问题
2. 精简了设置项说明文案";
        assert!(parse_interactive_choices(report_with_wish).is_none());

        let report_with_preamble_question = "\
为什么刚才失败了？因为环境变量没有透传。

### 已完成的修复

1. **环境变量注入**：新增 EnvOverlay 透传 WSLENV
2. **单测验证**：通过全部工作区测试";
        assert!(parse_interactive_choices(report_with_preamble_question).is_none());

        let report_with_links = "\
你更喜欢哪个入口？以下是相关文件：

1. [agents.rs](file:///home/demo/agents.rs)
2. [ui.rs](file:///home/demo/ui.rs)";
        assert!(parse_interactive_choices(report_with_links).is_none());
    }

    #[test]
    fn parses_explicit_manual_choice_question() {
        let manual = "你更倾向哪种方案？\n1. 方案 A（推荐）\n2. 方案 B";
        let parsed = parse_interactive_choices(manual).expect("explicit choice");
        assert_eq!(parsed.questions.len(), 1);
        assert!(parsed.questions[0].options[0].recommended);
    }

    #[test]
    fn rejects_markdown_reference_links_inline_links_and_citations() {
        let ref_links = "详见参考链接：\n\n[1]: https://example.com/a\n[2]: https://example.com/b";
        assert!(parse_interactive_choices(ref_links).is_none());

        let inline_links = "相关文档：\n\n[1](https://example.com/a)\n[2](https://example.com/b)";
        assert!(parse_interactive_choices(inline_links).is_none());

        let citations = "参考文献：\n[1] RFC 9110 HTTP Semantics\n[2] RFC 9113 HTTP/2";
        assert!(parse_interactive_choices(citations).is_none());
    }
}
