//! Native Local-First LLM Wiki Engine (Karpathy `llm-wiki` architecture, Obsidian-compatible):
//! - Plain UTF-8 Markdown files on disk (`raw/`, `wiki/`, `index.md`, `log.md`, `SCHEMA.md`)
//! - Derived in-process SQLite FTS5/BM25 + CJK fallback search index (`.aio-wiki-index.sqlite`)
//! - Bidirectional `[[wikilink]]` graph & YAML frontmatter parser
//! - Secret-Lint write gate blocking plaintext API keys / private keys / passwords from Markdown
//! - Staging-mirror sandbox + line-by-line Diff Proposal queue so AI edits never touch `wiki/`
//!   until the user reviews and accepts them.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::UNIX_EPOCH;

use anyhow::{Context, Result, bail, ensure};
use chrono::Local;
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Reserved internal project ID binding the Knowledge Base local directory (`wiki_root`)
/// to the standard Coding Agent session engine while keeping it hidden from user dev project lists.
pub const WIKI_PROJECT_ID: &str = "__aio_wiki_workspace__";

const INDEX_DB_FILE: &str = ".aio-wiki-index.sqlite";

const DEFAULT_INDEX_MD: &str = r#"# 知识库总目录（Index）

> 本文件由 AI 知识库管理员维护。每次整理收件箱（Ingest）或更新专题页后，都会同步刷新下方的一行摘要，供 AI 优先定位所需知识。

## 专题与概念（wiki/）

- 暂无条目。将零散笔记、报错日志、文档丢进左侧「收件箱 (`raw/`)」，点击右侧「整理收件箱 (Ingest)」即可由 AI 自动编译归档。
"#;

const DEFAULT_LOG_MD: &str = r#"# 知识库变更日志（Log）

> 只追加（Append-Only）时间线，记录每一次投喂整理（ingest）、知识回流（query）与体检修复（lint）。

"#;

const DEFAULT_SCHEMA_MD: &str = r#"# LLM Wiki 维护规范（SCHEMA）

你是 All-in-One 内置的 **AI 知识库管理员**。本目录遵循 Karpathy LLM Wiki 架构：人类负责投喂原始素材和提问，你负责编译、组织、建立双向链接与定期体检。

## 目录结构与权限
1. `raw/`（只读原始层）：人类投喂的原始笔记、报错日志、会话摘录与资料。**严格禁止修改、移动或删除 `raw/` 下的任何文件**。
2. `wiki/`（AI 编译维护层）：你维护的中等粒度主题 Markdown 页面（例如 `wiki/architecture/`、`wiki/runbooks/`、`wiki/concepts/`、`wiki/envs/`）。
3. `index.md`（总导航目录）：列出 `wiki/` 中所有页面的一行 TL;DR 摘要，查询时先读它定位。
4. `log.md`（追加日志）：每次完成任务后在末尾追加一条 `## [YYYY-MM-DD HH:MM] ingest|query|lint | 简述`。

## 写作与安全硬约束
- **标题 + 正文规范**：每篇 `wiki/` 页面顶部包含 YAML Frontmatter：`title`（简洁凝练的主题标题，8~24 字，不带 Markdown 标记或结尾冒号，绝不照抄对话开场白）、`type`、`tags`、`sources`（指向 `raw/...` 溯源）、`updated`；正文紧随 Frontmatter，直接从导语或 `##` 二级小节展开结构化内容。
- 页面间使用 `[[页面标题]]` 或 `[[wiki/路径|显示名]]` 建立双向链接，避免制造孤儿页。
- **零明文凭据**：严禁在任何 Markdown 中写入真实密码、Token、私钥或 API Key；需要引用系统加密凭据时统一写成 `secret://<凭据名称>`。
- **最小 Diff 原则**：更新已有页面时尽量做精准增量修改，不要无故重写无关段落。
"#;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WikiSection {
    Raw,
    Wiki,
    Meta,
}

