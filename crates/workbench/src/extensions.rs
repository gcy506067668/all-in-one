//! Native MCP server & Skill (`SKILL.md`) configuration management for Agy and Codex
//! across Local and WSL execution environments, supporting both Global and Project scopes
//! plus one-click dual-Agent synchronization.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use aio_agent::AgentKind;
use aio_platform::ExecutionEnv;
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Map as JsonMap, Value as JsonValue};

/// Where MCP / Skill configurations are read from and written to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExtensionScope {
    /// Machine/environment user home (`~/.gemini/config`, `~/.codex`).
    Global,
    /// Specific project workspace root (`.gemini` / `.agents` / `.codex`).
    Project {
        project_id: String,
        project_name: String,
        root_path: String,
    },
}

impl ExtensionScope {
    pub fn label(&self) -> String {
        match self {
            Self::Global => "全局配置".to_owned(),
            Self::Project { project_name, .. } => format!("项目 · {project_name}"),
        }
    }
}

/// Transport definition for an MCP server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum McpTransport {
    Stdio {
        command: String,
        args: Vec<String>,
        env: BTreeMap<String, String>,
    },
    Http {
        url: String,
        headers: BTreeMap<String, String>,
    },
}

impl McpTransport {
    pub fn kind_label(&self) -> &'static str {
        match self {
            Self::Stdio { .. } => "stdio",
            Self::Http { .. } => "HTTP",
        }
    }

    /// Safe one-line summary for list rows (never exposes env values or header secrets).
    pub fn safe_summary(&self) -> String {
        match self {
            Self::Stdio { command, args, env } => {
                let mut base = command.clone();
                if !args.is_empty() {
                    base.push(' ');
                    base.push_str(&args.join(" "));
                }
                if !env.is_empty() {
                    base.push_str(&format!(" · {} 个环境变量", env.len()));
                }
                base
            }
            Self::Http { url, headers } => {
                let sanitized = sanitize_url_for_display(url);
                if headers.is_empty() {
                    sanitized
                } else {
                    format!("{sanitized} · {} 个请求头", headers.len())
                }
            }
        }
    }
}

fn sanitize_url_for_display(url: &str) -> String {
    match url::Url::parse(url) {
        Ok(mut parsed) => {
            if parsed.query().is_some() {
                parsed.set_query(None);
            }
            if !parsed.username().is_empty() || parsed.password().is_some() {
                let _ = parsed.set_username("");
                let _ = parsed.set_password(None);
            }
            parsed.to_string()
        }
        Err(_) => url.to_owned(),
    }
}

/// Discovered MCP server record merged across enabled target agents in a scope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpServerEntry {
    pub name: String,
    pub transport: McpTransport,
    pub enabled: bool,
    pub agents: Vec<AgentKind>,
    pub source_paths: Vec<String>,
}

/// Editable draft submitted when adding or updating an MCP server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpServerDraft {
    /// Original server name when renaming/editing an existing entry.
    pub original_name: Option<String>,
    pub name: String,
    pub transport: McpTransport,
    pub enabled: bool,
    pub targets: Vec<AgentKind>,
}

/// Discovered Skill (`SKILL.md`) record merged across Agy and Codex in a scope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillEntry {
    pub slug: String,
    pub name: String,
    pub description: String,
    pub body: String,
    pub agents: Vec<AgentKind>,
    pub source_paths: Vec<String>,
    /// Number of accompanying helper files (`scripts/`, `references/`, etc.) alongside `SKILL.md`.
    pub extra_files: usize,
}

/// Editable draft submitted when creating or updating a Skill.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillDraft {
    pub original_slug: Option<String>,
    pub slug: String,
    pub name: String,
    pub description: String,
    pub body: String,
    pub targets: Vec<AgentKind>,
}

/// Snapshot of all MCP servers & Skills discovered for a given `(ExecutionEnv, ExtensionScope)`.
#[derive(Debug, Clone, Default)]
pub struct ExtensionsSnapshot {
    pub mcp_servers: Vec<McpServerEntry>,
    pub skills: Vec<SkillEntry>,
    pub warnings: Vec<String>,
}

// ---------------------------------------------------------------------------
// Path Resolution
// ---------------------------------------------------------------------------

fn join_env_path(base: &str, rel: &str) -> String {
    let trimmed = base.trim_end_matches(['/', '\\']);
    if trimmed.contains('\\') && !trimmed.contains('/') {
        format!("{trimmed}\\{}", rel.replace('/', "\\"))
    } else {
        format!("{trimmed}/{rel}")
    }
}

fn agy_mcp_read_paths(home: &str, scope: &ExtensionScope) -> Vec<String> {
    match scope {
        ExtensionScope::Global => vec![join_env_path(home, ".gemini/config/mcp_config.json")],
        ExtensionScope::Project { root_path, .. } => vec![
            join_env_path(root_path, ".gemini/mcp_config.json"),
            join_env_path(root_path, ".mcp.json"),
        ],
    }
}

fn agy_mcp_write_path(home: &str, scope: &ExtensionScope) -> String {
    match scope {
        ExtensionScope::Global => join_env_path(home, ".gemini/config/mcp_config.json"),
        ExtensionScope::Project { root_path, .. } => {
            join_env_path(root_path, ".gemini/mcp_config.json")
        }
    }
}

fn codex_config_path(home: &str, scope: &ExtensionScope) -> String {
    match scope {
        ExtensionScope::Global => join_env_path(home, ".codex/config.toml"),
        ExtensionScope::Project { root_path, .. } => join_env_path(root_path, ".codex/config.toml"),
    }
}

