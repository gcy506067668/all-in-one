//! Native pure-Rust Mermaid diagram renderer and GPUI card component.
//!
//! Uses `mermaid-rs-renderer` for parsing/layout/SVG generation and GPUI's built-in
//! `SvgRenderer` (which loads system fonts including CJK fallbacks) for HiDPI rasterization.

use std::collections::{HashMap, VecDeque};
use std::collections::hash_map::DefaultHasher;
use std::hash::Hasher as _;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use aio_workbench::UiThemeMode;
use gpui::{
    AnyElement, ClipboardItem, Context, FontWeight, InteractiveElement, IntoElement, ObjectFit,
    ParentElement, RenderImage, SharedString, StatefulInteractiveElement, Styled, StyledImage as _,
    SvgRenderer, div, prelude::FluentBuilder as _, px,
};
use mermaid_rs_renderer::{
    DiagramKind, LayoutConfig, Theme as MermaidTheme, compute_layout, measure_svg_dimensions,
    parse_mermaid, render_svg,
};

use crate::theme::{
    ACCENT_AMBER, ACCENT_BLUE, ACCENT_BLUE_BG, ACCENT_BLUE_BORDER, ACCENT_GREEN, BG_CARD, BG_HOVER,
    BG_INPUT, BG_PANEL, BORDER_STRONG, BORDER_SUBTLE, IconName, RADIUS_MD, RADIUS_SM, TEXT_MUTED,
    TEXT_PRIMARY, TEXT_SECONDARY, active_theme_mode, c, icon, text_caption, text_micro, tip,
};

const MAX_RENDER_CACHE_ENTRIES: usize = 64;
const MAX_VIEW_STATE_ENTRIES: usize = 128;
const MAX_TEXTURE_EDGE_PX: f32 = 4096.0;
/// `gpui::SvgRenderer::render_single_frame` internally multiplies the passed scale by 2.0
/// (`SMOOTH_SVG_SCALE_FACTOR`). Accounting for it avoids 4x (16x area) double-rasterization.
const GPUI_SVG_INTERNAL_SCALE: f32 = 2.0;
const FIT_MAX_HEIGHT_PX: f32 = 640.0;
const ZOOM_STEPS: &[f32] = &[0.75, 1.0, 1.25, 1.5, 2.0];

const AIO_MERMAID_FONT_FAMILY: &str = "Inter, \"Segoe UI\", \"Microsoft YaHei\", \"PingFang SC\", \"Noto Sans CJK SC\", \"WenQuanYi Micro Hei\", \"DejaVu Sans\", sans-serif";

#[derive(Debug, Clone)]
pub struct CompiledMermaidSvg {
    pub svg: String,
    pub width: f32,
    pub height: f32,
    pub kind_label: &'static str,
}

#[derive(Clone)]
struct RenderedMermaid {
    image: Arc<RenderImage>,
    width: f32,
    height: f32,
    kind_label: &'static str,
}