impl WikiSection {
    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Raw => "收件箱",
            Self::Wiki => "知识 Wiki",
            Self::Meta => "系统索引",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WikiLinkRef {
    pub rel_path: String,
    pub title: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WikiDocumentSummary {
    pub rel_path: String,
    pub title: String,
    pub section: WikiSection,
    pub folder: String,
    pub tags: Vec<String>,
    pub summary: String,
    pub updated_at: String,
    pub outgoing_links: Vec<String>,
    pub backlinks_count: usize,
    pub byte_len: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WikiDocument {
    pub summary: WikiDocumentSummary,
    pub content: String,
    pub sources: Vec<String>,
    pub backlinks: Vec<WikiLinkRef>,
    pub resolved_outgoing: Vec<WikiLinkRef>,
    pub secret_refs: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WikiSearchHit {
    pub rel_path: String,
    pub title: String,
    pub section: WikiSection,
    pub snippet: String,
    pub score: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WikiChangeKind {
    Create,
    Modify,
    Delete,
}

impl WikiChangeKind {
    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Create => "新增",
            Self::Modify => "修改",
            Self::Delete => "删除",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiffLineKind {
    Context,
    Added,
    Removed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WikiDiffLine {
    pub kind: DiffLineKind,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WikiChangeProposal {
    pub id: String,
    pub rel_path: String,
    pub kind: WikiChangeKind,
    pub old_content: String,
    pub new_content: String,
    pub added_lines: usize,
    pub removed_lines: usize,
    pub diff_lines: Vec<WikiDiffLine>,
    pub secret_warnings: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WikiAiTaskKind {
    Ingest,
    Query,
    Lint,
    Custom,
}

impl WikiAiTaskKind {
    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Ingest => "整理收件箱",
            Self::Query => "知识库问答",
            Self::Lint => "知识库体检",
            Self::Custom => "自定义指令",
        }
    }

    pub fn log_verb(self) -> &'static str {
        match self {
            Self::Ingest => "ingest",
            Self::Query => "query",
            Self::Lint => "lint",
            Self::Custom => "edit",
        }
    }
}

#[derive(Debug, Clone)]
pub enum WikiAiStreamEvent {
    Status(String),
    Delta(String),
    ToolActivity(String),
    Completed {
        answer: String,
        proposals: Vec<WikiChangeProposal>,
        staging_dir: PathBuf,
    },
    Failed(String),
}

#[derive(Debug, Clone, Default)]
pub struct ParsedFrontmatter {
    pub title: Option<String>,
    pub tags: Vec<String>,
    pub summary: Option<String>,
    pub sources: Vec<String>,
    pub updated: Option<String>,
}

/// Ensures the LLM Wiki folder structure (`raw/`, `wiki/`, `index.md`, `log.md`, `SCHEMA.md`)
/// exists cleanly without overwriting any existing user files.
pub fn ensure_wiki_layout(root: &Path) -> Result<()> {
    fs::create_dir_all(root.join("raw"))
        .with_context(|| format!("创建 raw/ 目录失败: {}", root.display()))?;
    fs::create_dir_all(root.join("wiki"))
        .with_context(|| format!("创建 wiki/ 目录失败: {}", root.display()))?;
    let index_path = root.join("index.md");
    if !index_path.exists() {
        fs::write(&index_path, DEFAULT_INDEX_MD)?;
    }
    let log_path = root.join("log.md");
    if !log_path.exists() {
        fs::write(&log_path, DEFAULT_LOG_MD)?;
    }
    let schema_path = root.join("SCHEMA.md");
    if !schema_path.exists() {
        fs::write(&schema_path, DEFAULT_SCHEMA_MD)?;
    }
    Ok(())
}

/// Normalizes and validates a relative path inside the wiki root, rejecting path traversal.
pub fn normalize_wiki_rel_path(raw: &str) -> Result<String> {
    let trimmed = raw.trim().replace('\\', "/");
    ensure!(!trimmed.is_empty(), "文档路径不能为空");
    let path = Path::new(&trimmed);
    let mut parts = Vec::new();
    for comp in path.components() {
        match comp {
            Component::Normal(seg) => {
                let s = seg.to_string_lossy();
                ensure!(!s.is_empty() && !s.contains('\0'), "文档路径包含非法字符");
                parts.push(s.into_owned());
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                bail!("禁止越界路径: {raw}");
            }
        }
    }
    ensure!(!parts.is_empty(), "文档路径不能为空");
    Ok(parts.join("/"))
}

pub fn classify_section(rel_path: &str) -> WikiSection {
    if rel_path == "index.md" || rel_path == "log.md" || rel_path == "SCHEMA.md" {
        WikiSection::Meta
    } else if rel_path.starts_with("raw/") {
        WikiSection::Raw
    } else {
        WikiSection::Wiki
    }
}

/// Lists all Markdown documents in the wiki root, refreshes the derived FTS5 index, and
/// computes bidirectional backlink counts.
pub fn list_wiki_documents(root: &Path) -> Result<Vec<WikiDocumentSummary>> {
    ensure_wiki_layout(root)?;
    let files = collect_markdown_files(root)?;
    let mut raw_entries: Vec<(String, String, u64, usize)> = Vec::with_capacity(files.len());
    for (rel_path, abs_path) in files {
        let Ok(content) = fs::read_to_string(&abs_path) else {
            continue;
        };
        let meta = fs::metadata(&abs_path).ok();
        let mtime = meta
            .as_ref()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_secs());
        let len = content.len();
        raw_entries.push((rel_path, content, mtime, len));
    }

    let mut summaries = Vec::with_capacity(raw_entries.len());
    let mut index_rows: Vec<(String, String, String, String, u64, usize)> =
        Vec::with_capacity(raw_entries.len());

    for (rel_path, content, mtime, byte_len) in &raw_entries {
        let fm = parse_frontmatter(content);
        let title = fm
            .title
            .clone()
            .or_else(|| first_h1_heading(content))
            .unwrap_or_else(|| file_stem_title(rel_path));
        let summary = fm
            .summary
            .clone()
            .unwrap_or_else(|| first_body_preview(content, 110));
        let section = classify_section(rel_path);
        let folder = rel_path
            .rsplit_once('/')
            .map(|(dir, _)| dir.to_owned())
            .unwrap_or_default();
        let updated_at = fm
            .updated
            .clone()
            .unwrap_or_else(|| format_unix_date(*mtime));
        let outgoing_links = extract_wikilinks(content);
        let tags_joined = fm.tags.join(" ");

        index_rows.push((
            rel_path.clone(),
            title.clone(),
            tags_joined,
            content.clone(),
            *mtime,
            *byte_len,
        ));
        summaries.push(WikiDocumentSummary {
            rel_path: rel_path.clone(),
            title,
            section,
            folder,
            tags: fm.tags,
            summary,
            updated_at,
            outgoing_links,
            backlinks_count: 0,
            byte_len: *byte_len,
        });
    }

    // Build lookup map (stem / title / rel_path -> index) to count backlinks accurately.
    let lookup = build_link_lookup(&summaries);
    let mut backlink_sets: Vec<HashSet<usize>> = vec![HashSet::new(); summaries.len()];
    for (src_idx, doc) in summaries.iter().enumerate() {
        for link in &doc.outgoing_links {
            if let Some(&target_idx) = resolve_link_target(&lookup, link)
                && target_idx != src_idx
            {
                backlink_sets[target_idx].insert(src_idx);
            }
        }
    }
    for (idx, set) in backlink_sets.into_iter().enumerate() {
        summaries[idx].backlinks_count = set.len();
    }

    // Keep FTS5 derived index synced (best-effort; never breaks document browsing).
    let _ = sync_fts_index(root, &index_rows);

    summaries.sort_by(|a, b| {
        section_sort_rank(a.section)
            .cmp(&section_sort_rank(b.section))
            .then_with(|| a.rel_path.cmp(&b.rel_path))
    });
    Ok(summaries)
}

/// Loads one Markdown document with its resolved outgoing links, backlinks, and secret references.
pub fn read_wiki_document(
    root: &Path,
    rel_path: &str,
    all_summaries: &[WikiDocumentSummary],
) -> Result<WikiDocument> {
    let clean = normalize_wiki_rel_path(rel_path)?;
    let abs = root.join(&clean);
    let content =
        fs::read_to_string(&abs).with_context(|| format!("读取知识库文档失败: {clean}"))?;
    let fm = parse_frontmatter(&content);
    let lookup = build_link_lookup(all_summaries);

    let summary = all_summaries
        .iter()
        .find(|d| d.rel_path == clean)
        .cloned()
        .unwrap_or_else(|| WikiDocumentSummary {
            rel_path: clean.clone(),
            title: fm
                .title
                .clone()
                .or_else(|| first_h1_heading(&content))
                .unwrap_or_else(|| file_stem_title(&clean)),
            section: classify_section(&clean),
            folder: clean
                .rsplit_once('/')
                .map(|(dir, _)| dir.to_owned())
                .unwrap_or_default(),
            tags: fm.tags.clone(),
            summary: fm
                .summary
                .clone()
                .unwrap_or_else(|| first_body_preview(&content, 110)),
            updated_at: fm.updated.clone().unwrap_or_default(),
            outgoing_links: extract_wikilinks(&content),
            backlinks_count: 0,
            byte_len: content.len(),
        });

    let mut backlinks = Vec::new();
    for other in all_summaries {
        if other.rel_path == clean {
            continue;
        }
        let links_here = other.outgoing_links.iter().any(|l| {
            resolve_link_target(&lookup, l)
                .and_then(|&idx| all_summaries.get(idx))
                .is_some_and(|t| t.rel_path == clean)
        });
        if links_here {
            backlinks.push(WikiLinkRef {
                rel_path: other.rel_path.clone(),
                title: other.title.clone(),
            });
        }
    }

    let mut seen_out = HashSet::new();
    let mut resolved_outgoing = Vec::new();
    for link in &summary.outgoing_links {
        if let Some(&idx) = resolve_link_target(&lookup, link)
            && let Some(target) = all_summaries.get(idx)
            && target.rel_path != clean
            && seen_out.insert(target.rel_path.clone())
        {
            resolved_outgoing.push(WikiLinkRef {
                rel_path: target.rel_path.clone(),
                title: target.title.clone(),
            });
        }
    }

    let secret_refs = extract_secret_refs(&content);
    Ok(WikiDocument {
        summary,
        content,
        sources: fm.sources,
        backlinks,
        resolved_outgoing,
        secret_refs,
    })
}

/// Internal URI scheme used when rewriting Obsidian-style `[[wikilinks]]` into clickable
/// standard Markdown links for `TextView` rendering.
pub const WIKI_LINK_SCHEME: &str = "aio-wiki://";

/// Extracts the credential name from a `secret://...` or `secret:...` link href.
pub fn parse_secret_href(href: &str) -> Option<String> {
    let trimmed = href.trim();
    let sec = trimmed
        .strip_prefix("secret://")
        .or_else(|| trimmed.strip_prefix("secret:"))?;
    let name = percent_encoding::percent_decode_str(sec.trim())
        .decode_utf8_lossy()
        .trim()
        .to_owned();
    Some(name)
}

/// Formats a raw wiki link href into a human-readable decoded label for error toasts.
pub fn decode_wiki_href_display(href: &str) -> String {
    let stripped = href
        .trim()
        .strip_prefix(WIKI_LINK_SCHEME)
        .unwrap_or_else(|| href.trim());
    percent_encoding::percent_decode_str(stripped)
        .decode_utf8_lossy()
        .into_owned()
}

/// Resolves a `[[wikilink]]` target text to a relative path in `all_summaries`.
pub fn resolve_wikilink_path(
    target: &str,
    all_summaries: &[WikiDocumentSummary],
) -> Option<String> {
    resolve_wiki_href(target, None, all_summaries)
}

/// Resolves a Markdown link `href` or `[[wikilink]]` target (supporting `aio-wiki://`,
/// percent-encoded paths, `#heading` anchors, `./` and `../` relative paths from
/// `current_rel_path`, filename stems, and document titles) to a relative path inside the wiki.
pub fn resolve_wiki_href(
    href: &str,
    current_rel_path: Option<&str>,
    all_summaries: &[WikiDocumentSummary],
) -> Option<String> {
    let trimmed = href.trim();
    if trimmed.is_empty() {
        return None;
    }
    let without_scheme = trimmed
        .strip_prefix(WIKI_LINK_SCHEME)
        .unwrap_or(trimmed);
    let without_anchor = without_scheme
        .split('#')
        .next()
        .unwrap_or(without_scheme)
        .split('?')
        .next()
        .unwrap_or(without_scheme)
        .trim();
    if without_anchor.is_empty() {
        return None;
    }
    let decoded = percent_encoding::percent_decode_str(without_anchor)
        .decode_utf8_lossy()
        .replace('\\', "/");
    let lookup = build_link_lookup(all_summaries);

    // 1. Try lexical resolution relative to the current document's folder (e.g. `./b.md`, `../raw/a.md`).
    if let Some(cur) = current_rel_path
        && let Some(rel_joined) = join_relative_wiki_path(cur, &decoded)
        && let Some(&idx) = resolve_link_target(&lookup, &rel_joined)
    {
        return all_summaries.get(idx).map(|d| d.rel_path.clone());
    }

    // 2. Fall back to root-relative path / stem / title lookup.
    resolve_link_target(&lookup, &decoded)
        .and_then(|&idx| all_summaries.get(idx))
        .map(|d| d.rel_path.clone())
}

/// Rewrites Obsidian-style `[[wikilinks]]` outside fenced/inline code spans into standard
/// CommonMark links (`[label](aio-wiki://...)` or `[secret://name](secret://name)`) so
/// `TextView::markdown` renders them as clickable links.
pub fn render_wiki_markdown_links(markdown: &str) -> String {
    if !markdown.contains("[[") {
        return markdown.to_owned();
    }
    let mut out = String::with_capacity(markdown.len() + 32);
    let mut active_fence: Option<(char, usize)> = None;
    for chunk in markdown.split_inclusive('\n') {
        let trimmed = chunk.trim_start();
        if let Some((fence_ch, fence_len)) = active_fence {
            out.push_str(chunk);
            let run = trimmed.chars().take_while(|&c| c == fence_ch).count();
            if run >= fence_len && trimmed[run..].trim().is_empty() {
                active_fence = None;
            }
            continue;
        }
        let first = trimmed.chars().next();
        if matches!(first, Some('`' | '~')) {
            let fence_ch = first.unwrap();
            let run = trimmed.chars().take_while(|&c| c == fence_ch).count();
            if run >= 3 {
                active_fence = Some((fence_ch, run));
                out.push_str(chunk);
                continue;
            }
        }
        rewrite_wikilinks_in_line(chunk, &mut out);
    }
    out
}

fn rewrite_wikilinks_in_line(line: &str, out: &mut String) {
    const WIKI_ENCODE_SET: &percent_encoding::AsciiSet = &percent_encoding::CONTROLS
        .add(b' ')
        .add(b'"')
        .add(b'#')
        .add(b'%')
        .add(b'(')
        .add(b')')
        .add(b'<')
        .add(b'>')
        .add(b'[')
        .add(b']')
        .add(b'`');

    let bytes = line.as_bytes();
    let mut i = 0;
    let mut in_code_ticks: Option<usize> = None;

    while i < bytes.len() {
        if bytes[i] == b'`' {
            let start = i;
            while i < bytes.len() && bytes[i] == b'`' {
                i += 1;
            }
            let tick_len = i - start;
            match in_code_ticks {
                Some(open_len) if open_len == tick_len => in_code_ticks = None,
                None => in_code_ticks = Some(tick_len),
                _ => {}
            }
            out.push_str(&line[start..i]);
            continue;
        }
        if in_code_ticks.is_none()
            && i + 1 < bytes.len()
            && bytes[i] == b'['
            && bytes[i + 1] == b'['
            && let Some(rel_end) = line[i + 2..].find("]]")
        {
            let inner = line[i + 2..i + 2 + rel_end].trim();
            if !inner.is_empty() && !inner.contains('\n') && !inner.contains('[') {
                if let Some(sec) = inner
                    .strip_prefix("secret:")
                    .or_else(|| inner.strip_prefix("SECRET:"))
                {
                    let name = sec.trim();
                    if !name.is_empty() {
                        let enc = percent_encoding::utf8_percent_encode(name, WIKI_ENCODE_SET);
                        out.push_str(&format!("[secret://{name}](secret://{enc})"));
                        i += 2 + rel_end + 2;
                        continue;
                    }
                }
                let (raw_target, alias) = match inner.split_once('|') {
                    Some((t, a)) => (t.trim(), a.trim()),
                    None => (inner, inner.split('#').next().unwrap_or(inner).trim()),
                };
                if !raw_target.is_empty() {
                    let label = if alias.is_empty() { raw_target } else { alias };
                    let enc = percent_encoding::utf8_percent_encode(raw_target, WIKI_ENCODE_SET);
                    out.push_str(&format!("[{label}]({WIKI_LINK_SCHEME}{enc})"));
                    i += 2 + rel_end + 2;
                    continue;
                }
            }
        }
        let ch = line[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
}

fn join_relative_wiki_path(current_rel_path: &str, href: &str) -> Option<String> {
    let mut parts: Vec<&str> = current_rel_path
        .rsplit_once('/')
        .map(|(dir, _)| dir.split('/').filter(|s| !s.is_empty()).collect())
        .unwrap_or_default();
    let trimmed = href.trim_start_matches('/');
    for seg in trimmed.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            other => parts.push(other),
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

/// Writes a Markdown document inside the wiki root after passing the Secret-Lint gate.
/// Set `allow_secret_override = true` only when the user explicitly confirms a false positive.
pub fn write_wiki_document(
    root: &Path,
    rel_path: &str,
    content: &str,
    allow_secret_override: bool,
) -> Result<String> {
    ensure_wiki_layout(root)?;
    let mut clean = normalize_wiki_rel_path(rel_path)?;
    if !clean.ends_with(".md") {
        clean.push_str(".md");
    }
    if !allow_secret_override {
        let warnings = scan_plaintext_secrets(content);
        if !warnings.is_empty() {
            bail!(
                "检测到疑似明文密钥，已拦截写入 Markdown：{}（请改为加密凭据并使用 secret://<名称> 引用）",
                warnings.join("；")
            );
        }
    }
    let abs = root.join(&clean);
    if let Some(parent) = abs.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&abs, content).with_context(|| format!("写入文档失败: {clean}"))?;
    Ok(clean)
}

/// Normalizes a raw title string by stripping Markdown heading/emphasis wrappers and trailing colons.
pub fn sanitize_wiki_title(raw: &str) -> String {
    let mut s = raw.trim();
    let hashes = s.bytes().take_while(|&b| b == b'#').count();
    if (1..=6).contains(&hashes) && s.as_bytes().get(hashes) == Some(&b' ') {
        s = s[hashes + 1..].trim();
    }
    loop {
        let next = s
            .strip_prefix("**")
            .and_then(|v| v.strip_suffix("**"))
            .or_else(|| s.strip_prefix("__").and_then(|v| v.strip_suffix("__")))
            .or_else(|| s.strip_prefix('`').and_then(|v| v.strip_suffix('`')))
            .map(str::trim);
        match next {
            Some(inner) if !inner.is_empty() => s = inner,
            _ => break,
        }
    }
    s.trim_end_matches([':', '：']).trim().to_owned()
}

/// Extracts the clean Markdown body for display/editing beneath a dedicated Title Area,
/// stripping YAML frontmatter and any redundant leading `# <title>` H1 heading.
pub fn extract_wiki_body_without_title(content: &str, title: &str) -> String {
    let body = strip_frontmatter(content).trim_start_matches(['\r', '\n']);
    let expected = sanitize_wiki_title(title).to_lowercase();
    let mut lines = body.split_inclusive('\n');
    if let Some(first_line) = lines.next() {
        let trimmed = first_line.trim();
        if let Some(rest) = trimmed.strip_prefix("# ") {
            let h1 = sanitize_wiki_title(rest).to_lowercase();
            if !h1.is_empty() && (expected.is_empty() || h1 == expected) {
                let remaining = &body[first_line.len()..];
                return remaining.trim_start_matches(['\r', '\n']).to_owned();
            }
        }
    }
    body.to_owned()
}

/// Recombines an edited `title` + `body` with any existing YAML frontmatter (updating `title:`
/// in-place while preserving `type`, `tags`, `sources`, `captured_at`, `updated`, etc.) and
/// keeping an Obsidian-compatible `# <title>` heading in the saved Markdown file.
pub fn compose_wiki_document_with_title(
    existing_raw: Option<&str>,
    new_title: &str,
    new_body: &str,
) -> String {
    let clean_title = sanitize_wiki_title(new_title);
    let clean_body = extract_wiki_body_without_title(new_body, &clean_title);
    let body_trimmed = clean_body.trim_matches(['\r', '\n']);

    let frontmatter_block = existing_raw.and_then(|raw| {
        let trimmed = raw.trim_start_matches('\u{feff}');
        let rest = trimmed
            .strip_prefix("---\n")
            .or_else(|| trimmed.strip_prefix("---\r\n"))?;
        let mut fm_lines = Vec::new();
        let mut found_end = false;
        for line in rest.lines() {
            if line.trim() == "---" {
                found_end = true;
                break;
            }
            fm_lines.push(line.to_owned());
        }
        if !found_end {
            return None;
        }
        if !clean_title.is_empty() {
            let escaped = clean_title.replace('"', "'");
            let new_line = format!("title: \"{escaped}\"");
            if let Some(existing_idx) = fm_lines
                .iter()
                .position(|l| l.trim_start().to_ascii_lowercase().starts_with("title:"))
            {
                fm_lines[existing_idx] = new_line;
            } else {
                fm_lines.insert(0, new_line);
            }
        }
        Some(format!("---\n{}\n---\n\n", fm_lines.join("\n")))
    });

    let mut out = String::new();
    if let Some(fm) = frontmatter_block {
        out.push_str(&fm);
    }
    if !clean_title.is_empty() {
        out.push_str("# ");
        out.push_str(&clean_title);
        out.push_str("\n\n");
    }
    if !body_trimmed.is_empty() {
        out.push_str(body_trimmed);
        out.push('\n');
    }
    out
}

/// Creates a quick raw inbox note under `raw/YYYY-MM-DD-<slug>.md` with zero friction.
pub fn create_raw_capture(root: &Path, title: &str, body: &str) -> Result<String> {
    ensure_wiki_layout(root)?;
    let mut warnings = scan_plaintext_secrets(title);
    warnings.extend(scan_plaintext_secrets(body));
    if !warnings.is_empty() {
        bail!(
            "检测到疑似明文密钥，已阻止写入明文收件箱：{}（请存入「加密凭据」区）",
            warnings.join("；")
        );
    }
    let now = Local::now();
    let date = now.format("%Y-%m-%d").to_string();
    let ts = now.format("%Y-%m-%d %H:%M").to_string();
    let clean_title = sanitize_wiki_title(title);
    let effective_title = if clean_title.is_empty() {
        format!("随手记录 {}", now.format("%H:%M"))
    } else {
        clean_title
    };
    let slug = slugify_filename(&effective_title);
    let mut rel_path = format!("raw/{date}-{slug}.md");
    let mut seq = 2usize;
    while root.join(&rel_path).exists() {
        rel_path = format!("raw/{date}-{slug}-{seq}.md");
        seq += 1;
    }

    let normalized_body = extract_wiki_body_without_title(body, &effective_title);
    let doc = format!(
        "---\ntitle: \"{}\"\ntype: raw\ncaptured_at: \"{ts}\"\n---\n\n# {}\n\n{}\n",
        effective_title.replace('"', "'"),
        effective_title,
        normalized_body.trim()
    );
    fs::write(root.join(&rel_path), doc)?;
    Ok(rel_path)
}

/// Deletes a user/wiki Markdown document (never allowing deletion of core meta files).
pub fn delete_wiki_document(root: &Path, rel_path: &str) -> Result<()> {
    let clean = normalize_wiki_rel_path(rel_path)?;
    ensure!(
        !matches!(clean.as_str(), "index.md" | "log.md" | "SCHEMA.md"),
        "系统核心文件不可删除: {clean}"
    );
    let abs = root.join(&clean);
    if abs.exists() {
        fs::remove_file(&abs).with_context(|| format!("删除文档失败: {clean}"))?;
    }
    Ok(())
}

/// Appends a timestamped entry to `log.md`.
pub fn append_log_entry(root: &Path, kind: WikiAiTaskKind, detail: &str) -> Result<()> {
    ensure_wiki_layout(root)?;
    let log_path = root.join("log.md");
    let mut existing = fs::read_to_string(&log_path).unwrap_or_else(|_| DEFAULT_LOG_MD.to_owned());
    if !existing.ends_with('\n') {
        existing.push('\n');
    }
    let ts = Local::now().format("%Y-%m-%d %H:%M");
    let verb = kind.log_verb();
    existing.push_str(&format!("\n## [{ts}] {verb} | {}\n", detail.trim()));
    fs::write(&log_path, existing)?;
    Ok(())
}

/// Searches the local SQLite FTS5/BM25 index (with automatic CJK substring fallback).
pub fn search_wiki(root: &Path, query: &str, limit: usize) -> Result<Vec<WikiSearchHit>> {
    let q = query.trim();
    if q.is_empty() {
        return Ok(Vec::new());
    }
    let db_path = root.join(INDEX_DB_FILE);
    if !db_path.exists() {
        let _ = list_wiki_documents(root)?;
    }
    let conn = open_fts_conn(&db_path)?;
    let limit_i64 = limit.clamp(1, 50) as i64;
    let mut hits = Vec::new();
    let mut seen = HashSet::new();

    // 1. Primary FTS5 BM25 query
    if let Some(fts_expr) = build_fts_query(q) {
        let sql = "SELECT rel_path, title, snippet(wiki_docs_fts, 3, '【', '】', '…', 18), bm25(wiki_docs_fts, 1.0, 5.0, 3.0, 1.0)
                   FROM wiki_docs_fts
                   WHERE wiki_docs_fts MATCH ?1
                   ORDER BY bm25(wiki_docs_fts, 1.0, 5.0, 3.0, 1.0)
                   LIMIT ?2";
        if let Ok(mut stmt) = conn.prepare(sql)
            && let Ok(rows) = stmt.query_map(params![fts_expr, limit_i64], |row| {
                let rel_path: String = row.get(0)?;
                let title: String = row.get(1)?;
                let snippet: String = row.get(2)?;
                let rank: f64 = row.get(3)?;
                Ok((rel_path, title, snippet, rank))
            })
        {
            for row in rows.flatten() {
                if seen.insert(row.0.clone()) {
                    hits.push(WikiSearchHit {
                        section: classify_section(&row.0),
                        rel_path: row.0,
                        title: row.1,
                        snippet: collapse_snippet(&row.2),
                        score: (1000.0 - row.3 * 100.0).clamp(1.0, 2000.0) as i32,
                    });
                }
            }
        }
    }

    // 2. CJK & exact substring fallback via LIKE so Chinese partial phrases always match
    if hits.len() < limit {
        let like_pattern = format!("%{}%", q.to_lowercase());
        let sql = "SELECT rel_path, title, body
                   FROM wiki_docs_meta
                   WHERE lower(title) LIKE ?1 OR lower(tags) LIKE ?1 OR lower(body) LIKE ?1
                   LIMIT ?2";
        if let Ok(mut stmt) = conn.prepare(sql)
            && let Ok(rows) = stmt.query_map(params![like_pattern, limit_i64], |row| {
                let rel_path: String = row.get(0)?;
                let title: String = row.get(1)?;
                let body: String = row.get(2)?;
                Ok((rel_path, title, body))
            })
        {
            for (rel_path, title, body) in rows.flatten() {
                if seen.insert(rel_path.clone()) {
                    let title_hit = title.to_lowercase().contains(&q.to_lowercase());
                    hits.push(WikiSearchHit {
                        section: classify_section(&rel_path),
                        rel_path,
                        title,
                        snippet: extract_match_snippet(&body, q, 96),
                        score: if title_hit { 650 } else { 350 },
                    });
                    if hits.len() >= limit {
                        break;
                    }
                }
            }
        }
    }

    hits.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.rel_path.cmp(&b.rel_path)));
    Ok(hits)
}

/// Copies the live wiki Markdown files into an isolated staging directory so an AI Agent
/// can read/edit freely with native file tools while `real_root` remains 100% untouched.
pub fn prepare_staging_mirror(real_root: &Path, staging_base: &Path) -> Result<PathBuf> {
    ensure_wiki_layout(real_root)?;
    fs::create_dir_all(staging_base)?;
    let run_dir = staging_base.join(format!("run-{}", Uuid::new_v4()));
    fs::create_dir_all(&run_dir)?;

    let files = collect_markdown_files(real_root)?;
    for (rel_path, abs_path) in files {
        let dest = run_dir.join(&rel_path);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::copy(&abs_path, &dest)?;
    }
    ensure_wiki_layout(&run_dir)?;
    Ok(run_dir)
}

/// Compares `staging_root` against `real_root` and builds reviewable diff proposals.
/// Enforces two hard invariants:
/// 1. `raw/` is strictly immutable for AI (any AI change under `raw/` is silently dropped).
/// 2. Every created/modified file is scanned by the Secret-Lint gate.
pub fn collect_staging_proposals(
    real_root: &Path,
    staging_root: &Path,
) -> Result<Vec<WikiChangeProposal>> {
    let real_map: BTreeMap<String, String> = collect_markdown_files(real_root)?
        .into_iter()
        .filter_map(|(rel, abs)| fs::read_to_string(abs).ok().map(|body| (rel, body)))
        .collect();
    let staging_map: BTreeMap<String, String> = collect_markdown_files(staging_root)?
        .into_iter()
        .filter_map(|(rel, abs)| fs::read_to_string(abs).ok().map(|body| (rel, body)))
        .collect();

    let mut all_paths: BTreeSet<String> = BTreeSet::new();
    all_paths.extend(real_map.keys().cloned());
    all_paths.extend(staging_map.keys().cloned());

    let mut proposals = Vec::new();
    for rel_path in all_paths {
        // Hard invariant: AI must never mutate raw/ or SCHEMA.md.
        if rel_path.starts_with("raw/") || rel_path == "SCHEMA.md" {
            continue;
        }
        match (real_map.get(&rel_path), staging_map.get(&rel_path)) {
            (None, Some(new_body)) => {
                let diff_lines = compute_line_diff("", new_body);
                let added_lines = diff_lines
                    .iter()
                    .filter(|l| l.kind == DiffLineKind::Added)
                    .count();
                let secret_warnings = scan_plaintext_secrets(new_body);
                proposals.push(WikiChangeProposal {
                    id: Uuid::new_v4().to_string(),
                    rel_path,
                    kind: WikiChangeKind::Create,
                    old_content: String::new(),
                    new_content: new_body.clone(),
                    added_lines,
                    removed_lines: 0,
                    diff_lines,
                    secret_warnings,
                });
            }
            (Some(old_body), Some(new_body)) if old_body != new_body => {
                let diff_lines = compute_line_diff(old_body, new_body);
                let added_lines = diff_lines
                    .iter()
                    .filter(|l| l.kind == DiffLineKind::Added)
                    .count();
                let removed_lines = diff_lines
                    .iter()
                    .filter(|l| l.kind == DiffLineKind::Removed)
                    .count();
                let secret_warnings = scan_plaintext_secrets(new_body);
                proposals.push(WikiChangeProposal {
                    id: Uuid::new_v4().to_string(),
                    rel_path,
                    kind: WikiChangeKind::Modify,
                    old_content: old_body.clone(),
                    new_content: new_body.clone(),
                    added_lines,
                    removed_lines,
                    diff_lines,
                    secret_warnings,
                });
            }
            (Some(old_body), None) => {
                if matches!(rel_path.as_str(), "index.md" | "log.md") {
                    continue;
                }
                let diff_lines = compute_line_diff(old_body, "");
                let removed_lines = diff_lines
                    .iter()
                    .filter(|l| l.kind == DiffLineKind::Removed)
                    .count();
                proposals.push(WikiChangeProposal {
                    id: Uuid::new_v4().to_string(),
                    rel_path,
                    kind: WikiChangeKind::Delete,
                    old_content: old_body.clone(),
                    new_content: String::new(),
                    added_lines: 0,
                    removed_lines,
                    diff_lines,
                    secret_warnings: Vec::new(),
                });
            }
            _ => {}
        }
    }

    Ok(proposals)
}

/// Commits one approved AI diff proposal into the live wiki directory.
pub fn apply_proposal(root: &Path, proposal: &WikiChangeProposal) -> Result<()> {
    let clean = normalize_wiki_rel_path(&proposal.rel_path)?;
    ensure!(!clean.starts_with("raw/"), "禁止覆写只读 raw/ 目录");
    match proposal.kind {
        WikiChangeKind::Create | WikiChangeKind::Modify => {
            if !proposal.secret_warnings.is_empty() {
                bail!(
                    "该变更包含疑似明文密钥，已阻止落盘：{}",
                    proposal.secret_warnings.join("；")
                );
            }
            write_wiki_document(root, &clean, &proposal.new_content, false)?;
        }
        WikiChangeKind::Delete => {
            delete_wiki_document(root, &clean)?;
        }
    }
    Ok(())
}

/// Builds a focused LLM Wiki prompt instructing the coding agent how to operate inside
/// the staging workspace for `Ingest`, `Query`, `Lint`, or `Custom`.
pub fn build_wiki_ai_prompt(
    kind: WikiAiTaskKind,
    user_input: &str,
    raw_targets: &[String],
    vault_secret_titles: &[String],
) -> String {
    let secret_hint = if vault_secret_titles.is_empty() {
        "当前加密凭据库为空。".to_owned()
    } else {
        format!(
            "加密凭据库已有凭据（仅名称，严禁写入真实密码；需引用时写 `secret://<名称>`）：{}",
            vault_secret_titles.join("、")
        )
    };

    match kind {
        WikiAiTaskKind::Ingest => {
            let targets = if raw_targets.is_empty() {
                "请先查看 `raw/` 下的所有文件与 `index.md`。".to_owned()
            } else {
                format!(
                    "重点整理以下原始素材文件：{}。",
                    raw_targets
                        .iter()
                        .map(|p| format!("`{p}`"))
                        .collect::<Vec<_>>()
                        .join("、")
                )
            };
            format!(
                "请按照根目录 `SCHEMA.md` 规范执行一次 **Ingest（整理收件箱）**：\n\
                 1. 先阅读 `SCHEMA.md`、`index.md` 与 `raw/` 原始素材。{targets}\n\
                 2. **绝不修改或删除 `raw/` 中的任何文件**。\n\
                 3. 将原始素材中的有效知识编译/合并到 `wiki/` 下合适的主题 Markdown 页面（带 YAML Frontmatter 的 `title`/`tags`/`sources`/`updated`，并用 `[[页面标题]]` 建立双向链接）。\n\
                 4. 同步更新 `index.md`（每页一行摘要）并在 `log.md` 末尾追加本次 `ingest` 日志。\n\
                 5. {secret_hint}\n\
                 6. 完成后用中文简明汇报：新增/更新了哪些页面、建立了哪些链接、以及是否发现与旧记录冲突。\n\
                 {}\n",
                if user_input.trim().is_empty() {
                    String::new()
                } else {
                    format!("用户补充要求：{}", user_input.trim())
                }
            )
        }
        WikiAiTaskKind::Query => {
            format!(
                "请作为知识库助手回答用户问题（**仅回答问题，不要修改任何文件**）：\n\
                 1. 先阅读 `index.md` 定位相关页面，再按需阅读 `wiki/` 与 `raw/` 对应文件。\n\
                 2. 回答必须基于知识库事实，并在关键结论后用 `[[页面标题]]` 或文件路径标注来源；若知识库没有记录，请明确说明。\n\
                 3. {secret_hint}\n\n\
                 用户问题：{}",
                user_input.trim()
            )
        }
        WikiAiTaskKind::Lint => {
            format!(
                "请按照 `SCHEMA.md` 规范执行一次 **Lint（知识库健康体检）**：\n\
                 1. 阅读 `index.md` 与 `wiki/` 下全部页面（严禁修改 `raw/`）。\n\
                 2. 检查并修复以下问题：跨页矛盾或过期信息、孤儿页面（缺少双向链接）、损坏的 `[[wikilinks]]`、`index.md` 漏录或摘要过时、重复可合并的碎片页。\n\
                 3. 在 `log.md` 末尾追加本次 `lint` 体检记录。\n\
                 4. {secret_hint}\n\
                 5. 完成后输出一份结构化的中文体检报告（发现的问题、已提出的修复建议、以及建议补充的知识空白）。\n\
                 {}",
                if user_input.trim().is_empty() {
                    String::new()
                } else {
                    format!("用户补充重点：{}", user_input.trim())
                }
            )
        }
        WikiAiTaskKind::Custom => {
            format!(
                "你是当前本地 LLM Wiki 知识库的 AI 管理员，请遵守根目录 `SCHEMA.md` 规范：\n\
                 - 若用户只是提问、检索或总结，请先阅读 `index.md` 与相关 `wiki/`/`raw/` 文件直接回答并用 `[[页面标题]]` 标注来源，**不要修改任何文件**。\n\
                 - 若用户明确要求新建、整理、补充或修改知识，请按 `SCHEMA.md` 修改 `wiki/` 并同步更新 `index.md` 与 `log.md`，**严禁修改 `raw/`**。\n\
                 - {secret_hint}\n\n\
                 用户输入：{}",
                user_input.trim()
            )
        }
    }
}

/// Builds a targeted auto-clustering Wiki Agent prompt for a chat reply just archived under `raw/`.
///
/// Guides the Wiki Agent to inspect existing `index.md` / `wiki/` clusters first so related
/// knowledge is merged into an existing topic page or directory instead of creating fragmented
/// one-off notes.
pub fn build_wiki_auto_cluster_prompt(
    raw_rel_path: &str,
    source_project: Option<&str>,
    source_session_title: &str,
    vault_secret_titles: &[String],
) -> String {
    let secret_hint = if vault_secret_titles.is_empty() {
        "严禁在知识库中写入任何明文密钥或密码。".to_owned()
    } else {
        format!(
            "严禁写入明文密码或密钥；如涉及凭据请写 `secret://<名称>`（已有凭据：{}）。",
            vault_secret_titles.join("、")
        )
    };
    let origin = match source_project.filter(|s| !s.trim().is_empty()) {
        Some(proj) => format!("项目「{proj}」/ 会话「{source_session_title}」"),
        None => format!("会话「{source_session_title}」"),
    };
    format!(
        "请按照根目录 `SCHEMA.md` 规范，将来自 {origin} 的最新归档素材 `{raw_rel_path}` **自动聚类整理**到知识库中：\n\
         1. 先阅读 `SCHEMA.md`、`index.md`、`wiki/` 现有目录结构与 `{raw_rel_path}`。\n\
         2. **绝不修改或删除 `raw/` 中的任何原始文件**。\n\
         3. **自动聚类决策**：\n\
            - 若 `wiki/` 中已存在同主题或高度相关的专题页，直接将新知识提炼、去重并**归并更新**到该页面（如与旧结论冲突请显式标注演进/变更），避免制造零散重复的碎片页；\n\
            - 若属于新主题，优先放入最匹配的已有分类子目录（若无合适分类再建立语义化子目录），创建规范命名的 Markdown 专题页，采用**「标题 + 正文」规范**：在 YAML Frontmatter 中补全简洁凝练的主题标题 `title`（8~24 字，不带 Markdown 标记或结尾冒号）、`tags`、`sources: [\"{raw_rel_path}\"]`、`updated`，正文以 `# <标题>` 开头并按 `##` 分节组织结构化内容。\n\
         4. 提炼结构化知识要点（去除对话寒暄与过程废话），并用 `[[页面标题]]` 与相关专题建立双向链接。\n\
         5. 同步更新 `index.md`（每页一行摘要）并在 `log.md` 末尾追加本次 `ingest` 记录。\n\
         6. {secret_hint}\n\
         7. 完成后用中文简明汇报：最终聚类到的目录/页面路径（合并更新还是新建）、核心提炼要点以及建立的 `[[双向链接]]`。"
    )
}

/// Scans Markdown text for likely plaintext secrets (API keys, private keys, raw password lines),
/// while explicitly allowing safe `secret://...` or `[[secret:...]]` placeholders.
pub fn scan_plaintext_secrets(content: &str) -> Vec<String> {
    let mut warnings = Vec::new();
    let mut seen = HashSet::new();
    let mut push_warn = |msg: String| {
        if seen.insert(msg.clone()) {
            warnings.push(msg);
        }
    };

    for (line_no, raw_line) in content.lines().enumerate() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if line.contains("BEGIN RSA PRIVATE KEY")
            || line.contains("BEGIN OPENSSH PRIVATE KEY")
            || line.contains("BEGIN EC PRIVATE KEY")
            || line.contains("BEGIN PRIVATE KEY")
        {
            push_warn(format!("第 {} 行包含私钥块", line_no + 1));
            continue;
        }
        for (prefix, label) in [
            ("sk-ant-", "Anthropic API Key"),
            ("sk-proj-", "OpenAI API Key"),
            ("sk-live-", "API Secret Key"),
            ("ghp_", "GitHub Personal Access Token"),
            ("github_pat_", "GitHub PAT"),
            ("glpat-", "GitLab Token"),
            ("AKIA", "AWS Access Key"),
        ] {
            if let Some(pos) = line.find(prefix) {
                let token: String = line[pos..]
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
                    .collect();
                if token.len() >= 16 {
                    push_warn(format!("第 {} 行疑似明文 {label}", line_no + 1));
                }
            }
        }
        // Check explicit password/secret key-value lines unless masked or `secret://`
        let lower = line.to_ascii_lowercase();
        for key in ["password:", "password=", "passwd:", "passwd=", "api_key=", "api_key:"] {
            if let Some(pos) = lower.find(key) {
                let val = line[pos + key.len()..]
                    .trim()
                    .trim_matches(|c| matches!(c, '"' | '\'' | '`'));
                let val_lower = val.to_ascii_lowercase();
                let is_safe_placeholder = val.is_empty()
                    || val_lower.starts_with("secret://")
                    || val_lower.starts_with("op://")
                    || val_lower.starts_with("[[secret:")
                    || val_lower.starts_with("{{")
                    || val_lower.starts_with("$")
                    || val_lower.starts_with("<")
                    || val.chars().all(|c| c == '*' || c == '•' || c == 'x' || c == 'X')
                    || matches!(val_lower.as_str(), "redacted" | "changeme" | "placeholder" | "your_password");
                if !is_safe_placeholder && val.len() >= 6 {
                    push_warn(format!("第 {} 行疑似明文密码/密钥赋值", line_no + 1));
                }
            }
        }
    }
    warnings
}

/// Parses optional YAML frontmatter (`---\n...\n---`) at the top of a Markdown file.
pub fn parse_frontmatter(content: &str) -> ParsedFrontmatter {
    let mut out = ParsedFrontmatter::default();
    let trimmed = content.trim_start_matches('\u{feff}');
    let Some(rest) = trimmed
        .strip_prefix("---\n")
        .or_else(|| trimmed.strip_prefix("---\r\n"))
    else {
        return out;
    };
    let mut lines = Vec::new();
    let mut found_end = false;
    for line in rest.lines() {
        if line.trim() == "---" {
            found_end = true;
            break;
        }
        lines.push(line);
    }
    if !found_end {
        return out;
    }

    let mut active_list: Option<&str> = None;
    for line in lines {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        if let Some(item) = t.strip_prefix("- ") {
            let clean = unquote_yaml(item);
            if !clean.is_empty() {
                match active_list {
                    Some("tags") => out.tags.push(clean),
                    Some("sources") => out.sources.push(clean),
                    _ => {}
                }
            }
            continue;
        }
        active_list = None;
        let Some((key, val)) = t.split_once(':') else {
            continue;
        };
        let key = key.trim().to_ascii_lowercase();
        let val = val.trim();
        match key.as_str() {
            "title" => {
                let v = unquote_yaml(val);
                if !v.is_empty() {
                    out.title = Some(v);
                }
            }
            "summary" | "description" => {
                let v = unquote_yaml(val);
                if !v.is_empty() {
                    out.summary = Some(v);
                }
            }
            "updated" | "last_updated" | "captured_at" | "date" => {
                let v = unquote_yaml(val);
                if !v.is_empty() {
                    out.updated = Some(v);
                }
            }
            "tags" => {
                if val.is_empty() {
                    active_list = Some("tags");
                } else {
                    out.tags.extend(parse_yaml_inline_list(val));
                }
            }
            "sources" => {
                if val.is_empty() {
                    active_list = Some("sources");
                } else {
                    out.sources.extend(parse_yaml_inline_list(val));
                }
            }
            _ => {}
        }
    }
    out
}

/// Extracts unique `[[Target]]` / `[[Target|Alias]]` / `[[Target#Section]]` targets (excluding `[[secret:...]]`).
pub fn extract_wikilinks(content: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut rest = content;
    while let Some(start) = rest.find("[[") {
        let after = &rest[start + 2..];
        let Some(end) = after.find("]]") else {
            break;
        };
        let inner = after[..end].trim();
        rest = &after[end + 2..];
        if inner.is_empty() || inner.contains('\n') {
            continue;
        }
        if inner.to_ascii_lowercase().starts_with("secret:") {
            continue;
        }
        let target = inner
            .split('|')
            .next()
            .unwrap_or(inner)
            .split('#')
            .next()
            .unwrap_or(inner)
            .trim();
        if !target.is_empty() && seen.insert(target.to_lowercase()) {
            out.push(target.to_owned());
        }
    }
    out
}

/// Extracts `secret://<name>` and `[[secret:<name>]]` credential placeholders from Markdown.
pub fn extract_secret_refs(content: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();

    let mut rest = content;
    while let Some(pos) = rest.find("secret://") {
        let after = &rest[pos + "secret://".len()..];
        let name: String = after
            .chars()
            .take_while(|c| !c.is_whitespace() && !matches!(c, '`' | '"' | '\'' | ')' | ']' | ',' | ';'))
            .collect();
        if !name.is_empty() && seen.insert(name.to_lowercase()) {
            out.push(name);
        }
        rest = after;
    }

    let mut rest = content;
    while let Some(pos) = rest.find("[[secret:") {
        let after = &rest[pos + "[[secret:".len()..];
        let Some(end) = after.find("]]") else {
            break;
        };
        let name = after[..end].trim();
        if !name.is_empty() && seen.insert(name.to_lowercase()) {
            out.push(name.to_owned());
        }
        rest = &after[end + 2..];
    }

    out
}

/// Computes a compact line-level unified diff with 2-line context windows around changes.
pub fn compute_line_diff(old_text: &str, new_text: &str) -> Vec<WikiDiffLine> {
    let old_lines: Vec<&str> = old_text.lines().collect();
    let new_lines: Vec<&str> = new_text.lines().collect();

    if old_lines.is_empty() {
        return new_lines
            .into_iter()
            .map(|l| WikiDiffLine {
                kind: DiffLineKind::Added,
                text: l.to_owned(),
            })
            .collect();
    }
    if new_lines.is_empty() {
        return old_lines
            .into_iter()
            .map(|l| WikiDiffLine {
                kind: DiffLineKind::Removed,
                text: l.to_owned(),
            })
            .collect();
    }

    // Trim common prefix and suffix to keep LCS fast even for long Markdown documents.
    let mut prefix = 0usize;
    while prefix < old_lines.len()
        && prefix < new_lines.len()
        && old_lines[prefix] == new_lines[prefix]
    {
        prefix += 1;
    }
    let mut suffix = 0usize;
    while suffix + prefix < old_lines.len()
        && suffix + prefix < new_lines.len()
        && old_lines[old_lines.len() - 1 - suffix] == new_lines[new_lines.len() - 1 - suffix]
    {
        suffix += 1;
    }

    let old_mid = &old_lines[prefix..old_lines.len() - suffix];
    let new_mid = &new_lines[prefix..new_lines.len() - suffix];

    let mut full: Vec<WikiDiffLine> = Vec::with_capacity(old_lines.len() + new_lines.len());
    for &l in &old_lines[..prefix] {
        full.push(WikiDiffLine {
            kind: DiffLineKind::Context,
            text: l.to_owned(),
        });
    }

    // Fall back to direct replace when middle block is huge (> 800 lines) to bound O(M*N).
    if old_mid.len().saturating_mul(new_mid.len()) > 250_000 {
        for &l in old_mid {
            full.push(WikiDiffLine {
                kind: DiffLineKind::Removed,
                text: l.to_owned(),
            });
        }
        for &l in new_mid {
            full.push(WikiDiffLine {
                kind: DiffLineKind::Added,
                text: l.to_owned(),
            });
        }
    } else {
        let m = old_mid.len();
        let n = new_mid.len();
        let mut dp = vec![vec![0u32; n + 1]; m + 1];
        for i in (0..m).rev() {
            for j in (0..n).rev() {
                dp[i][j] = if old_mid[i] == new_mid[j] {
                    dp[i + 1][j + 1] + 1
                } else {
                    dp[i + 1][j].max(dp[i][j + 1])
                };
            }
        }
        let (mut i, mut j) = (0usize, 0usize);
        while i < m && j < n {
            if old_mid[i] == new_mid[j] {
                full.push(WikiDiffLine {
                    kind: DiffLineKind::Context,
                    text: old_mid[i].to_owned(),
                });
                i += 1;
                j += 1;
            } else if dp[i + 1][j] >= dp[i][j + 1] {
                full.push(WikiDiffLine {
                    kind: DiffLineKind::Removed,
                    text: old_mid[i].to_owned(),
                });
                i += 1;
            } else {
                full.push(WikiDiffLine {
                    kind: DiffLineKind::Added,
                    text: new_mid[j].to_owned(),
                });
                j += 1;
            }
        }
        while i < m {
            full.push(WikiDiffLine {
                kind: DiffLineKind::Removed,
                text: old_mid[i].to_owned(),
            });
            i += 1;
        }
        while j < n {
            full.push(WikiDiffLine {
                kind: DiffLineKind::Added,
                text: new_mid[j].to_owned(),
            });
            j += 1;
        }
    }

    for &l in &old_lines[old_lines.len() - suffix..] {
        full.push(WikiDiffLine {
            kind: DiffLineKind::Context,
            text: l.to_owned(),
        });
    }

    // Keep only changed lines plus 2 lines of surrounding context.
    let mut keep = vec![false; full.len()];
    for (idx, line) in full.iter().enumerate() {
        if line.kind != DiffLineKind::Context {
            let start = idx.saturating_sub(2);
            let end = (idx + 3).min(full.len());
            for slot in &mut keep[start..end] {
                *slot = true;
            }
        }
    }

    let mut compact = Vec::new();
    let mut skipping = false;
    for (idx, line) in full.into_iter().enumerate() {
        if keep[idx] {
            if skipping && !compact.is_empty() {
                compact.push(WikiDiffLine {
                    kind: DiffLineKind::Context,
                    text: "···".to_owned(),
                });
            }
            skipping = false;
            compact.push(line);
        } else {
            skipping = true;
        }
    }
    compact
}

fn collect_markdown_files(root: &Path) -> Result<Vec<(String, PathBuf)>> {
    let mut out = Vec::new();
    collect_markdown_recursive(root, root, &mut out)?;
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

fn collect_markdown_recursive(
    root: &Path,
    dir: &Path,
    out: &mut Vec<(String, PathBuf)>,
) -> Result<()> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Ok(());
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str.starts_with('.') {
            continue;
        }
        if path.is_dir() {
            collect_markdown_recursive(root, &path, out)?;
        } else if path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("md"))
            && let Ok(rel) = path.strip_prefix(root)
        {
            let rel_str = rel.to_string_lossy().replace('\\', "/");
            out.push((rel_str, path));
        }
    }
    Ok(())
}

fn open_fts_conn(path: &Path) -> Result<Connection> {
    let conn = Connection::open(path)?;
    conn.execute_batch(
        "PRAGMA busy_timeout = 5000;
         PRAGMA journal_mode = WAL;
         CREATE TABLE IF NOT EXISTS wiki_docs_meta (
             rel_path TEXT PRIMARY KEY,
             title TEXT NOT NULL,
             tags TEXT NOT NULL,
             body TEXT NOT NULL,
             mtime INTEGER NOT NULL,
             byte_len INTEGER NOT NULL
         );
         CREATE VIRTUAL TABLE IF NOT EXISTS wiki_docs_fts USING fts5(
             rel_path UNINDEXED,
             title,
             tags,
             body,
             tokenize='unicode61'
         );",
    )?;
    Ok(conn)
}

fn sync_fts_index(
    root: &Path,
    rows: &[(String, String, String, String, u64, usize)],
) -> Result<()> {
    let conn = open_fts_conn(&root.join(INDEX_DB_FILE))?;
    let mut existing: HashMap<String, (u64, usize)> = HashMap::new();
    {
        let mut stmt = conn.prepare("SELECT rel_path, mtime, byte_len FROM wiki_docs_meta")?;
        let mapped = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                (row.get::<_, i64>(1)? as u64, row.get::<_, i64>(2)? as usize),
            ))
        })?;
        for item in mapped.flatten() {
            existing.insert(item.0, item.1);
        }
    }

    let current_paths: HashSet<&str> = rows.iter().map(|r| r.0.as_str()).collect();
    let has_deletions = existing
        .keys()
        .any(|old_path| !current_paths.contains(old_path.as_str()));
    let has_upserts = rows.iter().any(|(rel_path, _, _, _, mtime, byte_len)| {
        existing.get(rel_path) != Some(&(*mtime, *byte_len))
    });
    if !has_deletions && !has_upserts {
        return Ok(());
    }

    let tx = conn.unchecked_transaction()?;

    for old_path in existing.keys() {
        if !current_paths.contains(old_path.as_str()) {
            tx.execute(
                "DELETE FROM wiki_docs_meta WHERE rel_path = ?1",
                params![old_path],
            )?;
            tx.execute(
                "DELETE FROM wiki_docs_fts WHERE rel_path = ?1",
                params![old_path],
            )?;
        }
    }

    for (rel_path, title, tags, body, mtime, byte_len) in rows {
        if existing.get(rel_path) == Some(&(*mtime, *byte_len)) {
            continue;
        }
        tx.execute(
            "INSERT INTO wiki_docs_meta (rel_path, title, tags, body, mtime, byte_len)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(rel_path) DO UPDATE SET
               title = excluded.title,
               tags = excluded.tags,
               body = excluded.body,
               mtime = excluded.mtime,
               byte_len = excluded.byte_len",
            params![rel_path, title, tags, body, *mtime as i64, *byte_len as i64],
        )?;
        tx.execute(
            "DELETE FROM wiki_docs_fts WHERE rel_path = ?1",
            params![rel_path],
        )?;
        tx.execute(
            "INSERT INTO wiki_docs_fts (rel_path, title, tags, body) VALUES (?1, ?2, ?3, ?4)",
            params![rel_path, title, tags, body],
        )?;
    }

    tx.commit()?;
    Ok(())
}