fn skill_root_for(kind: AgentKind, home: &str, scope: &ExtensionScope) -> String {
    match (kind, scope) {
        (AgentKind::Agy, ExtensionScope::Global) => join_env_path(home, ".gemini/config/skills"),
        (AgentKind::Agy, ExtensionScope::Project { root_path, .. }) => {
            join_env_path(root_path, ".agents/skills")
        }
        (AgentKind::Codex, ExtensionScope::Global) => join_env_path(home, ".codex/skills"),
        (AgentKind::Codex, ExtensionScope::Project { root_path, .. }) => {
            join_env_path(root_path, ".codex/skills")
        }
    }
}

// ---------------------------------------------------------------------------
// Validation
// ---------------------------------------------------------------------------

pub fn validate_mcp_name(raw: &str) -> Result<String> {
    let name = raw.trim();
    ensure!(!name.is_empty(), "MCP 名称不能为空");
    ensure!(
        name.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')),
        "MCP 名称仅支持字母、数字、-、_ 和 ."
    );
    Ok(name.to_owned())
}

pub fn validate_skill_slug(raw: &str) -> Result<String> {
    let slug = raw.trim();
    ensure!(!slug.is_empty(), "Skill 目录标识不能为空");
    ensure!(
        slug != "."
            && slug != ".."
            && slug
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_')),
        "Skill 目录标识仅支持字母、数字、- 和 _"
    );
    Ok(slug.to_owned())
}

pub fn validate_mcp_draft(draft: &McpServerDraft) -> Result<()> {
    validate_mcp_name(&draft.name)?;
    ensure!(!draft.targets.is_empty(), "请至少选择一个生效智能体");
    match &draft.transport {
        McpTransport::Stdio { command, .. } => {
            ensure!(!command.trim().is_empty(), "Stdio 启动命令不能为空");
        }
        McpTransport::Http { url, .. } => {
            let trimmed = url.trim();
            ensure!(
                trimmed.starts_with("http://") || trimmed.starts_with("https://"),
                "HTTP MCP 地址须以 http:// 或 https:// 开头"
            );
        }
    }
    Ok(())
}

pub fn validate_skill_draft(draft: &SkillDraft) -> Result<()> {
    validate_skill_slug(&draft.slug)?;
    ensure!(!draft.name.trim().is_empty(), "Skill 名称不能为空");
    ensure!(!draft.description.trim().is_empty(), "触发描述不能为空");
    ensure!(!draft.targets.is_empty(), "请至少选择一个生效智能体");
    Ok(())
}

/// Parses `KEY=VALUE` lines (for stdio env vars). Ignores blank lines and `#` comments.
pub fn parse_env_lines(raw: &str) -> Result<BTreeMap<String, String>> {
    let mut map = BTreeMap::new();
    for (idx, line) in raw.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some((k, v)) = trimmed.split_once('=') else {
            bail!("第 {} 行环境变量格式错误，请使用 KEY=VALUE", idx + 1);
        };
        let key = k.trim();
        ensure!(
            !key.is_empty() && !key.contains(char::is_whitespace),
            "第 {} 行环境变量名无效",
            idx + 1
        );
        map.insert(key.to_owned(), v.trim().to_owned());
    }
    Ok(map)
}

/// Formats `BTreeMap<String, String>` back into `KEY=VALUE` lines.
pub fn format_env_lines(map: &BTreeMap<String, String>) -> String {
    map.iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Parses `Key: Value` lines (for HTTP headers). Ignores blank lines and `#` comments.
pub fn parse_header_lines(raw: &str) -> Result<BTreeMap<String, String>> {
    let mut map = BTreeMap::new();
    for (idx, line) in raw.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some((k, v)) = trimmed.split_once(':') else {
            bail!("第 {} 行请求头格式错误，请使用 Key: Value", idx + 1);
        };
        let key = k.trim();
        ensure!(
            !key.is_empty() && !key.contains(char::is_whitespace),
            "第 {} 行请求头名称无效",
            idx + 1
        );
        map.insert(key.to_owned(), v.trim().to_owned());
    }
    Ok(map)
}

