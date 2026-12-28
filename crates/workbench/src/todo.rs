//! Lightweight backlog / To-Do pool domain model.
//!
//! Backed by SQLite `todo_items` and exposed both through the in-app To-Do drawer
//! and through per-session scoped MCP tools (`aio_todo_add` / `aio_todo_list` / `aio_todo_update`).

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TodoStatus {
    #[default]
    Backlog,
    InProgress,
    Done,
    Archived,
}

impl TodoStatus {
    pub const ALL: [Self; 4] = [Self::Backlog, Self::InProgress, Self::Done, Self::Archived];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Backlog => "backlog",
            Self::InProgress => "in_progress",
            Self::Done => "done",
            Self::Archived => "archived",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Backlog => "待规划",
            Self::InProgress => "进行中",
            Self::Done => "已完成",
            Self::Archived => "已搁置",
        }
    }

    pub const fn is_open(self) -> bool {
        matches!(self, Self::Backlog | Self::InProgress)
    }

    /// Toggles between open work and done on single checkbox click in the UI.
    pub const fn toggle_done(self) -> Self {
        match self {
            Self::Done => Self::Backlog,
            Self::Backlog | Self::InProgress | Self::Archived => Self::Done,
        }
    }

    pub fn parse_strict(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "backlog" => Ok(Self::Backlog),
            "in_progress" => Ok(Self::InProgress),
            "done" => Ok(Self::Done),
            "archived" => Ok(Self::Archived),
            other => bail!(
                "无效的待办状态 '{other}'，仅支持 backlog / in_progress / done / archived"
            ),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TodoPriority {
    Low,
    #[default]
    Medium,
    High,
}

impl TodoPriority {
    pub const ALL: [Self; 3] = [Self::High, Self::Medium, Self::Low];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Low => "低",
            Self::Medium => "中",
            Self::High => "高",
        }
    }

    pub const fn rank(self) -> u8 {
        match self {
            Self::High => 0,
            Self::Medium => 1,
            Self::Low => 2,
        }
    }

    pub const fn cycle_next(self) -> Self {
        match self {
            Self::Medium => Self::High,
            Self::High => Self::Low,
            Self::Low => Self::Medium,
        }
    }

    pub fn parse_strict(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "low" => Ok(Self::Low),
            "medium" => Ok(Self::Medium),
            "high" => Ok(Self::High),
            other => bail!("无效的优先级 '{other}'，仅支持 low / medium / high"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TodoItem {
    pub id: String,
    pub project_id: Option<String>,
    pub title: String,
    pub detail: String,
    pub status: TodoStatus,
    pub priority: TodoPriority,
    pub tags: Vec<String>,
    pub source_session_id: Option<String>,
    pub linked_session_id: Option<String>,
    pub related_files: Vec<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Default)]
pub struct NewTodoInput {
    pub project_id: Option<String>,
    pub title: String,
    pub detail: String,
    pub priority: TodoPriority,
    pub tags: Vec<String>,
    pub source_session_id: Option<String>,
    pub related_files: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct TodoPatch {
    pub title: Option<String>,
    pub detail: Option<String>,
    pub status: Option<TodoStatus>,
    pub priority: Option<TodoPriority>,
    pub tags: Option<Vec<String>>,
    pub project_id: Option<Option<String>>,
    pub linked_session_id: Option<Option<String>>,
    pub related_files: Option<Vec<String>>,
}

/// Normalizes tags or file lists by trimming blanks and deduplicating case-insensitively.
pub fn normalize_string_list(items: Vec<String>) -> Vec<String> {
    let mut out = Vec::new();
    for raw in items {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !out
            .iter()
            .any(|existing: &String| existing.eq_ignore_ascii_case(trimmed))
        {
            out.push(trimmed.to_owned());
        }
    }
    out
}

/// Builds a concise, structured first prompt when kicking off an implementation session
/// directly from a backlog To-Do item.
pub fn build_todo_session_prompt(item: &TodoItem) -> String {
    let mut lines = vec![format!("请协助实现以下需求池待办：{}", item.title)];
    if !item.detail.trim().is_empty() {
        lines.push(String::new());
        lines.push("背景与说明：".to_owned());
        lines.push(item.detail.trim().to_owned());
    }
    if !item.related_files.is_empty() {
        lines.push(String::new());
        lines.push("相关文件：".to_owned());
        for f in &item.related_files {
            lines.push(format!("- {f}"));
        }
    }
    lines.join("\n")
}

/// Builds a structured prompt for dispatching one or multiple To-Do items into an existing
/// or newly created Agent session.
pub fn build_todos_session_prompt(items: &[TodoItem]) -> String {
    match items {
        [] => String::new(),
        [single] => build_todo_session_prompt(single),
        many => {
            let mut lines = vec![format!(
                "请协助统一规划并实现以下 {} 项需求池待办：",
                many.len()
            )];
            for (idx, item) in many.iter().enumerate() {
                lines.push(String::new());
                lines.push(format!(
                    "### {}. [{}优先级] {}",
                    idx + 1,
                    item.priority.label(),
                    item.title
                ));
                if !item.detail.trim().is_empty() {
                    lines.push(item.detail.trim().to_owned());
                }
                if !item.related_files.is_empty() {
                    lines.push("相关文件：".to_owned());
                    for f in &item.related_files {
                        lines.push(format!("- {f}"));
                    }
                }
            }
            lines.join("\n")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closed_enums_reject_unknown_values() {
        assert_eq!(TodoStatus::parse_strict("in_progress").unwrap(), TodoStatus::InProgress);
        assert!(TodoStatus::parse_strict("todo").is_err());

        assert_eq!(TodoPriority::parse_strict("HIGH").unwrap(), TodoPriority::High);
        assert!(TodoPriority::parse_strict("p0").is_err());
    }

    #[test]
    fn normalizes_tags_and_builds_structured_prompt() {
        let tags = normalize_string_list(vec![
            " ui ".into(),
            "UI".into(),
            "".into(),
            "mcp".into(),
        ]);
        assert_eq!(tags, vec!["ui", "mcp"]);

        let item = TodoItem {
            id: "t1".into(),
            project_id: Some("p1".into()),
            title: "优化登录重试提示".into(),
            detail: "超时后需要明确展示错误码".into(),
            status: TodoStatus::Backlog,
            priority: TodoPriority::High,
            tags,
            source_session_id: None,
            linked_session_id: None,
            related_files: vec!["crates/workbench/src/installer.rs".into()],
            created_at: "2026-01-01T00:00:00Z".into(),
            updated_at: "2026-01-01T00:00:00Z".into(),
        };
        let prompt = build_todo_session_prompt(&item);
        assert!(prompt.contains("优化登录重试提示"));
        assert!(prompt.contains("超时后需要明确展示错误码"));
        assert!(prompt.contains("crates/workbench/src/installer.rs"));

        assert_eq!(build_todos_session_prompt(&[]), "");
        assert_eq!(
            build_todos_session_prompt(std::slice::from_ref(&item)),
            prompt
        );

        let second = TodoItem {
            id: "t2".into(),
            title: "支持批量导出日志".into(),
            detail: "导出为 JSONL 格式".into(),
            priority: TodoPriority::Medium,
            related_files: Vec::new(),
            ..item.clone()
        };
        let batch_prompt = build_todos_session_prompt(&[item, second]);
        assert!(batch_prompt.contains("2 项需求池待办"));
        assert!(batch_prompt.contains("### 1. [高优先级] 优化登录重试提示"));
        assert!(batch_prompt.contains("### 2. [中优先级] 支持批量导出日志"));
        assert!(batch_prompt.contains("导出为 JSONL 格式"));
    }
}