fn build_fts_query(raw: &str) -> Option<String> {
    let tokens: Vec<String> = raw
        .split(|c: char| !c.is_alphanumeric() && c != '_' && c != '-')
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(|t| format!("\"{}\"*", t.replace('"', "")))
        .collect();
    if tokens.is_empty() {
        None
    } else {
        Some(tokens.join(" AND "))
    }
}

fn build_link_lookup(summaries: &[WikiDocumentSummary]) -> HashMap<String, usize> {
    let mut map = HashMap::new();
    for (idx, doc) in summaries.iter().enumerate() {
        let rel_lower = doc.rel_path.to_lowercase();
        map.entry(rel_lower.clone()).or_insert(idx);
        if let Some(no_ext) = rel_lower.strip_suffix(".md") {
            map.entry(no_ext.to_owned()).or_insert(idx);
        }
        let stem = file_stem_title(&doc.rel_path).to_lowercase();
        map.entry(stem).or_insert(idx);
        map.entry(doc.title.trim().to_lowercase()).or_insert(idx);
    }
    map
}

fn resolve_link_target<'a>(map: &'a HashMap<String, usize>, raw: &str) -> Option<&'a usize> {
    let cleaned = raw
        .trim()
        .replace('\\', "/")
        .trim_start_matches("./")
        .trim_start_matches('/')
        .to_lowercase();
    if cleaned.is_empty() {
        return None;
    }
    map.get(&cleaned)
        .or_else(|| cleaned.strip_suffix(".md").and_then(|k| map.get(k)))
        .or_else(|| {
            cleaned.rsplit('/').next().and_then(|file| {
                map.get(file)
                    .or_else(|| file.strip_suffix(".md").and_then(|stem| map.get(stem)))
            })
        })
}