/// Formats HTTP headers back into `Key: Value` lines.
pub fn format_header_lines(map: &BTreeMap<String, String>) -> String {
    map.iter()
        .map(|(k, v)| format!("{k}: {v}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Splits CLI arguments respecting basic single/double quotes and newlines.
pub fn parse_args_text(raw: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    for ch in raw.chars() {
        match (quote, ch) {
            (Some(q), c) if c == q => {
                quote = None;
            }
            (Some(_), c) => {
                current.push(c);
            }
            (None, '"' | '\'') => {
                quote = Some(ch);
            }
            (None, c) if c.is_whitespace() => {
                if !current.is_empty() {
                    args.push(std::mem::take(&mut current));
                }
            }
            (None, c) => {
                current.push(c);
            }
        }
    }
    if !current.is_empty() {
        args.push(current);
    }
    args
}

pub fn format_args_text(args: &[String]) -> String {
    args.iter()
        .map(|arg| {
            if arg.contains(char::is_whitespace) {
                format!("\"{}\"", arg.replace('"', "\\\""))
            } else {
                arg.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

// ---------------------------------------------------------------------------
// JSON Snippet Importer (MCP)
// ---------------------------------------------------------------------------

/// Parses a pasted JSON snippet (`{"mcpServers": { ... }}` or bare `{"name": { ... }}`) into
/// [`McpServerDraft`] entries ready to be saved to `targets`.
pub fn parse_mcp_json_snippet(raw: &str, targets: Vec<AgentKind>) -> Result<Vec<McpServerDraft>> {
    ensure!(!targets.is_empty(), "请至少选择一个生效智能体");
    let value: JsonValue =
        serde_json::from_str(raw.trim()).context("JSON 解析失败，请检查括号与引号格式")?;
    let servers_obj = value
        .get("mcpServers")
        .and_then(JsonValue::as_object)
        .or_else(|| value.as_object())
        .context("请提供包含 mcpServers 对象的 JSON 配置")?;

    let mut out = Vec::new();
    for (name, spec) in servers_obj {
        let Some(obj) = spec.as_object() else {
            continue;
        };
        let clean_name = validate_mcp_name(name)?;
        let (transport, enabled) = parse_agy_mcp_spec(obj)
            .with_context(|| format!("服务 `{clean_name}` 缺少 command 或 url 字段"))?;
        out.push(McpServerDraft {
            original_name: None,
            name: clean_name,
            transport,
            enabled,
            targets: targets.clone(),
        });
    }
    ensure!(!out.is_empty(), "未在 JSON 中找到有效的 MCP 服务定义");
    Ok(out)
}

// ---------------------------------------------------------------------------
// SKILL.md Frontmatter Parser & Formatter
// ---------------------------------------------------------------------------

/// Parses a `SKILL.md` file with YAML frontmatter (`name` + `description`) and Markdown body.
pub fn parse_skill_markdown(raw: &str, fallback_slug: &str) -> (String, String, String) {
    let normalized = raw.replace("\r\n", "\n");
    let trimmed_start = normalized.trim_start_matches('\u{feff}');
    let Some(rest) = trimmed_start
        .strip_prefix("---\n")
        .or_else(|| trimmed_start.strip_prefix("--- "))
    else {
        return (
            fallback_slug.to_owned(),
            String::new(),
            trimmed_start.trim().to_owned(),
        );
    };

    let mut fm_lines = Vec::new();
    let mut body_offset = None;
    let mut cursor = 0;
    for segment in rest.split_inclusive('\n') {
        let line = segment.trim_end_matches('\n');
        cursor += segment.len();
        if line.trim() == "---" {
            body_offset = Some(cursor);
            break;
        }
        fm_lines.push(line);
    }

    let Some(body_idx) = body_offset else {
        return (
            fallback_slug.to_owned(),
            String::new(),
            trimmed_start.trim().to_owned(),
        );
    };

    let mut name: Option<String> = None;
    let mut description: Option<String> = None;
    let mut idx = 0;
    while idx < fm_lines.len() {
        let line = fm_lines[idx];
        if let Some((key, val)) = line.split_once(':') {
            let key = key.trim();
            let val = val.trim();
            if matches!(key, "name" | "description") {
                let parsed = if matches!(val, ">" | ">-" | "|" | "|-") {
                    let mut block = Vec::new();
                    idx += 1;
                    while idx < fm_lines.len() {
                        let next = fm_lines[idx];
                        if next.starts_with(' ') || next.starts_with('\t') || next.trim().is_empty()
                        {
                            block.push(next.trim());
                            idx += 1;
                        } else {
                            break;
                        }
                    }
                    if val.starts_with('>') {
                        block
                            .into_iter()
                            .filter(|s| !s.is_empty())
                            .collect::<Vec<_>>()
                            .join(" ")
                    } else {
                        block.join("\n").trim().to_owned()
                    }
                } else {
                    idx += 1;
                    unquote_yaml_scalar(val)
                };
                if key == "name" {
                    name = Some(parsed);
                } else {
                    description = Some(parsed);
                }
                continue;
            }
        }
        idx += 1;
    }

    let body = rest[body_idx..].trim_start_matches('\n').to_owned();
    (
        name.filter(|s| !s.is_empty())
            .unwrap_or_else(|| fallback_slug.to_owned()),
        description.unwrap_or_default(),
        body,
    )
}

fn unquote_yaml_scalar(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() >= 2
        && ((trimmed.starts_with('"') && trimmed.ends_with('"'))
            || (trimmed.starts_with('\'') && trimmed.ends_with('\'')))
    {
        trimmed[1..trimmed.len() - 1].to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Formats `name`, `description`, and Markdown `body` into a standard `SKILL.md` document.
pub fn format_skill_markdown(name: &str, description: &str, body: &str) -> String {
    let name_clean = name.trim();
    let desc_clean = description.trim();
    let mut out = String::new();
    out.push_str("---\n");
    out.push_str(&format!("name: {}\n", yaml_quote_if_needed(name_clean)));
    if desc_clean.contains('\n') {
        out.push_str("description: |-\n");
        for line in desc_clean.lines() {
            out.push_str("  ");
            out.push_str(line);
            out.push('\n');
        }
    } else {
        out.push_str(&format!(
            "description: {}\n",
            yaml_quote_if_needed(desc_clean)
        ));
    }
    out.push_str("---\n\n");
    let body_trimmed = body.trim_start_matches('\n');
    out.push_str(body_trimmed);
    if !out.ends_with('\n') {
        out.push('\n');
    }
    out
}

fn yaml_quote_if_needed(val: &str) -> String {
    let needs_quote = val.is_empty()
        || val.contains(':')
        || val.contains('#')
        || val.starts_with(['-', '?', '[', '{', '"', '\'', '&', '*', '!', '|', '>', '%', '@', '`']);
    if needs_quote {
        serde_json::to_string(val).unwrap_or_else(|_| format!("\"{val}\""))
    } else {
        val.to_owned()
    }
}

// ---------------------------------------------------------------------------
// Agy JSON & Codex TOML Read / Write Helpers
// ---------------------------------------------------------------------------

fn parse_agy_mcp_spec(obj: &JsonMap<String, JsonValue>) -> Option<(McpTransport, bool)> {
    let enabled = !obj
        .get("disabled")
        .and_then(JsonValue::as_bool)
        .unwrap_or(false)
        && obj
            .get("enabled")
            .and_then(JsonValue::as_bool)
            .unwrap_or(true);

    if let Some(cmd) = obj.get("command").and_then(JsonValue::as_str) {
        let args = obj
            .get("args")
            .and_then(JsonValue::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(JsonValue::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        let env = obj
            .get("env")
            .and_then(JsonValue::as_object)
            .map(|m| {
                m.iter()
                    .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_owned())))
                    .collect()
            })
            .unwrap_or_default();
        return Some((
            McpTransport::Stdio {
                command: cmd.to_owned(),
                args,
                env,
            },
            enabled,
        ));
    }

    let url = obj
        .get("url")
        .or_else(|| obj.get("serverUrl"))
        .and_then(JsonValue::as_str)?;
    let headers = obj
        .get("headers")
        .or_else(|| obj.get("http_headers"))
        .and_then(JsonValue::as_object)
        .map(|m| {
            m.iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_owned())))
                .collect()
        })
        .unwrap_or_default();
    Some((
        McpTransport::Http {
            url: url.to_owned(),
            headers,
        },
        enabled,
    ))
}

fn build_agy_mcp_json_value(transport: &McpTransport, enabled: bool) -> JsonValue {
    let mut obj = JsonMap::new();
    match transport {
        McpTransport::Stdio { command, args, env } => {
            obj.insert("command".into(), JsonValue::String(command.trim().to_owned()));
            if !args.is_empty() {
                obj.insert(
                    "args".into(),
                    JsonValue::Array(args.iter().cloned().map(JsonValue::String).collect()),
                );
            }
            if !env.is_empty() {
                let mut env_obj = JsonMap::new();
                for (k, v) in env {
                    env_obj.insert(k.clone(), JsonValue::String(v.clone()));
                }
                obj.insert("env".into(), JsonValue::Object(env_obj));
            }
        }
        McpTransport::Http { url, headers } => {
            obj.insert("url".into(), JsonValue::String(url.trim().to_owned()));
            if !headers.is_empty() {
                let mut hdr_obj = JsonMap::new();
                for (k, v) in headers {
                    hdr_obj.insert(k.clone(), JsonValue::String(v.clone()));
                }
                obj.insert("headers".into(), JsonValue::Object(hdr_obj));
            }
        }
    }
    if !enabled {
        obj.insert("disabled".into(), JsonValue::Bool(true));
    }
    JsonValue::Object(obj)
}

fn read_agy_mcp_file(host_path: &Path) -> Result<Vec<(String, McpTransport, bool)>> {
    if !host_path.is_file() {
        return Ok(Vec::new());
    }
    let raw = std::fs::read_to_string(host_path)
        .with_context(|| format!("读取 {} 失败", host_path.display()))?;
    if raw.trim().is_empty() {
        return Ok(Vec::new());
    }
    let value: JsonValue = serde_json::from_str(&raw)
        .with_context(|| format!("解析 {} 失败", host_path.display()))?;
    let Some(servers) = value.get("mcpServers").and_then(JsonValue::as_object) else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for (name, spec) in servers {
        if let Some(obj) = spec.as_object()
            && let Some((transport, enabled)) = parse_agy_mcp_spec(obj)
        {
            out.push((name.clone(), transport, enabled));
        }
    }
    Ok(out)
}

fn upsert_agy_mcp_file(
    host_path: &Path,
    original_name: Option<&str>,
    name: &str,
    transport: &McpTransport,
    enabled: bool,
) -> Result<()> {
    let mut root = if host_path.is_file() {
        let raw = std::fs::read_to_string(host_path)
            .with_context(|| format!("读取 {} 失败", host_path.display()))?;
        if raw.trim().is_empty() {
            JsonValue::Object(JsonMap::new())
        } else {
            serde_json::from_str::<JsonValue>(&raw)
                .with_context(|| format!("解析 {} 失败", host_path.display()))?
        }
    } else {
        JsonValue::Object(JsonMap::new())
    };
    if !root.is_object() {
        root = JsonValue::Object(JsonMap::new());
    }
    let map = root.as_object_mut().unwrap();
    if !map.get("mcpServers").is_some_and(JsonValue::is_object) {
        map.insert("mcpServers".into(), JsonValue::Object(JsonMap::new()));
    }
    let servers = map
        .get_mut("mcpServers")
        .and_then(JsonValue::as_object_mut)
        .unwrap();
    if let Some(old) = original_name
        && old != name
    {
        servers.remove(old);
    }
    servers.insert(name.to_owned(), build_agy_mcp_json_value(transport, enabled));
    if let Some(parent) = host_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let pretty = serde_json::to_string_pretty(&root)?;
    std::fs::write(host_path, format!("{pretty}\n"))
        .with_context(|| format!("写入 {} 失败", host_path.display()))
}

fn remove_agy_mcp_file(host_path: &Path, name: &str) -> Result<()> {
    if !host_path.is_file() {
        return Ok(());
    }
    let raw = std::fs::read_to_string(host_path)?;
    if raw.trim().is_empty() {
        return Ok(());
    }
    let mut root: JsonValue = serde_json::from_str(&raw)?;
    let Some(servers) = root
        .get_mut("mcpServers")
        .and_then(JsonValue::as_object_mut)
    else {
        return Ok(());
    };
    if servers.remove(name).is_some() {
        let pretty = serde_json::to_string_pretty(&root)?;
        std::fs::write(host_path, format!("{pretty}\n"))?;
    }
    Ok(())
}

fn read_codex_mcp_file(host_path: &Path) -> Result<Vec<(String, McpTransport, bool)>> {
    if !host_path.is_file() {
        return Ok(Vec::new());
    }
    let raw = std::fs::read_to_string(host_path)
        .with_context(|| format!("读取 {} 失败", host_path.display()))?;
    if raw.trim().is_empty() {
        return Ok(Vec::new());
    }
    let doc: toml_edit::DocumentMut = raw
        .parse()
        .with_context(|| format!("解析 {} 失败", host_path.display()))?;
    let Some(servers) = doc.get("mcp_servers").and_then(toml_edit::Item::as_table_like) else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for (name, item) in servers.iter() {
        let Some(tbl) = item.as_table_like() else {
            continue;
        };
        let enabled = tbl
            .get("enabled")
            .and_then(toml_edit::Item::as_bool)
            .unwrap_or(true);
        if let Some(cmd) = tbl.get("command").and_then(toml_edit::Item::as_str) {
            let args = tbl
                .get("args")
                .and_then(toml_edit::Item::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(toml_edit::Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default();
            let env = tbl
                .get("env")
                .and_then(toml_edit::Item::as_table_like)
                .map(|t| {
                    t.iter()
                        .filter_map(|(k, v)| v.as_str().map(|s| (k.to_owned(), s.to_owned())))
                        .collect()
                })
                .unwrap_or_default();
            out.push((
                name.to_owned(),
                McpTransport::Stdio {
                    command: cmd.to_owned(),
                    args,
                    env,
                },
                enabled,
            ));
        } else if let Some(url) = tbl.get("url").and_then(toml_edit::Item::as_str) {
            let headers = tbl
                .get("http_headers")
                .or_else(|| tbl.get("headers"))
                .and_then(toml_edit::Item::as_table_like)
                .map(|t| {
                    t.iter()
                        .filter_map(|(k, v)| v.as_str().map(|s| (k.to_owned(), s.to_owned())))
                        .collect()
                })
                .unwrap_or_default();
            out.push((
                name.to_owned(),
                McpTransport::Http {
                    url: url.to_owned(),
                    headers,
                },
                enabled,
            ));
        }
    }
    Ok(out)
}

fn upsert_codex_mcp_file(
    host_path: &Path,
    original_name: Option<&str>,
    name: &str,
    transport: &McpTransport,
    enabled: bool,
) -> Result<()> {
    let mut doc: toml_edit::DocumentMut = if host_path.is_file() {
        let raw = std::fs::read_to_string(host_path)
            .with_context(|| format!("读取 {} 失败", host_path.display()))?;
        if raw.trim().is_empty() {
            toml_edit::DocumentMut::new()
        } else {
            raw.parse()
                .with_context(|| format!("解析 {} 失败", host_path.display()))?
        }
    } else {
        toml_edit::DocumentMut::new()
    };

    if !doc.contains_key("mcp_servers") || !doc["mcp_servers"].is_table() {
        let mut tbl = toml_edit::Table::new();
        tbl.set_implicit(true);
        doc["mcp_servers"] = toml_edit::Item::Table(tbl);
    }

    let servers = doc["mcp_servers"].as_table_mut().unwrap();
    if let Some(old) = original_name
        && old != name
    {
        servers.remove(old);
    }

    let mut entry = toml_edit::Table::new();
    match transport {
        McpTransport::Stdio { command, args, env } => {
            entry["command"] = toml_edit::value(command.trim());
            if !args.is_empty() {
                let mut arr = toml_edit::Array::new();
                for arg in args {
                    arr.push(arg.as_str());
                }
                entry["args"] = toml_edit::value(arr);
            }
            if !env.is_empty() {
                let mut env_tbl = toml_edit::Table::new();
                for (k, v) in env {
                    env_tbl[k.as_str()] = toml_edit::value(v.as_str());
                }
                entry["env"] = toml_edit::Item::Table(env_tbl);
            }
        }
        McpTransport::Http { url, headers } => {
            entry["url"] = toml_edit::value(url.trim());
            if !headers.is_empty() {
                let mut hdr_tbl = toml_edit::Table::new();
                for (k, v) in headers {
                    hdr_tbl[k.as_str()] = toml_edit::value(v.as_str());
                }
                entry["http_headers"] = toml_edit::Item::Table(hdr_tbl);
            }
        }
    }
    if !enabled {
        entry["enabled"] = toml_edit::value(false);
    }
    servers.insert(name, toml_edit::Item::Table(entry));

    if let Some(parent) = host_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(host_path, doc.to_string())
        .with_context(|| format!("写入 {} 失败", host_path.display()))
}

fn remove_codex_mcp_file(host_path: &Path, name: &str) -> Result<()> {
    if !host_path.is_file() {
        return Ok(());
    }
    let raw = std::fs::read_to_string(host_path)?;
    if raw.trim().is_empty() {
        return Ok(());
    }
    let mut doc: toml_edit::DocumentMut = raw.parse()?;
    if let Some(servers) = doc.get_mut("mcp_servers").and_then(toml_edit::Item::as_table_mut)
        && servers.remove(name).is_some()
    {
        std::fs::write(host_path, doc.to_string())?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Skill Directory Scan / Write / Sync / Delete
// ---------------------------------------------------------------------------

fn count_extra_files(dir: &Path) -> usize {
    let mut count = 0;
    let Ok(read_dir) = std::fs::read_dir(dir) else {
        return 0;
    };
    for entry in read_dir.flatten() {
        let path = entry.path();
        if path.file_name().and_then(|n| n.to_str()) == Some("SKILL.md") {
            continue;
        }
        if path.is_dir() {
            count += count_all_files(&path);
        } else if path.is_file() {
            count += 1;
        }
    }
    count
}

fn count_all_files(dir: &Path) -> usize {
    let mut count = 0;
    let Ok(read_dir) = std::fs::read_dir(dir) else {
        return 0;
    };
    for entry in read_dir.flatten() {
        let path = entry.path();
        if path.is_dir() {
            count += count_all_files(&path);
        } else if path.is_file() {
            count += 1;
        }
    }
    count
}

fn copy_helper_files_if_missing(src_dir: &Path, dst_dir: &Path) {
    let Ok(read_dir) = std::fs::read_dir(src_dir) else {
        return;
    };
    for entry in read_dir.flatten() {
        let src_path = entry.path();
        let Some(file_name) = src_path.file_name() else {
            continue;
        };
        if file_name == "SKILL.md" {
            continue;
        }
        let dst_path = dst_dir.join(file_name);
        if src_path.is_dir() {
            if std::fs::create_dir_all(&dst_path).is_ok() {
                copy_helper_files_if_missing(&src_path, &dst_path);
            }
        } else if src_path.is_file() && !dst_path.exists() {
            let _ = std::fs::copy(&src_path, &dst_path);
        }
    }
}

fn scan_skills_dir(
    env: &ExecutionEnv,
    env_root: &str,
) -> Vec<(String, String, String, String, String, usize)> {
    let host_root = env.to_host_path(env_root);
    let Ok(read_dir) = std::fs::read_dir(&host_root) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in read_dir.flatten() {
        let skill_dir = entry.path();
        if !skill_dir.is_dir() {
            continue;
        }
        let Some(slug) = skill_dir.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if slug.starts_with('.') {
            continue;
        }
        let skill_md = skill_dir.join("SKILL.md");
        if !skill_md.is_file() {
            continue;
        }
        let Ok(raw) = std::fs::read_to_string(&skill_md) else {
            continue;
        };
        let (name, description, body) = parse_skill_markdown(&raw, slug);
        let extra = count_extra_files(&skill_dir);
        let env_file = join_env_path(&join_env_path(env_root, slug), "SKILL.md");
        out.push((slug.to_owned(), name, description, body, env_file, extra));
    }
    out
}

// ---------------------------------------------------------------------------
// Public Async Service Operations
// ---------------------------------------------------------------------------

/// Scans native MCP configs and Skill directories for `env` and `scope`, merging entries
/// shared across Agy and Codex by name/slug.
pub async fn load_extensions_snapshot(
    env: &ExecutionEnv,
    scope: &ExtensionScope,
) -> Result<ExtensionsSnapshot> {
    let home = env.home_directory().await?;
    let env_cloned = env.clone();
    let scope_cloned = scope.clone();
    tokio::task::spawn_blocking(move || load_extensions_snapshot_sync(&env_cloned, &home, &scope_cloned))
        .await
        .map_err(anyhow::Error::from)?
}

fn load_extensions_snapshot_sync(
    env: &ExecutionEnv,
    home: &str,
    scope: &ExtensionScope,
) -> Result<ExtensionsSnapshot> {
    let mut warnings = Vec::new();
    let mut mcp_map: HashMap<String, McpServerEntry> = HashMap::new();

    // 1. Agy MCP files
    for env_path in agy_mcp_read_paths(home, scope) {
        let host_path = env.to_host_path(&env_path);
        match read_agy_mcp_file(&host_path) {
            Ok(list) => {
                for (name, transport, enabled) in list {
                    let entry = mcp_map.entry(name.clone()).or_insert_with(|| McpServerEntry {
                        name,
                        transport,
                        enabled,
                        agents: Vec::new(),
                        source_paths: Vec::new(),
                    });
                    if !entry.agents.contains(&AgentKind::Agy) {
                        entry.agents.push(AgentKind::Agy);
                    }
                    if !entry.source_paths.contains(&env_path) {
                        entry.source_paths.push(env_path.clone());
                    }
                }
            }
            Err(err) => warnings.push(format!("Agy MCP ({env_path}): {err}")),
        }
    }

    // 2. Codex MCP config.toml
    let codex_path = codex_config_path(home, scope);
    match read_codex_mcp_file(&env.to_host_path(&codex_path)) {
        Ok(list) => {
            for (name, transport, enabled) in list {
                let entry = mcp_map.entry(name.clone()).or_insert_with(|| McpServerEntry {
                    name,
                    transport,
                    enabled,
                    agents: Vec::new(),
                    source_paths: Vec::new(),
                });
                if !entry.agents.contains(&AgentKind::Codex) {
                    entry.agents.push(AgentKind::Codex);
                }
                if !entry.source_paths.contains(&codex_path) {
                    entry.source_paths.push(codex_path.clone());
                }
                // Treat entry as enabled if enabled in any configured agent.
                entry.enabled = entry.enabled || enabled;
            }
        }
        Err(err) => warnings.push(format!("Codex MCP ({codex_path}): {err}")),
    }

    let mut mcp_servers: Vec<McpServerEntry> = mcp_map.into_values().collect();
    mcp_servers.sort_by_key(|a| a.name.to_lowercase());

    // 3. Skills across Agy and Codex
    let mut skill_map: HashMap<String, SkillEntry> = HashMap::new();
    for kind in AgentKind::ALL {
        let root = skill_root_for(kind, home, scope);
        for (slug, name, description, body, source_path, extra_files) in scan_skills_dir(env, &root)
        {
            let entry = skill_map.entry(slug.clone()).or_insert_with(|| SkillEntry {
                slug,
                name,
                description,
                body,
                agents: Vec::new(),
                source_paths: Vec::new(),
                extra_files,
            });
            if !entry.agents.contains(&kind) {
                entry.agents.push(kind);
            }
            if !entry.source_paths.contains(&source_path) {
                entry.source_paths.push(source_path);
            }
            entry.extra_files = entry.extra_files.max(extra_files);
        }
    }
    let mut skills: Vec<SkillEntry> = skill_map.into_values().collect();
    skills.sort_by_key(|a| a.slug.to_lowercase());

    Ok(ExtensionsSnapshot {
        mcp_servers,
        skills,
        warnings,
    })
}

/// Saves (creates or updates) an MCP server across the selected target agents, removing it
/// from any agent unchecked during editing.
pub async fn save_mcp_server(
    env: &ExecutionEnv,
    scope: &ExtensionScope,
    draft: McpServerDraft,
) -> Result<()> {
    validate_mcp_draft(&draft)?;
    let home = env.home_directory().await?;
    let env_cloned = env.clone();
    let scope_cloned = scope.clone();
    tokio::task::spawn_blocking(move || save_mcp_server_sync(&env_cloned, &home, &scope_cloned, draft))
        .await
        .map_err(anyhow::Error::from)?
}

fn save_mcp_server_sync(
    env: &ExecutionEnv,
    home: &str,
    scope: &ExtensionScope,
    draft: McpServerDraft,
) -> Result<()> {
    let clean_name = validate_mcp_name(&draft.name)?;
    let agy_path = env.to_host_path(&agy_mcp_write_path(home, scope));
    let codex_path = env.to_host_path(&codex_config_path(home, scope));
    let remove_key = draft.original_name.as_deref().unwrap_or(&clean_name);

    if draft.targets.contains(&AgentKind::Agy) {
        upsert_agy_mcp_file(
            &agy_path,
            draft.original_name.as_deref(),
            &clean_name,
            &draft.transport,
            draft.enabled,
        )?;
    } else if draft.original_name.is_some() {
        for p in agy_mcp_read_paths(home, scope) {
            let _ = remove_agy_mcp_file(&env.to_host_path(&p), remove_key);
        }
    }

    if draft.targets.contains(&AgentKind::Codex) {
        upsert_codex_mcp_file(
            &codex_path,
            draft.original_name.as_deref(),
            &clean_name,
            &draft.transport,
            draft.enabled,
        )?;
    } else if draft.original_name.is_some() {
        let _ = remove_codex_mcp_file(&codex_path, remove_key);
    }

    Ok(())
}

/// Removes an MCP server from all configured agents in `scope`.
pub async fn delete_mcp_server(
    env: &ExecutionEnv,
    scope: &ExtensionScope,
    name: String,
) -> Result<()> {
    let clean_name = validate_mcp_name(&name)?;
    let home = env.home_directory().await?;
    let env_cloned = env.clone();
    let scope_cloned = scope.clone();
    tokio::task::spawn_blocking(move || {
        for p in agy_mcp_read_paths(&home, &scope_cloned) {
            remove_agy_mcp_file(&env_cloned.to_host_path(&p), &clean_name)?;
        }
        let codex_path = env_cloned.to_host_path(&codex_config_path(&home, &scope_cloned));
        remove_codex_mcp_file(&codex_path, &clean_name)?;
        Ok(())
    })
    .await
    .map_err(anyhow::Error::from)?
}

/// Saves (creates, updates, or syncs) a Skill (`SKILL.md`) across the selected target agents.
pub async fn save_skill(
    env: &ExecutionEnv,
    scope: &ExtensionScope,
    draft: SkillDraft,
) -> Result<()> {
    validate_skill_draft(&draft)?;
    let home = env.home_directory().await?;
    let env_cloned = env.clone();
    let scope_cloned = scope.clone();
    tokio::task::spawn_blocking(move || save_skill_sync(&env_cloned, &home, &scope_cloned, draft))
        .await
        .map_err(anyhow::Error::from)?
}

fn save_skill_sync(
    env: &ExecutionEnv,
    home: &str,
    scope: &ExtensionScope,
    draft: SkillDraft,
) -> Result<()> {
    let clean_slug = validate_skill_slug(&draft.slug)?;
    let rendered = format_skill_markdown(&draft.name, &draft.description, &draft.body);

    // Find an existing skill folder (if editing/syncing) so helper scripts/references travel along.
    let existing_source_dir: Option<PathBuf> = draft.original_slug.as_deref().and_then(|old_slug| {
        AgentKind::ALL.into_iter().find_map(|k| {
            let root = skill_root_for(k, home, scope);
            let dir = env.to_host_path(&join_env_path(&root, old_slug));
            dir.is_dir().then_some(dir)
        })
    });

    for kind in AgentKind::ALL {
        let root = skill_root_for(kind, home, scope);
        let target_dir = env.to_host_path(&join_env_path(&root, &clean_slug));
        if draft.targets.contains(&kind) {
            if let Some(old_slug) = draft.original_slug.as_deref()
                && old_slug != clean_slug
            {
                let old_dir = env.to_host_path(&join_env_path(&root, old_slug));
                if old_dir.is_dir() && !target_dir.exists() {
                    if let Some(parent) = target_dir.parent() {
                        std::fs::create_dir_all(parent)?;
                    }
                    let _ = std::fs::rename(&old_dir, &target_dir);
                }
            }
            std::fs::create_dir_all(&target_dir)
                .with_context(|| format!("创建 Skill 目录失败: {}", target_dir.display()))?;
            if let Some(src) = &existing_source_dir
                && src != &target_dir
            {
                copy_helper_files_if_missing(src, &target_dir);
            }
            std::fs::write(target_dir.join("SKILL.md"), &rendered)
                .with_context(|| format!("写入 SKILL.md 失败: {}", target_dir.display()))?;
        } else if let Some(old_slug) = draft.original_slug.as_deref() {
            let old_dir = env.to_host_path(&join_env_path(&root, old_slug));
            if old_dir.is_dir() {
                let _ = std::fs::remove_dir_all(&old_dir);
            }
        }
    }

    Ok(())
}

/// Deletes a Skill directory from all configured agents in `scope`.
pub async fn delete_skill(
    env: &ExecutionEnv,
    scope: &ExtensionScope,
    slug: String,
) -> Result<()> {
    let clean_slug = validate_skill_slug(&slug)?;
    let home = env.home_directory().await?;
    let env_cloned = env.clone();
    let scope_cloned = scope.clone();
    tokio::task::spawn_blocking(move || {
        for kind in AgentKind::ALL {
            let root = skill_root_for(kind, &home, &scope_cloned);
            let dir = env_cloned.to_host_path(&join_env_path(&root, &clean_slug));
            if dir.is_dir() {
                std::fs::remove_dir_all(&dir)
                    .with_context(|| format!("删除 Skill 失败: {}", dir.display()))?;
            }
        }
        Ok(())
    })
    .await
    .map_err(anyhow::Error::from)?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrips_mcp_across_agy_json_and_codex_toml_preserving_comments() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().to_string_lossy().into_owned();
        let codex_file = dir.path().join(".codex/config.toml");
        std::fs::create_dir_all(codex_file.parent().unwrap()).unwrap();
        std::fs::write(
            &codex_file,
            "# User custom comment\nmodel = \"gpt-5\"\n",
        )
        .unwrap();

        let mut env_vars = BTreeMap::new();
        env_vars.insert("API_TOKEN".into(), "secret123".into());
        let draft = McpServerDraft {
            original_name: None,
            name: "github".into(),
            transport: McpTransport::Stdio {
                command: "npx".into(),
                args: vec!["-y".into(), "@modelcontextprotocol/server-github".into()],
                env: env_vars,
            },
            enabled: true,
            targets: vec![AgentKind::Agy, AgentKind::Codex],
        };

        save_mcp_server_sync(&ExecutionEnv::Local, &home, &ExtensionScope::Global, draft)
            .unwrap();

        // Codex comment and unrelated keys stay intact.
        let codex_raw = std::fs::read_to_string(&codex_file).unwrap();
        assert!(codex_raw.contains("# User custom comment"));
        assert!(codex_raw.contains("model = \"gpt-5\""));
        assert!(codex_raw.contains("[mcp_servers.github]"));

        // Merged snapshot discovers both agents and hides secret values in safe summary.
        let snap =
            load_extensions_snapshot_sync(&ExecutionEnv::Local, &home, &ExtensionScope::Global)
                .unwrap();
        assert_eq!(snap.mcp_servers.len(), 1);
        let srv = &snap.mcp_servers[0];
        assert_eq!(srv.name, "github");
        assert_eq!(srv.agents, vec![AgentKind::Agy, AgentKind::Codex]);
        assert!(!srv.transport.safe_summary().contains("secret123"));
        assert!(srv.transport.safe_summary().contains("1 个环境变量"));
    }

    #[test]
    fn parses_mcp_json_snippet_for_stdio_and_http() {
        let snippet = r#"{
            "mcpServers": {
                "fs": { "command": "npx", "args": ["-y", "mcp-fs"], "env": { "ROOT": "/work" } },
                "docs": { "url": "https://docs.example.com/mcp", "headers": { "Authorization": "Bearer abc" } }
            }
        }"#;
        let drafts = parse_mcp_json_snippet(snippet, vec![AgentKind::Agy]).unwrap();
        assert_eq!(drafts.len(), 2);
        assert!(drafts.iter().any(|d| d.name == "fs" && d.transport.kind_label() == "stdio"));
        assert!(drafts.iter().any(|d| d.name == "docs" && d.transport.kind_label() == "HTTP"));
    }

    #[test]
    fn roundtrips_skill_frontmatter_and_dual_agent_sync() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().to_string_lossy().into_owned();

        let draft = SkillDraft {
            original_slug: None,
            slug: "release-check".into(),
            name: "release-check".into(),
            description: "发布前核对版本与测试清单".into(),
            body: "# Release Check\n\n1. Run clippy\n2. Run tests\n".into(),
            targets: vec![AgentKind::Agy, AgentKind::Codex],
        };
        save_skill_sync(&ExecutionEnv::Local, &home, &ExtensionScope::Global, draft).unwrap();

        let snap =
            load_extensions_snapshot_sync(&ExecutionEnv::Local, &home, &ExtensionScope::Global)
                .unwrap();
        assert_eq!(snap.skills.len(), 1);
        let sk = &snap.skills[0];
        assert_eq!(sk.slug, "release-check");
        assert_eq!(sk.name, "release-check");
        assert_eq!(sk.description, "发布前核对版本与测试清单");
        assert_eq!(sk.agents, vec![AgentKind::Agy, AgentKind::Codex]);

        // Multiline folded YAML description also parses cleanly.
        let multiline = "---\nname: multi\ndescription: >-\n  First line\n  second line\n---\n\nBody\n";
        let (n, d, b) = parse_skill_markdown(multiline, "fallback");
        assert_eq!(n, "multi");
        assert_eq!(d, "First line second line");
        assert_eq!(b, "Body\n");
    }
}
