//! Approval prompt formatter and UTF-8-safe WeChat message chunking.

use aio_agent::PermissionRequest;

/// Default per-message character budget for WeChat replies to avoid platform truncation.
pub const WECHAT_MAX_REPLY_CHARS: usize = 1600;

/// Formats a pending Agent permission request into a concise WeChat message with 1-based choices
/// and an optional monotonic approval code (`#1`, `#2`, ...) for disambiguating concurrent requests.
pub fn format_permission_prompt_with_code(
    approval_code: Option<u64>,
    session_title: &str,
    req: &PermissionRequest,
) -> String {
    let mut out = String::new();
    match approval_code {
        Some(code) => out.push_str(&format!("⚠️ 需要审批 #{code}（{session_title}）\n")),
        None => out.push_str(&format!("⚠️ 需要审批（{session_title}）\n")),
    }
    let heading = req
        .tool_call
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(req.tool_call.name.as_str());
    out.push_str(heading);
    out.push('\n');
    if let Some(raw_input) = &req.tool_call.raw_input {
        let detail = match raw_input.as_str() {
            Some(s) => s.to_owned(),
            None => raw_input.to_string(),
        };
        let trimmed = detail.trim();
        if !trimmed.is_empty() && trimmed != "{}" && trimmed != "null" {
            let preview: String = trimmed.chars().take(400).collect();
            out.push_str(&preview);
            if trimmed.chars().count() > 400 {
                out.push('…');
            }
            out.push('\n');
        }
    }
    out.push_str("\n请回复数字选择：\n");
    for (idx, opt) in req.options.iter().enumerate() {
        out.push_str(&format!("{}. {}\n", idx + 1, opt.name));
    }
    if let Some(code) = approval_code {
        out.push_str(&format!(
            "\n可直接回复「#{code} 允许」「#{code} 拒绝」或「#{code} 1」（仅 1 条待审批时可省去编号）"
        ));
    }
    out.trim_end().to_owned()
}

/// Splits long replies into WeChat-friendly chunks (by Unicode scalar count, never slicing mid-char),
/// preferring paragraph/newline boundaries when possible.
pub fn split_wechat_chunks(text: &str, max_chars: usize) -> Vec<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let limit = max_chars.max(64);
    let mut chunks = Vec::new();
    let mut remaining = trimmed;

    while !remaining.is_empty() {
        let total_chars = remaining.chars().count();
        if total_chars <= limit {
            chunks.push(remaining.to_owned());
            break;
        }

        // Find the byte offset of the `limit`-th char.
        let hard_byte = remaining
            .char_indices()
            .nth(limit)
            .map(|(idx, _)| idx)
            .unwrap_or(remaining.len());
        let window = &remaining[..hard_byte];

        // Prefer splitting at a newline in the latter half of the window to preserve formatting.
        let split_byte = window
            .rfind('\n')
            .filter(|&pos| window[..pos].chars().count() >= limit / 2)
            .unwrap_or(hard_byte);

        let part = remaining[..split_byte].trim_end();
        if !part.is_empty() {
            chunks.push(part.to_owned());
        }
        remaining = remaining[split_byte..].trim_start_matches('\n');
    }

    chunks
}

/// Masks middle characters of a WeChat iLink user ID for safe UI display.
pub fn mask_user_id(id: &str) -> String {
    let trimmed = id.trim();
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() <= 8 {
        return trimmed.to_owned();
    }
    let head: String = chars[..4].iter().collect();
    let tail: String = chars[chars.len() - 4..].iter().collect();
    format!("{head}…{tail}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use aio_agent::{PermissionOption, RpcId};

    #[test]
    fn splits_long_chinese_text_without_panicking_or_losing_content() {
        let para = "这是一段很长的中文回复内容，包含代码分析与修复步骤。\n".repeat(40);
        let chunks = split_wechat_chunks(&para, 120);
        assert!(chunks.len() > 2);
        for chunk in &chunks {
            assert!(chunk.chars().count() <= 120);
        }
    }

    #[test]
    fn formats_permission_prompt_with_numbered_options() {
        let req = PermissionRequest {
            request_id: RpcId::Number(1),
            session_id: "sess1".into(),
            tool_call: aio_agent::ToolCallState {
                tool_call_id: "tc1".into(),
                name: "commandExecution".into(),
                kind: None,
                title: Some("执行命令 git status".into()),
                status: "pending".into(),
                locations: Vec::new(),
                raw_input: Some(serde_json::json!("git status --short")),
                raw_output: None,
                diff_preview: None,
            },
            options: vec![
                PermissionOption {
                    option_id: "allow".into(),
                    name: "允许一次".into(),
                    kind: Some("allow_once".into()),
                },
                PermissionOption {
                    option_id: "reject".into(),
                    name: "拒绝".into(),
                    kind: Some("reject_once".into()),
                },
            ],
        };
        let rendered = format_permission_prompt_with_code(Some(2), "修复闪退", &req);
        assert!(rendered.contains("#2"));
        assert!(rendered.contains("1. 允许一次"));
        assert!(rendered.contains("2. 拒绝"));
        assert!(rendered.contains("git status --short"));
    }
}