fn section_sort_rank(section: WikiSection) -> u8 {
    match section {
        WikiSection::Raw => 0,
        WikiSection::Wiki => 1,
        WikiSection::Meta => 2,
    }
}

fn unquote_yaml(s: &str) -> String {
    s.trim()
        .trim_matches(|c| matches!(c, '"' | '\''))
        .trim()
        .to_owned()
}

fn parse_yaml_inline_list(val: &str) -> Vec<String> {
    val.trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .split([',', '，'])
        .map(unquote_yaml)
        .filter(|s| !s.is_empty())
        .collect()
}

fn first_h1_heading(content: &str) -> Option<String> {
    for line in strip_frontmatter(content).lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("# ") {
            let heading = rest.trim();
            if !heading.is_empty() {
                return Some(heading.to_owned());
            }
        }
    }
    None
}

fn strip_frontmatter(content: &str) -> &str {
    let trimmed = content.trim_start_matches('\u{feff}');
    let Some(rest) = trimmed
        .strip_prefix("---\n")
        .or_else(|| trimmed.strip_prefix("---\r\n"))
    else {
        return trimmed;
    };
    let mut offset = 0usize;
    for line in rest.split_inclusive('\n') {
        offset += line.len();
        if line.trim() == "---" {
            return &rest[offset..];
        }
    }
    trimmed
}