#[derive(Clone)]
enum MermaidRenderOutcome {
    Ready(RenderedMermaid),
    Failed(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct RenderCacheKey {
    code_hash: u64,
    code_len: usize,
    is_light: bool,
}

#[derive(Debug, Clone, Copy, Default)]
struct MermaidViewState {
    show_source: bool,
    /// `None` = Fit container width (never upscaling small diagrams past 100%).
    /// `Some(scale)` = Explicit scrollable scale relative to natural SVG dimensions.
    zoom: Option<f32>,
    copied_until: Option<Instant>,
}

#[derive(Default)]
struct BoundedMermaidCache {
    entries: HashMap<RenderCacheKey, MermaidRenderOutcome>,
    order: VecDeque<RenderCacheKey>,
}

impl BoundedMermaidCache {
    fn get(&self, key: &RenderCacheKey) -> Option<MermaidRenderOutcome> {
        self.entries.get(key).cloned()
    }

    fn insert(
        &mut self,
        key: RenderCacheKey,
        outcome: MermaidRenderOutcome,
    ) -> Vec<Arc<RenderImage>> {
        let mut evicted = Vec::new();
        if let Some(prev) = self.entries.insert(key, outcome) {
            if let MermaidRenderOutcome::Ready(r) = prev {
                evicted.push(r.image);
            }
            return evicted;
        }
        self.order.push_back(key);
        while self.entries.len() > MAX_RENDER_CACHE_ENTRIES {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            if let Some(MermaidRenderOutcome::Ready(r)) = self.entries.remove(&oldest) {
                evicted.push(r.image);
            }
        }
        evicted
    }
}

static RENDER_CACHE: LazyLock<Mutex<BoundedMermaidCache>> =
    LazyLock::new(|| Mutex::new(BoundedMermaidCache::default()));

static VIEW_STATES: LazyLock<Mutex<HashMap<u64, MermaidViewState>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn hash_value<T: std::hash::Hash>(val: &T) -> u64 {
    let mut hasher = DefaultHasher::new();
    val.hash(&mut hasher);
    hasher.finish()
}

fn diagram_kind_label(kind: DiagramKind) -> &'static str {
    match kind {
        DiagramKind::Flowchart => "流程图",
        DiagramKind::Class => "类图",
        DiagramKind::State => "状态图",
        DiagramKind::Sequence => "时序图",
        DiagramKind::Er => "ER 图",
        DiagramKind::Pie => "饼图",
        DiagramKind::Mindmap => "思维导图",
        DiagramKind::Journey => "用户旅程图",
        DiagramKind::Timeline => "时间线",
        DiagramKind::Gantt => "甘特图",
        DiagramKind::Requirement => "需求图",
        DiagramKind::GitGraph => "Git 分支图",
        DiagramKind::C4 => "C4 架构图",
        DiagramKind::Sankey => "桑基图",
        DiagramKind::Quadrant => "象限图",
        DiagramKind::ZenUML => "ZenUML",
        DiagramKind::Block => "块图",
        DiagramKind::Packet => "数据包图",
        DiagramKind::Kanban => "看板图",
        DiagramKind::Architecture => "架构图",
        DiagramKind::Radar => "雷达图",
        DiagramKind::Treemap => "矩形树图",
        DiagramKind::XYChart => "XY 图表",
    }
}

/// Builds a Mermaid theme aligned with AIO's Islands Dark or Daylight Light palette.
pub fn aio_mermaid_theme(mode: UiThemeMode) -> MermaidTheme {
    match mode {
        UiThemeMode::Dark => {
            let mut theme = MermaidTheme::dark();
            theme.font_family = AIO_MERMAID_FONT_FAMILY.to_owned();
            theme.font_size = 13.5;
            theme.background = "#16181D".to_owned();
            theme.primary_color = "#232731".to_owned();
            theme.primary_text_color = "#E8ECF4".to_owned();
            theme.primary_border_color = "#4A5670".to_owned();
            theme.secondary_color = "#2A303D".to_owned();
            theme.tertiary_color = "#1C2029".to_owned();
            theme.line_color = "#7D8BA8".to_owned();
            theme.edge_label_background = "#1D2028".to_owned();
            theme.cluster_background = "#1B1E26".to_owned();
            theme.cluster_border = "#384154".to_owned();
            theme.text_color = "#E2E7F0".to_owned();
            theme.sequence_actor_fill = "#232731".to_owned();
            theme.sequence_actor_border = "#4A5670".to_owned();
            theme.sequence_actor_line = "#64748B".to_owned();
            theme.sequence_note_fill = "#2B2838".to_owned();
            theme.sequence_note_border = "#5B537A".to_owned();
            theme.sequence_activation_fill = "#2C3548".to_owned();
            theme.sequence_activation_border = "#528BFF".to_owned();
            theme.pie_title_text_color = "#E8ECF4".to_owned();
            theme.pie_section_text_color = "#F8FAFC".to_owned();
            theme.pie_legend_text_color = "#D5DCE8".to_owned();
            theme.pie_stroke_color = "#16181D".to_owned();
            theme.pie_outer_stroke_color = "#384154".to_owned();
            theme
        }
        UiThemeMode::Light => {
            let mut theme = MermaidTheme::modern();
            theme.font_family = AIO_MERMAID_FONT_FAMILY.to_owned();
            theme.font_size = 13.5;
            theme.background = "#F8FAFC".to_owned();
            theme.primary_color = "#FFFFFF".to_owned();
            theme.primary_text_color = "#1E2433".to_owned();
            theme.primary_border_color = "#94A3B8".to_owned();
            theme.secondary_color = "#EEF2F7".to_owned();
            theme.tertiary_color = "#F1F5F9".to_owned();
            theme.line_color = "#64748B".to_owned();
            theme.edge_label_background = "#F8FAFC".to_owned();
            theme.cluster_background = "#F1F5F9".to_owned();
            theme.cluster_border = "#CBD5E1".to_owned();
            theme.text_color = "#1E2433".to_owned();
            theme
        }
    }
}

fn mermaid_raster_scale(max_edge: f32) -> f32 {
    let max_logical_edge = MAX_TEXTURE_EDGE_PX / GPUI_SVG_INTERNAL_SCALE;
    (max_logical_edge / max_edge.max(1.0)).clamp(0.25, 1.0)
}

/// Compiles Mermaid source into themed SVG and natural logical dimensions.
pub fn compile_mermaid_svg(code: &str, mode: UiThemeMode) -> Result<CompiledMermaidSvg, String> {
    let trimmed = code.trim();
    if trimmed.is_empty() {
        return Err("Mermaid 代码块为空".to_owned());
    }
    let compiled = catch_unwind(AssertUnwindSafe(|| -> Result<CompiledMermaidSvg, String> {
        let parsed = parse_mermaid(trimmed).map_err(|err| err.to_string())?;
        let kind_label = diagram_kind_label(parsed.graph.kind);
        let theme = aio_mermaid_theme(mode);
        let config = LayoutConfig::default();
        let layout = compute_layout(&parsed.graph, &theme, &config);
        let dims = measure_svg_dimensions(&layout, &config, None);
        let svg = render_svg(&layout, &theme, &config);

        let width = if dims.width.is_finite() && dims.width > 1.0 {
            dims.width
        } else {
            480.0
        };
        let height = if dims.height.is_finite() && dims.height > 1.0 {
            dims.height
        } else {
            240.0
        };

        Ok(CompiledMermaidSvg {
            svg,
            width,
            height,
            kind_label,
        })
    }));
    match compiled {
        Ok(res) => res,
        Err(_) => Err("Mermaid 渲染器内部异常，已回退源码视图".to_owned()),
    }
}

fn get_or_render(
    code: &str,
    mode: UiThemeMode,
    svg_renderer: &SvgRenderer,
) -> (MermaidRenderOutcome, Vec<Arc<RenderImage>>) {
    let key = RenderCacheKey {
        code_hash: hash_value(&code),
        code_len: code.len(),
        is_light: mode == UiThemeMode::Light,
    };

    if let Ok(cache) = RENDER_CACHE.lock()
        && let Some(hit) = cache.get(&key)
    {
        return (hit, Vec::new());
    }

    let outcome = match compile_mermaid_svg(code, mode) {
        Ok(compiled) => {
            let max_edge = compiled.width.max(compiled.height).max(1.0);
            let raster_scale = mermaid_raster_scale(max_edge);
            match svg_renderer.render_single_frame(compiled.svg.as_bytes(), raster_scale) {
                Ok(image) => MermaidRenderOutcome::Ready(RenderedMermaid {
                    image,
                    width: compiled.width,
                    height: compiled.height,
                    kind_label: compiled.kind_label,
                }),
                Err(err) => MermaidRenderOutcome::Failed(format!("SVG 光栅化失败: {err}")),
            }
        }
        Err(err) => MermaidRenderOutcome::Failed(err),
    };

    let evicted = if let Ok(mut cache) = RENDER_CACHE.lock() {
        cache.insert(key, outcome.clone())
    } else {
        Vec::new()
    };

    (outcome, evicted)
}

fn read_view_state(state_key: u64) -> MermaidViewState {
    VIEW_STATES
        .lock()
        .ok()
        .and_then(|map| map.get(&state_key).copied())
        .unwrap_or_default()
}

fn update_view_state(state_key: u64, f: impl FnOnce(&mut MermaidViewState)) {
    if let Ok(mut map) = VIEW_STATES.lock() {
        if map.len() >= MAX_VIEW_STATE_ENTRIES && !map.contains_key(&state_key) {
            map.clear();
        }
        let entry = map.entry(state_key).or_default();
        f(entry);
    }
}

fn step_zoom(current: Option<f32>, direction: i8) -> Option<f32> {
    let cur = current.unwrap_or(1.0);
    if direction > 0 {
        let next = ZOOM_STEPS
            .iter()
            .copied()
            .find(|&z| z > cur + 0.01)
            .unwrap_or(*ZOOM_STEPS.last().unwrap());
        Some(next)
    } else {
        ZOOM_STEPS
            .iter()
            .rev()
            .copied()
            .find(|&z| z < cur - 0.01)
    }
}

/// Renders an interactive Mermaid diagram card (with diagram/source toggle, zoom, and copy)
/// usable from any GPUI view (`AioApp`, `CodeView`, `VaultView`, modals, etc.).
pub fn render_mermaid_card<V: 'static>(
    card_id: impl Into<SharedString>,
    source: &str,
    cx: &mut Context<V>,
) -> AnyElement {
    let card_id: SharedString = card_id.into();
    let trimmed = source.trim();
    let mode = active_theme_mode();
    let svg_renderer = cx.svg_renderer();
    let (outcome, evicted_images) = get_or_render(trimmed, mode, &svg_renderer);
    for img in evicted_images {
        cx.drop_image(img, None);
    }

    let state_key = hash_value(&(card_id.as_ref(), hash_value(&trimmed)));
    let view_state = read_view_state(state_key);
    let is_copied = view_state
        .copied_until
        .is_some_and(|until| Instant::now() < until);

    let (kind_label, render_error) = match &outcome {
        MermaidRenderOutcome::Ready(r) => (Some(r.kind_label), None),
        MermaidRenderOutcome::Failed(err) => (None, Some(err.clone())),
    };
    let showing_source = view_state.show_source || render_error.is_some();

    let copy_text = trimmed.to_owned();
    let zoom_label = match view_state.zoom {
        None => "适应".to_owned(),
        Some(z) => format!("{}%", (z * 100.0).round() as i32),
    };

    let diagram_surface_bg = match mode {
        UiThemeMode::Dark => gpui::rgb(0x16181D),
        UiThemeMode::Light => gpui::rgb(0xF8FAFC),
    };

    let id_prefix = card_id.clone();

    div()
        .id(card_id.clone())
        .w_full()
        .min_w_0()
        .my_1()
        .rounded(px(RADIUS_MD))
        .bg(c(BG_PANEL))
        .border_1()
        .border_color(c(BORDER_SUBTLE))
        .overflow_hidden()
        .flex()
        .flex_col()
        // Header toolbar
        .child(
            div()
                .h(px(32.0))
                .px_3()
                .bg(c(BG_CARD))
                .border_b_1()
                .border_color(c(BORDER_SUBTLE))
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .child(icon(IconName::GitBranch, 12.5).text_color(c(ACCENT_BLUE)))
                        .child(
                            div()
                                .text_size(text_caption())
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(c(TEXT_PRIMARY))
                                .child("Mermaid"),
                        )
                        .when_some(kind_label, |row, label| {
                            row.child(
                                div()
                                    .px_1p5()
                                    .py(px(1.0))
                                    .rounded(px(RADIUS_SM))
                                    .bg(c(BG_INPUT))
                                    .border_1()
                                    .border_color(c(BORDER_SUBTLE))
                                    .text_size(text_micro())
                                    .text_color(c(TEXT_SECONDARY))
                                    .child(label),
                            )
                        })
                        .when(render_error.is_some(), |row| {
                            row.child(
                                div()
                                    .px_1p5()
                                    .py(px(1.0))
                                    .rounded(px(RADIUS_SM))
                                    .bg(c(BG_INPUT))
                                    .text_size(text_micro())
                                    .text_color(c(ACCENT_AMBER))
                                    .child("解析失败 · 已显示源码"),
                            )
                        }),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .gap_1()
                        // Zoom controls (only when diagram is visible)
                        .when(!showing_source, |bar| {
                            bar.child(
                                div()
                                    .id(SharedString::from(format!("{id_prefix}-zoom-out")))
                                    .h(px(22.0))
                                    .px_1p5()
                                    .rounded(px(RADIUS_SM))
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .hover(|s| s.bg(c(BG_HOVER)))
                                    .tooltip(tip("缩小"))
                                    .on_click(cx.listener(move |_, _, _, cx| {
                                        update_view_state(state_key, |st| {
                                            st.zoom = step_zoom(st.zoom, -1);
                                        });
                                        cx.notify();
                                    }))
                                    .child(icon(IconName::Minus, 11.0).text_color(c(TEXT_SECONDARY))),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!("{id_prefix}-zoom-reset")))
                                    .h(px(22.0))
                                    .px_1p5()
                                    .rounded(px(RADIUS_SM))
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .bg(if view_state.zoom.is_some() {
                                        c(ACCENT_BLUE_BG)
                                    } else {
                                        c(BG_INPUT)
                                    })
                                    .border_1()
                                    .border_color(if view_state.zoom.is_some() {
                                        c(ACCENT_BLUE_BORDER)
                                    } else {
                                        c(BORDER_SUBTLE)
                                    })
                                    .hover(|s| s.border_color(c(BORDER_STRONG)))
                                    .text_size(text_micro())
                                    .text_color(if view_state.zoom.is_some() {
                                        c(ACCENT_BLUE)
                                    } else {
                                        c(TEXT_SECONDARY)
                                    })
                                    .tooltip(tip("切换适应宽度 / 100% 原始比例"))
                                    .on_click(cx.listener(move |_, _, _, cx| {
                                        update_view_state(state_key, |st| {
                                            st.zoom = match st.zoom {
                                                None => Some(1.0),
                                                Some(_) => None,
                                            };
                                        });
                                        cx.notify();
                                    }))
                                    .child(zoom_label),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!("{id_prefix}-zoom-in")))
                                    .h(px(22.0))
                                    .px_1p5()
                                    .rounded(px(RADIUS_SM))
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .hover(|s| s.bg(c(BG_HOVER)))
                                    .tooltip(tip("放大"))
                                    .on_click(cx.listener(move |_, _, _, cx| {
                                        update_view_state(state_key, |st| {
                                            st.zoom = step_zoom(st.zoom, 1);
                                        });
                                        cx.notify();
                                    }))
                                    .child(icon(IconName::Plus, 11.0).text_color(c(TEXT_SECONDARY))),
                            )
                        })
                        // Diagram / Source toggle (when diagram succeeded)
                        .when(render_error.is_none(), |bar| {
                            bar.child(
                                div()
                                    .id(SharedString::from(format!("{id_prefix}-toggle-src")))
                                    .h(px(22.0))
                                    .px_2()
                                    .rounded(px(RADIUS_SM))
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .hover(|s| s.bg(c(BG_HOVER)))
                                    .text_size(text_micro())
                                    .text_color(c(TEXT_SECONDARY))
                                    .tooltip(tip(if view_state.show_source {
                                        "切回图表视图"
                                    } else {
                                        "查看 Mermaid 源码"
                                    }))
                                    .on_click(cx.listener(move |_, _, _, cx| {
                                        update_view_state(state_key, |st| {
                                            st.show_source = !st.show_source;
                                        });
                                        cx.notify();
                                    }))
                                    .child(
                                        icon(
                                            if view_state.show_source {
                                                IconName::Eye
                                            } else {
                                                IconName::Code
                                            },
                                            11.5,
                                        )
                                        .text_color(c(TEXT_SECONDARY)),
                                    )
                                    .child(if view_state.show_source { "图表" } else { "源码" }),
                            )
                        })
                        // Copy source button
                        .child(
                            div()
                                .id(SharedString::from(format!("{id_prefix}-copy")))
                                .h(px(22.0))
                                .px_2()
                                .rounded(px(RADIUS_SM))
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .gap_1()
                                .hover(|s| s.bg(c(BG_HOVER)))
                                .text_size(text_micro())
                                .text_color(if is_copied {
                                    c(ACCENT_GREEN)
                                } else {
                                    c(TEXT_SECONDARY)
                                })
                                .tooltip(tip("复制 Mermaid 源码"))
                                .on_click(cx.listener(move |_, _, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        copy_text.clone(),
                                    ));
                                    update_view_state(state_key, |st| {
                                        st.copied_until =
                                            Some(Instant::now() + Duration::from_secs(2));
                                    });
                                    cx.spawn(async move |this, cx| {
                                        cx.background_executor()
                                            .timer(Duration::from_secs(2))
                                            .await;
                                        let _ = this.update(cx, |_, cx| cx.notify());
                                    })
                                    .detach();
                                    cx.notify();
                                }))
                                .child(
                                    icon(
                                        if is_copied {
                                            IconName::Check
                                        } else {
                                            IconName::Copy
                                        },
                                        11.5,
                                    )
                                    .text_color(if is_copied {
                                        c(ACCENT_GREEN)
                                    } else {
                                        c(TEXT_SECONDARY)
                                    }),
                                )
                                .child(if is_copied { "已复制" } else { "复制" }),
                        ),
                ),
        )
        // Body: rendered diagram or source fallback
        .child(match (&outcome, showing_source) {
            (MermaidRenderOutcome::Ready(rendered), false) => {
                let zoom = view_state.zoom;
                let img_el = if let Some(scale) = zoom {
                    gpui::img(rendered.image.clone())
                        .w(px((rendered.width * scale).round().max(1.0)))
                        .h(px((rendered.height * scale).round().max(1.0)))
                        .flex_shrink_0()
                        .object_fit(ObjectFit::Contain)
                } else {
                    gpui::img(rendered.image.clone())
                        .w_full()
                        .max_w(px(rendered.width.round().max(1.0)))
                        .max_h(px(FIT_MAX_HEIGHT_PX))
                        .object_fit(ObjectFit::Contain)
                };

                div()
                    .id(SharedString::from(format!("{id_prefix}-canvas")))
                    .w_full()
                    .min_w_0()
                    .bg(diagram_surface_bg)
                    .px_4()
                    .py_3p5()
                    .when(zoom.is_some(), |d| d.overflow_x_scroll())
                    .flex()
                    .when(zoom.is_none(), |d| d.justify_center())
                    .items_center()
                    .cursor_pointer()
                    .tooltip(tip(if zoom.is_some() {
                        "点击切换为适应宽度"
                    } else {
                        "点击切换为 100% 原始比例查看"
                    }))
                    .on_click(cx.listener(move |_, _, _, cx| {
                        update_view_state(state_key, |st| {
                            st.zoom = match st.zoom {
                                None => Some(1.0),
                                Some(_) => None,
                            };
                        });
                        cx.notify();
                    }))
                    .child(img_el)
                    .into_any_element()
            }
            _ => div()
                .w_full()
                .min_w_0()
                .bg(c(BG_INPUT))
                .px_3p5()
                .py_3()
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .id(SharedString::from(format!("{id_prefix}-src")))
                        .w_full()
                        .overflow_x_scroll()
                        .font_family("JetBrains Mono")
                        .text_size(text_caption())
                        .line_height(px(19.0))
                        .text_color(c(TEXT_PRIMARY))
                        .child(trimmed.to_owned()),
                )
                .when_some(render_error, |col, err| {
                    col.child(
                        div()
                            .pt_1p5()
                            .border_t_1()
                            .border_color(c(BORDER_SUBTLE))
                            .text_size(text_micro())
                            .text_color(c(TEXT_MUTED))
                            .child(format!("渲染错误：{err}")),
                    )
                })
                .into_any_element(),
        })
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compiles_cjk_multiline_roadmap_flowchart_in_dark_and_light_themes() {
        let diagram = r#"flowchart LR
    P1["阶段一：3-5月<br/>平台底座与 DevOps 1.0<br/>统一权限/审批流/OAuth2<br/>应用变更发布/Helm/GPU/私有化打包"]
    P2["阶段二：6-9月<br/>云原生交付深水区<br/>渐进式灰度/版本化资源治理<br/>Helm中间件/AI训练/集群运维"]
    P3["阶段三：10-11月<br/>Agent下沉与v1.0.4瘦身<br/>Go Agent/独立可观测/Semgrep<br/>权限收敛/TiDB零停机迁移包"]
    P4["阶段四：11月底-12月<br/>WorkHub v2.0.1 全面跃迁<br/>9仓四层无环架构/多形态应用<br/>AI-Native & MCP/昇腾NPU/深度瘦身"]
    P1 --> P2 --> P3 --> P4"#;

        let dark = compile_mermaid_svg(diagram, UiThemeMode::Dark).expect("dark svg");
        assert_eq!(dark.kind_label, "流程图");
        assert!(dark.svg.contains("<svg"));
        assert!(dark.svg.contains("阶段一"));
        assert!(dark.svg.contains("WorkHub v2.0.1"));
        assert!(dark.width > 400.0 && dark.height > 80.0);

        let light = compile_mermaid_svg(diagram, UiThemeMode::Light).expect("light svg");
        assert!(light.svg.contains("#F8FAFC"));
        assert!(dark.svg.contains("#16181D"));
    }

    #[test]
    fn compiles_sequence_diagram_and_rejects_empty_input() {
        let seq = r#"sequenceDiagram
    participant U as 用户
    participant A as AIO
    U->>A: 发送 Mermaid 图表
    A-->>U: 原生 SVG 渲染结果"#;
        let compiled = compile_mermaid_svg(seq, UiThemeMode::Dark).expect("sequence svg");
        assert_eq!(compiled.kind_label, "时序图");
        assert!(compiled.svg.contains("<svg"));
        assert!(compiled.svg.contains("原生"));
        assert!(compiled.svg.contains("渲染结果"));

        assert!(compile_mermaid_svg("   \n  ", UiThemeMode::Dark).is_err());
    }

    #[test]
    fn clamps_raster_scale_for_gpui_smooth_factor_and_handles_malformed_diagrams() {
        assert!((mermaid_raster_scale(400.0) - 1.0).abs() < 1e-4);
        assert!((mermaid_raster_scale(2048.0) - 1.0).abs() < 1e-4);
        assert!((mermaid_raster_scale(4096.0) - 0.5).abs() < 1e-4);
        assert!((mermaid_raster_scale(20_000.0) - 0.25).abs() < 1e-4);

        for malformed in [
            "flowchart LR\n  A[",
            "sequenceDiagram\n  ->>",
            "gantt\n  :::",
            "pie\n  \"A\" : NaN",
        ] {
            let _ = compile_mermaid_svg(malformed, UiThemeMode::Dark);
        }
    }
}