fn first_body_preview(content: &str, max_chars: usize) -> String {
    for line in strip_frontmatter(content).lines() {
        let t = line.trim().trim_start_matches(['#', '>', '-', '*', ' ']).trim();
        if !t.is_empty() {
            return t.chars().take(max_chars).collect();
        }
    }
    String::new()
}

fn file_stem_title(rel_path: &str) -> String {
    Path::new(rel_path)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| rel_path.to_owned())
}

fn format_unix_date(secs: u64) -> String {
    chrono::DateTime::from_timestamp(secs as i64, 0)
        .map(|dt| dt.with_timezone(&Local).format("%Y-%m-%d").to_string())
        .unwrap_or_default()
}

fn slugify_filename(title: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in title.chars() {
        if ch.is_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
        if out.chars().count() >= 36 {
            break;
        }
    }
    let cleaned = out.trim_matches('-').to_owned();
    if cleaned.is_empty() {
        "note".to_owned()
    } else {
        cleaned
    }
}

fn collapse_snippet(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn extract_match_snippet(body: &str, query: &str, max_chars: usize) -> String {
    let body_clean = strip_frontmatter(body);
    let q_lower = query.to_lowercase();
    for line in body_clean.lines() {
        if line.to_lowercase().contains(&q_lower) {
            return collapse_snippet(line).chars().take(max_chars).collect();
        }
    }
    first_body_preview(body, max_chars)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bootstraps_wiki_indexes_fts_and_resolves_backlinks() {
        let dir = tempfile::tempdir().unwrap();
        ensure_wiki_layout(dir.path()).unwrap();

        let raw_rel = create_raw_capture(
            dir.path(),
            "MySQL 连接池排查",
            "线上连接池耗尽，最终调大 max_connections 并使用 secret://prod-mysql 凭据排查。",
        )
        .unwrap();
        assert!(raw_rel.starts_with("raw/"));

        write_wiki_document(
            dir.path(),
            "wiki/mysql-tuning.md",
            "---\ntitle: \"MySQL 调优手册\"\ntags: [mysql, db]\nsources: [\"raw/mysql.md\"]\n---\n\n# MySQL 调优手册\n\n参考 [[连接池架构]] 并用 secret://prod-mysql 登录排查。\n",
            false,
        )
        .unwrap();
        write_wiki_document(
            dir.path(),
            "wiki/pool-arch.md",
            "---\ntitle: \"连接池架构\"\ntags: [db]\n---\n\n# 连接池架构\n\nHikariCP 核心参数说明。\n",
            false,
        )
        .unwrap();

        let docs = list_wiki_documents(dir.path()).unwrap();
        let pool_doc = read_wiki_document(dir.path(), "wiki/pool-arch.md", &docs).unwrap();
        assert_eq!(pool_doc.backlinks.len(), 1);
        assert_eq!(pool_doc.backlinks[0].rel_path, "wiki/mysql-tuning.md");

        let mysql_doc = read_wiki_document(dir.path(), "wiki/mysql-tuning.md", &docs).unwrap();
        assert_eq!(mysql_doc.resolved_outgoing.len(), 1);
        assert_eq!(mysql_doc.secret_refs, vec!["prod-mysql"]);

        let hits = search_wiki(dir.path(), "连接池", 10).unwrap();
        assert!(!hits.is_empty());
        assert!(hits.iter().any(|h| h.rel_path == "wiki/mysql-tuning.md"));
    }

    #[test]
    fn secret_lint_blocks_plaintext_keys_but_allows_placeholders() {
        let safe = "DB_PASS=secret://prod-pg\nAPI_KEY=op://vault/openai/key\nTOKEN=********";
        assert!(scan_plaintext_secrets(safe).is_empty());

        let unsafe_md = "token: ghp_1234567890abcdef1234567890\npassword: MySuperSecret99";
        let warns = scan_plaintext_secrets(unsafe_md);
        assert!(warns.len() >= 2);
    }

    #[test]
    fn staging_mirror_ignores_raw_mutations_and_produces_clean_proposals() {
        let real = tempfile::tempdir().unwrap();
        let stage_base = tempfile::tempdir().unwrap();
        ensure_wiki_layout(real.path()).unwrap();
        let raw_path = create_raw_capture(real.path(), "原始笔记", "内容 A").unwrap();

        let staging = prepare_staging_mirror(real.path(), stage_base.path()).unwrap();
        // Attempt unauthorized edit to raw/ -> must be ignored!
        fs::write(staging.join(&raw_path), "TAMPERED").unwrap();
        // Legitimate AI edit to wiki/ & index.md -> must appear in proposals.
        fs::write(
            staging.join("wiki/summary.md"),
            "# 汇总\n\n由 AI 编译。\n",
        )
        .unwrap();

        let proposals = collect_staging_proposals(real.path(), &staging).unwrap();
        assert_eq!(proposals.len(), 1);
        assert_eq!(proposals[0].rel_path, "wiki/summary.md");
        assert_eq!(proposals[0].kind, WikiChangeKind::Create);
        assert!(proposals[0].secret_warnings.is_empty());

        apply_proposal(real.path(), &proposals[0]).unwrap();
        assert!(real.path().join("wiki/summary.md").exists());
        // Original raw file remained untouched!
        assert!(fs::read_to_string(real.path().join(&raw_path)).unwrap().contains("内容 A"));
    }

    #[test]
    fn auto_cluster_prompt_includes_raw_path_clustering_rules_and_secret_guard() {
        let prompt = build_wiki_auto_cluster_prompt(
            "raw/2026-12-27-workhub.md",
            Some("WorkHub"),
            "架构重构讨论",
            &["prod-mysql".to_owned()],
        );
        assert!(prompt.contains("raw/2026-12-27-workhub.md"));
        assert!(prompt.contains("自动聚类"));
        assert!(prompt.contains("归并更新"));
        assert!(prompt.contains("prod-mysql"));
        assert!(prompt.contains("WorkHub"));
    }

    #[test]
    fn resolves_markdown_hrefs_and_rewrites_wikilinks_outside_code() {
        let dir = tempfile::tempdir().unwrap();
        ensure_wiki_layout(dir.path()).unwrap();
        write_wiki_document(
            dir.path(),
            "wiki/workhub/需求池.md",
            "---\ntitle: \"WorkHub 需求池\"\n---\n\n# WorkHub 需求池\n",
            false,
        )
        .unwrap();
        write_wiki_document(
            dir.path(),
            "raw/2026-12-27-note.md",
            "# 原始素材\n",
            false,
        )
        .unwrap();
        let docs = list_wiki_documents(dir.path()).unwrap();

        assert_eq!(
            resolve_wiki_href("wiki/workhub/需求池.md", Some("index.md"), &docs).as_deref(),
            Some("wiki/workhub/需求池.md")
        );
        assert_eq!(
            resolve_wiki_href("./wiki/workhub/%E9%9C%80%E6%B1%82%E6%B1%A0.md#top", Some("index.md"), &docs)
                .as_deref(),
            Some("wiki/workhub/需求池.md")
        );
        assert_eq!(
            resolve_wiki_href("aio-wiki://WorkHub%20%E9%9C%80%E6%B1%82%E6%B1%A0", Some("index.md"), &docs)
                .as_deref(),
            Some("wiki/workhub/需求池.md")
        );
        assert_eq!(
            resolve_wiki_href("../../raw/2026-12-27-note.md", Some("wiki/workhub/需求池.md"), &docs)
                .as_deref(),
            Some("raw/2026-12-27-note.md")
        );

        let rewritten = render_wiki_markdown_links(
            "参考 [[WorkHub 需求池]] 与 [[wiki/workhub/需求池|需求汇总]] 和 `[[不改代码]]`\n```\n[[也不改代码块]]\n```\n",
        );
        assert!(rewritten.contains("[WorkHub 需求池](aio-wiki://WorkHub%20%E9%9C%80%E6%B1%82%E6%B1%A0)"));
        assert!(rewritten.contains("[需求汇总](aio-wiki://wiki/workhub/%E9%9C%80%E6%B1%82%E6%B1%A0)"));
        assert!(rewritten.contains("`[[不改代码]]`"));
        assert!(rewritten.contains("[[也不改代码块]]"));
    }

    #[test]
    fn separates_and_recomposes_wiki_title_and_body_without_duplicating_h1() {
        assert_eq!(sanitize_wiki_title("# **已录入需求池：**"), "已录入需求池");

        let raw = "---\ntitle: \"WorkHub 需求池\"\ntype: wiki\ntags: [workhub]\n---\n\n# WorkHub 需求池\n\n## 概述\n正文内容。\n";
        let body = extract_wiki_body_without_title(raw, "WorkHub 需求池");
        assert_eq!(body, "## 概述\n正文内容。\n");

        let updated = compose_wiki_document_with_title(
            Some(raw),
            "WorkHub 需求池管理",
            "## 概述\n更新后的正文。",
        );
        assert!(updated.contains("title: \"WorkHub 需求池管理\""));
        assert!(updated.contains("tags: [workhub]"));
        assert!(updated.contains("# WorkHub 需求池管理\n\n## 概述\n更新后的正文。"));
        assert_eq!(updated.matches("# WorkHub 需求池管理").count(), 1);

        let dir = tempfile::tempdir().unwrap();
        let rel = create_raw_capture(
            dir.path(),
            "Bot 权限继承设计：",
            "# Bot 权限继承设计\n\n## 背景\n细节说明。",
        )
        .unwrap();
        let saved = fs::read_to_string(dir.path().join(rel)).unwrap();
        assert!(saved.contains("title: \"Bot 权限继承设计\""));
        assert_eq!(saved.matches("# Bot 权限继承设计").count(), 1);
    }
}
