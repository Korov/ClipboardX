use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use clipboardx_core::service::format_bytes;
use clipboardx_model::{
    AppConfig, ClipItem, ClipKind, ClipboardPayload, PlatformBridge, SmartSubtype, VaultEntry,
};
use clipboardx_platform::{
    HoverPopupPlacement, activate_hover_preview_popup, cursor_screen_y, is_cursor_over_own_window,
    is_left_mouse_button_down, is_own_process_foreground, open_external_url,
    position_hover_preview_popup, restore_main_window_focus_from_hover_preview, reveal_file_in_os,
};
use gpui_kit::component::input::TextareaState;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, Entity, Focusable, FontWeight, Image, ImageSource, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, ObjectFit, Render, SharedString, StyledText,
    Task, Window, div, img, px,
};
use rust_i18n::t;

use crate::history::preview::{
    MAX_PREVIEW_TEXT_BYTES, PreparedPreview, clamp_textarea_preview_text, compute_color_formats,
    format_relative_time, format_unix_timestamp, parse_url_parts, tokens_to_highlights,
};
use crate::icons::{render_selectable_text_box, selected_textarea_snippet, sync_readonly_textarea};
use crate::shell::WINDOW_SHADOW_MARGIN;
use crate::state::AppRuntime;
use crate::theme::{
    MotionSpec, ThemePalette, ThemeSignature, contrasting_fg_for_hex, ease_out_expo_cubic,
    lerp_f32, mono_font_family, parse_hex_str_hsla, ui_font_family, ui_weight_bold,
};

/// Fixed outer visual canvas size of the pooled hover preview window (`340 × 440`).
/// Keeping the host canvas constant avoids DXGI `ResizeBuffers` swapchain churn while individual
/// content cards size themselves dynamically (or follow the user's persisted height) and pass
/// through exterior hit-tests.
pub const HOVER_POPUP_CANVAS_WIDTH: f32 = 340.0;
pub const HOVER_POPUP_CANVAS_HEIGHT: f32 = AppConfig::HOVER_PREVIEW_HEIGHT_MAX;

/// Pure-image full-bleed preview bounds when no OCR strip is attached.
pub const HOVER_IMG_MAX_WIDTH: f32 = 260.0;
pub const HOVER_IMG_MAX_HEIGHT: f32 = 180.0;
pub const HOVER_IMG_MIN_SIDE: f32 = 36.0;

pub const HOVER_CARD_RADIUS: f32 = 12.0;
pub const HOVER_CARD_GAP: f32 = 8.0;

/// Exact logical dimensions of the active rounded preview card inside the pooled canvas.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HoverCardGeometry {
    pub card_w: f32,
    pub card_h: f32,
}

/// Estimates visual wrapped line count for mixed CJK/ASCII text inside a line budget measured
/// in full-width CJK character units.
fn estimate_hover_wrapped_lines(text: &str, max_units_per_line: f32) -> usize {
    let budget = max_units_per_line.max(8.0);
    let mut total_lines: usize = 0;

    for raw_line in text.split('\n') {
        let trimmed = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if trimmed.is_empty() {
            total_lines += 1;
            continue;
        }
        let mut units = 0.0_f32;
        for ch in trimmed.chars() {
            units += if ch == '\t' {
                2.0
            } else if ch.is_ascii() {
                0.58
            } else {
                1.0
            };
        }
        total_lines += ((units / budget).ceil() as usize).max(1);
    }

    total_lines.max(1)
}

/// Returns whether a hover preview card supports vertical resizing via the bottom drag handle.
pub fn hover_content_supports_custom_height(content: &HoverPreviewContent) -> bool {
    match content {
        HoverPreviewContent::Clip { item, image, .. } => match item.summary.kind {
            ClipKind::Image => !item.summary.ocr_text.trim().is_empty(),
            ClipKind::Files => true,
            ClipKind::Text | ClipKind::RichText => match item.summary.subtype {
                SmartSubtype::Color | SmartSubtype::Timestamp => false,
                SmartSubtype::Base64 => image.is_none(),
                SmartSubtype::Plain
                | SmartSubtype::Code
                | SmartSubtype::Json
                | SmartSubtype::Url
                | SmartSubtype::Jwt => true,
            },
        },
        HoverPreviewContent::Vault(_) => false,
    }
}

/// Computes adaptive card dimensions and applies an optional user-persisted height override when
/// the card type supports vertical resizing.
pub fn compute_spec_geometry_with_height(
    content: &HoverPreviewContent,
    custom_height: Option<f32>,
) -> HoverCardGeometry {
    let mut geom = compute_spec_geometry(content);
    if hover_content_supports_custom_height(content)
        && let Some(h) = custom_height.filter(|v| v.is_finite())
    {
        geom.card_h = AppConfig::clamp_hover_preview_height(h).min(HOVER_POPUP_CANVAS_HEIGHT);
    }
    geom
}

/// Computes aspect-preserving dimensions for full-bleed image-only hover preview cards.
pub fn compute_hover_image_geometry(orig_w: u32, orig_h: u32) -> HoverCardGeometry {
    let w = orig_w.max(1) as f32;
    let h = orig_h.max(1) as f32;
    let scale = (HOVER_IMG_MAX_WIDTH / w).min(HOVER_IMG_MAX_HEIGHT / h);
    let fitted_w = (w * scale)
        .round()
        .clamp(HOVER_IMG_MIN_SIDE, HOVER_IMG_MAX_WIDTH);
    let fitted_h = (h * scale)
        .round()
        .clamp(HOVER_IMG_MIN_SIDE, HOVER_IMG_MAX_HEIGHT);
    HoverCardGeometry {
        card_w: fitted_w,
        card_h: fitted_h,
    }
}

/// Computes the adaptive card dimensions for any clipboard item or unlocked vault entry.
pub fn compute_spec_geometry(content: &HoverPreviewContent) -> HoverCardGeometry {
    match content {
        HoverPreviewContent::Clip {
            item,
            prepared,
            image,
            image_orig_dims,
        } => match item.summary.kind {
            ClipKind::Image => {
                if item.summary.ocr_text.trim().is_empty() {
                    let (w, h) = *image_orig_dims;
                    compute_hover_image_geometry(w, h)
                } else {
                    HoverCardGeometry {
                        card_w: 320.0,
                        card_h: 296.0,
                    }
                }
            }
            ClipKind::Files => {
                let rows = prepared.file_entries.len().clamp(1, 5) as f32;
                let has_ocr = !item.summary.ocr_text.trim().is_empty();
                let ocr_extra = if has_ocr { 104.0 } else { 0.0 };
                let h = (66.0 + rows * 31.0 + ocr_extra).clamp(110.0, 296.0);
                HoverCardGeometry {
                    card_w: 320.0,
                    card_h: h,
                }
            }
            ClipKind::Text | ClipKind::RichText => match item.summary.subtype {
                SmartSubtype::Color => HoverCardGeometry {
                    card_w: 296.0,
                    card_h: 186.0,
                },
                SmartSubtype::Url => {
                    let param_rows = prepared
                        .url_parts
                        .as_ref()
                        .map_or(0, |p| p.params.len())
                        .min(4) as f32;
                    let h = if param_rows == 0.0 {
                        144.0
                    } else {
                        (152.0 + param_rows * 26.0).clamp(178.0, 268.0)
                    };
                    HoverCardGeometry {
                        card_w: 320.0,
                        card_h: h,
                    }
                }
                SmartSubtype::Jwt => HoverCardGeometry {
                    card_w: 332.0,
                    card_h: 248.0,
                },
                SmartSubtype::Timestamp => HoverCardGeometry {
                    card_w: 308.0,
                    card_h: 176.0,
                },
                SmartSubtype::Base64 => {
                    if image.is_some() {
                        HoverCardGeometry {
                            card_w: 280.0,
                            card_h: 204.0,
                        }
                    } else {
                        HoverCardGeometry {
                            card_w: 320.0,
                            card_h: 204.0,
                        }
                    }
                }
                SmartSubtype::Json | SmartSubtype::Code => {
                    let wrapped = if prepared.code_visible.is_empty() {
                        prepared.code_total_lines
                    } else {
                        estimate_hover_wrapped_lines(&prepared.code_visible, 28.0)
                    };
                    let lines = wrapped.max(prepared.code_total_lines).clamp(3, 14) as f32;
                    let h = (76.0 + lines * 16.5).round().clamp(128.0, 316.0);
                    HoverCardGeometry {
                        card_w: 340.0,
                        card_h: h,
                    }
                }
                SmartSubtype::Plain => {
                    let sample = if prepared.plain_truncated.is_empty() {
                        item.summary.preview_text.as_str()
                    } else {
                        prepared.plain_truncated.as_str()
                    };
                    let est_wrapped =
                        estimate_hover_wrapped_lines(sample, 23.0).max(prepared.line_count);
                    let lines = est_wrapped.clamp(2, 13) as f32;
                    let rtf_extra = if item.summary.kind == ClipKind::RichText {
                        6.0
                    } else {
                        0.0
                    };
                    let h = (76.0 + lines * 18.0 + rtf_extra)
                        .round()
                        .clamp(112.0, 316.0);
                    HoverCardGeometry {
                        card_w: 320.0,
                        card_h: h,
                    }
                }
            },
        },
        HoverPreviewContent::Vault(entry) => {
            let has_note = !entry.note.trim().is_empty();
            HoverCardGeometry {
                card_w: 296.0,
                card_h: if has_note { 178.0 } else { 148.0 },
            }
        }
    }
}

/// Content variant displayed inside the smart dual-state hover preview popup.
#[derive(Clone)]
pub enum HoverPreviewContent {
    Clip {
        item: Rc<ClipItem>,
        prepared: Rc<PreparedPreview>,
        image: Option<Arc<Image>>,
        image_orig_dims: (u32, u32),
    },
    Vault(Rc<VaultEntry>),
}

/// Complete render specification passed to `HoverPreviewPopupView`.
#[derive(Clone)]
pub struct HoverPreviewSpec {
    pub content: HoverPreviewContent,
    pub geometry: HoverCardGeometry,
    pub opened_on_left: bool,
    pub anchor_row_center_y: i32,
}

/// Borderless smart hover preview window:
/// - Shown with `SWP_NOACTIVATE` so glancing or scrubbing rows never steals main-panel focus;
/// - Direct clicks activate the popup so native text-selection highlights render clearly and
///   `Ctrl/Cmd+C` copies selected snippets silently without polluting clipboard history;
/// - Supports bottom drag-to-resize height with silent persistence and double-click auto-reset.
pub struct HoverPreviewPopupView {
    runtime: Rc<AppRuntime>,
    spec: HoverPreviewSpec,
    selectable_text: Entity<TextareaState>,
    cached_theme_sig: ThemeSignature,
    cached_palette: ThemePalette,
    entrance_started_at: Option<Instant>,
    pointer_inside: bool,
    resizing_height: Option<(i32, f32)>,
    resize_finished_at: Option<Instant>,
    copied_feedback: Option<(SharedString, Instant)>,
    feedback_clear_task: Option<Task<()>>,
}

fn extract_hover_selectable_text(spec: &HoverPreviewSpec, mask_sensitive: bool) -> String {
    let raw = match &spec.content {
        HoverPreviewContent::Clip { item, prepared, .. } => {
            if mask_sensitive && let Some(sensitive) = prepared.semantic.sensitive.as_ref() {
                return sensitive.masked_preview.clone();
            }
            match item.summary.kind {
                ClipKind::Text | ClipKind::RichText => match item.summary.subtype {
                    SmartSubtype::Plain => prepared.plain_truncated.as_str(),
                    SmartSubtype::Code | SmartSubtype::Json => prepared.code_visible.as_str(),
                    SmartSubtype::Base64 => prepared.base64_decoded_truncated.as_str(),
                    _ => "",
                },
                ClipKind::Image | ClipKind::Files => item.summary.ocr_text.trim(),
            }
        }
        HoverPreviewContent::Vault(_) => "",
    };
    clamp_textarea_preview_text(raw)
}

impl HoverPreviewPopupView {
    pub fn new(
        runtime: Rc<AppRuntime>,
        spec: HoverPreviewSpec,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let cfg = runtime.snapshot_config();
        let theme_sig = ThemeSignature::from_config(&cfg, window.appearance());
        let palette = ThemePalette::resolve_for_config(&cfg, window.appearance());
        let initial_text = extract_hover_selectable_text(&spec, cfg.mask_sensitive_preview);
        let selectable_text = cx.new(|cx| {
            TextareaState::new(window, cx)
                .soft_wrap(true)
                .default_value(initial_text)
        });
        // Pre-focus the read-only textarea inside this popup window (in-window logical focus only;
        // does not steal OS foreground activation) so the very first mouse drag selects text immediately.
        let text_focus = selectable_text.read(cx).focus_handle(cx);
        window.focus(&text_focus, cx);
        cx.notify();
        Self {
            runtime,
            spec,
            selectable_text,
            cached_theme_sig: theme_sig,
            cached_palette: palette,
            entrance_started_at: Some(Instant::now()),
            pointer_inside: false,
            resizing_height: None,
            resize_finished_at: None,
            copied_feedback: None,
            feedback_clear_task: None,
        }
    }

    pub fn update_spec(
        &mut self,
        spec: HoverPreviewSpec,
        animate_entrance: bool,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let cfg = self.runtime.snapshot_config();
        let next_sig = ThemeSignature::from_config(&cfg, window.appearance());
        if next_sig != self.cached_theme_sig {
            self.cached_theme_sig = next_sig;
            self.cached_palette = ThemePalette::resolve_for_config(&cfg, window.appearance());
        }
        let next_text = extract_hover_selectable_text(&spec, cfg.mask_sensitive_preview);
        sync_readonly_textarea(&self.selectable_text, &next_text, window, cx);
        let text_focus = self.selectable_text.read(cx).focus_handle(cx);
        window.focus(&text_focus, cx);
        self.spec = spec;
        self.resizing_height = None;
        self.resize_finished_at = None;
        self.copied_feedback = None;
        self.feedback_clear_task = None;
        if animate_entrance {
            self.entrance_started_at = Some(Instant::now());
        } else {
            self.entrance_started_at = None;
        }
        cx.notify();
    }

    pub fn set_opened_on_left(&mut self, on_left: bool, cx: &mut Context<'_, Self>) {
        if self.spec.opened_on_left != on_left {
            self.spec.opened_on_left = on_left;
            cx.notify();
        }
    }

    pub fn is_pointer_inside(&self) -> bool {
        self.pointer_inside || self.is_resize_guard_active()
    }

    pub fn is_resizing_height(&self) -> bool {
        self.resizing_height.is_some()
    }

    /// Returns `true` while actively dragging the bottom height handle, or during a short
    /// post-release grace period so overshooting past the maximum height never dismisses the card.
    pub fn is_resize_guard_active(&self) -> bool {
        self.resizing_height.is_some()
            || self
                .resize_finished_at
                .is_some_and(|at| at.elapsed() < Duration::from_millis(650))
    }

    pub fn clear_pointer_inside(&mut self) {
        self.pointer_inside = false;
        self.resizing_height = None;
        self.resize_finished_at = None;
    }

    /// Polls global screen cursor & left-button state while resizing so dragging beyond the
    /// card's bottom edge smoothly clamps at bounds and commits cleanly on release anywhere.
    pub fn poll_height_resize(
        &mut self,
        left_button_down: bool,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> bool {
        if self.resizing_height.is_none() {
            return false;
        }
        if !left_button_down {
            self.finish_height_resize(cx);
            return false;
        }
        if let Some(cur_y) = cursor_screen_y() {
            self.apply_height_resize_screen_y(cur_y, window, cx);
        }
        true
    }

    fn sync_popup_hitbox(&self, window: &Window) {
        let scale = window.scale_factor().max(0.5);
        let geom = self.spec.geometry;
        let placement = HoverPopupPlacement {
            phys_canvas_w: (HOVER_POPUP_CANVAS_WIDTH * scale).round() as i32,
            phys_canvas_h: (HOVER_POPUP_CANVAS_HEIGHT * scale).round() as i32,
            phys_card_w: (geom.card_w * scale).round() as i32,
            phys_card_h: (geom.card_h * scale).round() as i32,
            phys_card_radius: (HOVER_CARD_RADIUS * scale).round() as i32,
            phys_shadow_margin: (WINDOW_SHADOW_MARGIN * scale).round() as i32,
            phys_row_center_y: self.spec.anchor_row_center_y,
            gap_phys: (HOVER_CARD_GAP * scale).round() as i32,
        };
        let _ = position_hover_preview_popup(placement);
    }

    fn start_height_resize(
        &mut self,
        ev: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        cx.stop_propagation();
        if ev.click_count >= 2 {
            // Double-click resets the custom height back to adaptive sizing.
            self.resizing_height = None;
            self.resize_finished_at = Some(Instant::now());
            self.runtime.persist_hover_preview_height(None);
            self.spec.geometry = compute_spec_geometry(&self.spec.content);
            self.sync_popup_hitbox(window);
            cx.notify();
            return;
        }
        let start_y = cursor_screen_y().unwrap_or_else(|| f32::from(ev.position.y).round() as i32);
        self.resize_finished_at = None;
        self.resizing_height = Some((start_y, self.spec.geometry.card_h));
        cx.notify();
    }

    fn apply_height_resize_screen_y(
        &mut self,
        cur_y: i32,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let Some((start_y, start_h)) = self.resizing_height else {
            return;
        };
        let scale = window.scale_factor().max(0.5);
        // The card is vertically centered in the fixed pooled canvas, so multiplying vertical
        // cursor delta by 2.0 keeps the bottom handle locked 1:1 under the pointer without
        // moving the outer OS window.
        let delta_logical = ((cur_y - start_y) as f32 / scale) * 2.0;
        let next_h = AppConfig::clamp_hover_preview_height(start_h + delta_logical)
            .min(HOVER_POPUP_CANVAS_HEIGHT);
        if (next_h - self.spec.geometry.card_h).abs() >= 1.0 {
            self.spec.geometry.card_h = next_h;
            self.sync_popup_hitbox(window);
            cx.notify();
        }
    }

    fn update_height_resize(
        &mut self,
        ev: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.resizing_height.is_none() {
            return;
        }
        if ev.pressed_button != Some(MouseButton::Left) {
            self.finish_height_resize(cx);
            return;
        }
        let cur_y = cursor_screen_y().unwrap_or_else(|| f32::from(ev.position.y).round() as i32);
        self.apply_height_resize_screen_y(cur_y, window, cx);
    }

    fn finish_height_resize(&mut self, cx: &mut Context<'_, Self>) {
        if self.resizing_height.take().is_some() {
            self.resize_finished_at = Some(Instant::now());
            self.runtime
                .persist_hover_preview_height(Some(self.spec.geometry.card_h));
            cx.notify();
        }
    }

    fn copy_text_with_feedback(
        &mut self,
        key: impl Into<SharedString>,
        text: String,
        cx: &mut Context<'_, Self>,
    ) {
        let payload = ClipboardPayload::Text { plain: text };
        let result = match &self.spec.content {
            HoverPreviewContent::Clip { item, .. } => {
                self.runtime
                    .execute_paste_payload(item.summary.id, payload, true)
            }
            HoverPreviewContent::Vault(_) => {
                PlatformBridge::write_clipboard(self.runtime.platform.as_ref(), &payload)
                    .map_err(Into::into)
            }
        };
        if let Err(err) = result {
            tracing::warn!(error = %err, "hover preview copy failed");
            return;
        }
        let key_shared: SharedString = key.into();
        self.copied_feedback = Some((key_shared, Instant::now()));
        cx.notify();

        self.feedback_clear_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(1550))
                .await;
            let _ = this.update(cx, |view, cx| {
                if view
                    .copied_feedback
                    .as_ref()
                    .is_some_and(|(_, at)| at.elapsed() >= Duration::from_millis(1500))
                {
                    view.copied_feedback = None;
                    cx.notify();
                }
            });
        }));
    }

    fn active_copied_key(&mut self) -> Option<SharedString> {
        if let Some((key, at)) = &self.copied_feedback {
            if at.elapsed() < Duration::from_millis(1500) {
                return Some(key.clone());
            }
            self.copied_feedback = None;
        }
        None
    }

    fn render_card_interior(
        &mut self,
        copied_key: Option<&str>,
        palette: &ThemePalette,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        match &self.spec.content.clone() {
            HoverPreviewContent::Clip {
                item,
                prepared,
                image,
                image_orig_dims,
            } => {
                // Full-bleed borderless image card when there is no OCR text.
                if item.summary.kind == ClipKind::Image && item.summary.ocr_text.trim().is_empty() {
                    if let Some(decoded) = image {
                        return img(ImageSource::Image(Arc::clone(decoded)))
                            .size_full()
                            .rounded(px(HOVER_CARD_RADIUS))
                            .object_fit(ObjectFit::Cover)
                            .into_any_element();
                    }
                    let (w, h) = *image_orig_dims;
                    return div()
                        .size_full()
                        .rounded(px(HOVER_CARD_RADIUS))
                        .bg(palette.bg_surface)
                        .flex()
                        .items_center()
                        .justify_center()
                        .font_family(mono_font_family())
                        .text_size(px(11.0))
                        .text_color(palette.text_muted)
                        .child(format!("PNG {w} × {h}"))
                        .into_any_element();
                }

                self.render_structured_clip_card(
                    item,
                    prepared,
                    image.clone(),
                    *image_orig_dims,
                    copied_key,
                    palette,
                    cx,
                )
            }
            HoverPreviewContent::Vault(entry) => {
                self.render_vault_hover_card(entry, copied_key, palette, cx)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_structured_clip_card(
        &mut self,
        item: &ClipItem,
        prep: &PreparedPreview,
        image: Option<Arc<Image>>,
        image_orig_dims: (u32, u32),
        copied_key: Option<&str>,
        palette: &ThemePalette,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let summary = &item.summary;
        let source = summary.source_app_name.as_deref().unwrap_or("System");
        let alias_trimmed = summary.alias.trim();
        let has_alias = !alias_trimmed.is_empty();
        let time_str = format_relative_time(summary.updated_at_ms);

        let (kind_label, dot_color) = match summary.kind {
            ClipKind::Image => (t!("filter.image").to_string(), palette.accent_purple),
            ClipKind::Files => (t!("filter.files").to_string(), palette.text_secondary),
            ClipKind::Text | ClipKind::RichText => match summary.subtype {
                SmartSubtype::Color => (t!("filter.color").to_string(), palette.accent_blue),
                SmartSubtype::Url => ("URL".to_owned(), palette.accent_blue),
                SmartSubtype::Jwt => ("JWT".to_owned(), palette.accent_amber),
                SmartSubtype::Json => ("JSON".to_owned(), palette.accent_green),
                SmartSubtype::Code => (
                    summary
                        .detected_lang
                        .as_deref()
                        .unwrap_or("CODE")
                        .to_uppercase(),
                    palette.accent_purple,
                ),
                SmartSubtype::Timestamp => ("TIMESTAMP".to_owned(), palette.accent_amber),
                SmartSubtype::Base64 => ("BASE64".to_owned(), palette.accent_purple),
                SmartSubtype::Plain => {
                    if summary.kind == ClipKind::RichText {
                        ("RTF".to_owned(), palette.accent_blue)
                    } else {
                        (t!("filter.text").to_string(), palette.accent_blue)
                    }
                }
            },
        };

        let metric = match summary.kind {
            ClipKind::Image => {
                let (w, h) = image_orig_dims;
                if w > 0 && h > 0 {
                    format!("{w}×{h}")
                } else {
                    format_bytes(summary.byte_size)
                }
            }
            ClipKind::Files => format!("{} 项", prep.file_entries.len()),
            ClipKind::Text | ClipKind::RichText => match summary.subtype {
                SmartSubtype::Color => String::new(),
                SmartSubtype::Json | SmartSubtype::Code => {
                    format!("{} 行 · {} ch", prep.code_total_lines, prep.char_count)
                }
                _ => format!("{} 行 · {} ch", prep.line_count, prep.char_count),
            },
        };

        let header_action = self.render_header_chip(item, prep, copied_key, palette, cx);
        let body =
            self.render_clip_body(item, prep, image, image_orig_dims, copied_key, palette, cx);
        let resizable = hover_content_supports_custom_height(&self.spec.content);
        let is_resizing = self.resizing_height.is_some();
        let is_zh = rust_i18n::locale().to_lowercase().starts_with("zh");
        let hover_semantic_badge: Option<(String, String, gpui_kit::Hsla, gpui_kit::Hsla)> =
            if let Some(cron) = prep.semantic.cron.as_ref() {
                Some((
                    t!("preview.semantic_cron").to_string(),
                    if is_zh {
                        cron.zh_cn.clone()
                    } else {
                        cron.en_us.clone()
                    },
                    palette.accent_blue_soft,
                    palette.accent_blue,
                ))
            } else if let Some(sens) = prep.semantic.sensitive.as_ref() {
                Some((
                    t!("preview.semantic_sensitive_badge").to_string(),
                    sens.label.clone(),
                    palette.accent_amber_soft,
                    palette.accent_amber,
                ))
            } else {
                prep.semantic.otp_code.as_ref().map(|otp| {
                    (
                        t!("preview.semantic_otp_badge").to_string(),
                        otp.clone(),
                        palette.accent_amber_soft,
                        palette.accent_amber,
                    )
                })
            };

        div()
            .size_full()
            .rounded(px(HOVER_CARD_RADIUS))
            .font_family(ui_font_family())
            .text_color(palette.text_primary)
            .pt(px(10.0))
            .px(px(11.0))
            .pb(px(if resizable { 2.0 } else { 10.0 }))
            .flex()
            .flex_col()
            .gap(px(7.0))
            .overflow_hidden()
            .child(
                div()
                    .w_full()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(6.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(5.0))
                            .min_w_0()
                            .flex_1()
                            .child(
                                div()
                                    .size(px(6.5))
                                    .rounded(px(999.0))
                                    .flex_shrink_0()
                                    .bg(dot_color),
                            )
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .line_height(px(14.0))
                                    .font_weight(if has_alias {
                                        ui_weight_bold()
                                    } else {
                                        FontWeight::MEDIUM
                                    })
                                    .text_color(palette.text_primary)
                                    .truncate()
                                    .child(if has_alias {
                                        alias_trimmed.to_owned()
                                    } else {
                                        kind_label
                                    }),
                            )
                            .child(
                                div()
                                    .text_size(px(10.0))
                                    .line_height(px(13.0))
                                    .text_color(palette.text_muted)
                                    .truncate()
                                    .child(if metric.is_empty() {
                                        format!("· {source} · {time_str}")
                                    } else {
                                        format!("· {source} · {metric}")
                                    }),
                            ),
                    )
                    .when_some(header_action, |el, chip| el.child(chip)),
            )
            .when_some(
                hover_semantic_badge,
                |el, (tag, detail, pill_bg, pill_fg)| {
                    el.child(
                        div()
                            .w_full()
                            .flex_shrink_0()
                            .rounded(px(6.0))
                            .bg(palette.bg_code)
                            .px(px(7.0))
                            .py(px(4.0))
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .px(px(5.0))
                                    .py(px(1.0))
                                    .rounded(px(4.0))
                                    .bg(pill_bg)
                                    .text_size(px(8.5))
                                    .line_height(px(11.0))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(pill_fg)
                                    .child(tag),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(10.0))
                                    .line_height(px(13.0))
                                    .text_color(palette.text_secondary)
                                    .truncate()
                                    .child(detail),
                            ),
                    )
                },
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_hidden()
                    .child(body),
            )
            .when(resizable, |el| {
                el.child(
                    div()
                        .id("hover-preview-resize-handle")
                        .occlude()
                        .w_full()
                        .h(px(10.0))
                        .flex_shrink_0()
                        .cursor_ns_resize()
                        .flex()
                        .items_center()
                        .justify_center()
                        .on_mouse_down(MouseButton::Left, cx.listener(Self::start_height_resize))
                        .child(div().w(px(34.0)).h(px(3.0)).rounded(px(999.0)).bg(
                            if is_resizing {
                                palette.accent_blue
                            } else {
                                palette.bg_hover
                            },
                        )),
                )
            })
            .into_any_element()
    }

    fn render_header_chip(
        &self,
        item: &ClipItem,
        prep: &PreparedPreview,
        copied_key: Option<&str>,
        palette: &ThemePalette,
        cx: &mut Context<'_, Self>,
    ) -> Option<AnyElement> {
        match item.summary.kind {
            ClipKind::Image | ClipKind::Files => {
                let ocr = item.summary.ocr_text.trim().to_owned();
                if ocr.is_empty() {
                    return None;
                }
                let selected = selected_textarea_snippet(&self.selectable_text, cx);
                let (label, payload) = if let Some(sel) = selected {
                    (t!("preview.copy_selected").to_string(), sel)
                } else {
                    (t!("preview.ocr_copy").to_string(), ocr)
                };
                Some(self.copy_micro_chip("hov-copy-ocr", &label, payload, copied_key, palette, cx))
            }
            ClipKind::Text | ClipKind::RichText => match item.summary.subtype {
                SmartSubtype::Json | SmartSubtype::Code => {
                    let selected = selected_textarea_snippet(&self.selectable_text, cx);
                    let full_payload = if item.full_text.len() > MAX_PREVIEW_TEXT_BYTES {
                        item.full_text.clone()
                    } else {
                        prep.code_formatted.clone()
                    };
                    let (label, payload) = if let Some(sel) = selected {
                        (t!("preview.copy_selected").to_string(), sel)
                    } else if item.summary.subtype == SmartSubtype::Json {
                        (t!("preview.copy_formatted").to_string(), full_payload)
                    } else {
                        (t!("preview.copy").to_string(), full_payload)
                    };
                    Some(self.copy_micro_chip(
                        "hov-copy-code",
                        &label,
                        payload,
                        copied_key,
                        palette,
                        cx,
                    ))
                }
                SmartSubtype::Url => {
                    let raw_url = item.full_text.trim().to_owned();
                    let clean_chip = self.copy_micro_chip(
                        "hov-copy-clean-url",
                        &t!("url.copy_clean"),
                        prep.url_clean.clone(),
                        copied_key,
                        palette,
                        cx,
                    );
                    Some(
                        div()
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .child(clean_chip)
                            .child(
                                div()
                                    .id("hov-open-url")
                                    .cursor_pointer()
                                    .px(px(6.5))
                                    .py(px(2.0))
                                    .rounded(px(5.0))
                                    .bg(palette.accent_blue_soft)
                                    .hover(|s| s.bg(palette.bg_hover))
                                    .text_size(px(9.5))
                                    .line_height(px(12.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.accent_blue)
                                    .on_click(move |_, _, cx| {
                                        cx.stop_propagation();
                                        let _ = open_external_url(&raw_url);
                                    })
                                    .child(t!("url.open_browser").to_string()),
                            )
                            .into_any_element(),
                    )
                }
                SmartSubtype::Jwt => {
                    let payload = prep
                        .jwt_parts
                        .as_ref()
                        .map(|p| p.payload.clone())
                        .unwrap_or_default();
                    Some(self.copy_micro_chip(
                        "hov-copy-jwt",
                        &t!("preview.copy_json"),
                        payload,
                        copied_key,
                        palette,
                        cx,
                    ))
                }
                SmartSubtype::Base64 => {
                    let decoded = prep.base64_decoded_full.clone()?;
                    Some(self.copy_micro_chip(
                        "hov-copy-b64",
                        &t!("preview.copy_decoded"),
                        decoded,
                        copied_key,
                        palette,
                        cx,
                    ))
                }
                SmartSubtype::Plain => {
                    let selected = selected_textarea_snippet(&self.selectable_text, cx);
                    let (label, payload) = if let Some(sel) = selected {
                        (t!("preview.copy_selected").to_string(), sel)
                    } else if item.summary.kind == ClipKind::RichText {
                        (t!("footer.paste_plain").to_string(), item.full_text.clone())
                    } else {
                        (t!("preview.copy").to_string(), item.full_text.clone())
                    };
                    Some(self.copy_micro_chip(
                        "hov-copy-plain",
                        &label,
                        payload,
                        copied_key,
                        palette,
                        cx,
                    ))
                }
                SmartSubtype::Color | SmartSubtype::Timestamp => None,
            },
        }
    }

    fn copy_micro_chip(
        &self,
        id: &'static str,
        label: &str,
        payload: String,
        copied_key: Option<&str>,
        palette: &ThemePalette,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let is_copied = copied_key == Some(id);
        div()
            .id(id)
            .cursor_pointer()
            .flex_shrink_0()
            .px(px(6.5))
            .py(px(2.0))
            .rounded(px(5.0))
            .bg(if is_copied {
                palette.accent_green_soft
            } else {
                palette.bg_elevated
            })
            .hover(|s| if is_copied { s } else { s.bg(palette.bg_hover) })
            .text_size(px(9.5))
            .line_height(px(12.0))
            .font_weight(FontWeight::MEDIUM)
            .text_color(if is_copied {
                palette.accent_green
            } else {
                palette.text_secondary
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.copy_text_with_feedback(id, payload.clone(), cx);
            }))
            .child(if is_copied {
                format!("{} ✓", t!("preview.copied"))
            } else {
                label.to_owned()
            })
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_clip_body(
        &self,
        item: &ClipItem,
        prep: &PreparedPreview,
        image: Option<Arc<Image>>,
        image_orig_dims: (u32, u32),
        copied_key: Option<&str>,
        palette: &ThemePalette,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        match item.summary.kind {
            ClipKind::Image => {
                let (w, h) = image_orig_dims;
                let weak_copy = cx.weak_entity();
                div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(
                        div()
                            .flex_1()
                            .min_h(px(88.0))
                            .w_full()
                            .rounded(px(8.0))
                            .bg(palette.bg_code)
                            .p(px(6.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .overflow_hidden()
                            .child(if let Some(decoded) = image {
                                img(ImageSource::Image(decoded))
                                    .max_w_full()
                                    .max_h_full()
                                    .rounded(px(6.0))
                                    .object_fit(ObjectFit::Contain)
                                    .into_any_element()
                            } else {
                                div()
                                    .font_family(mono_font_family())
                                    .text_size(px(10.5))
                                    .text_color(palette.text_muted)
                                    .child(format!("PNG {w} × {h}"))
                                    .into_any_element()
                            }),
                    )
                    .child(
                        div()
                            .id("hover-img-ocr-scroll")
                            .w_full()
                            .flex_1()
                            .min_h(px(74.0))
                            .rounded(px(7.0))
                            .bg(palette.bg_code)
                            .px(px(9.0))
                            .py(px(7.0))
                            .overflow_hidden()
                            .child(render_selectable_text_box(
                                "hover-img-ocr-selectable",
                                &self.selectable_text,
                                10.5,
                                15.5,
                                ui_font_family(),
                                palette.text_primary,
                                Rc::new(move |sel, cx| {
                                    let _ = weak_copy.update(cx, |this, cx| {
                                        this.copy_text_with_feedback("hov-copy-ocr", sel, cx);
                                    });
                                }),
                            )),
                    )
                    .into_any_element()
            }
            ClipKind::Files => {
                let has_ocr = !item.summary.ocr_text.trim().is_empty();
                let mut list = div()
                    .id("hover-files-scroll")
                    .w_full()
                    .when(has_ocr, |el| el.flex_shrink_0().max_h(px(116.0)))
                    .when(!has_ocr, |el| el.size_full())
                    .rounded(px(8.0))
                    .bg(palette.bg_code)
                    .p(px(6.0))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap(px(4.0));
                for (idx, (path, exists)) in prep.file_entries.iter().enumerate() {
                    let exists = *exists;
                    let row_id = SharedString::from(format!("hov-file-{idx}"));
                    let row_id_click = row_id.clone();
                    let is_copied = copied_key == Some(row_id.as_ref());
                    let path_copy = path.clone();
                    let path_reveal = path.clone();
                    list = list.child(
                        div()
                            .id(row_id)
                            .cursor_pointer()
                            .w_full()
                            .flex_shrink_0()
                            .rounded(px(6.0))
                            .bg(if is_copied {
                                palette.accent_green_soft
                            } else {
                                palette.bg_elevated
                            })
                            .hover(|s| if is_copied { s } else { s.bg(palette.bg_hover) })
                            .px(px(7.0))
                            .py(px(4.5))
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.copy_text_with_feedback(
                                    row_id_click.clone(),
                                    path_copy.clone(),
                                    cx,
                                );
                            }))
                            .child(div().size(px(5.5)).rounded(px(999.0)).flex_shrink_0().bg(
                                if exists {
                                    palette.accent_green
                                } else {
                                    palette.text_muted
                                },
                            ))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .font_family(mono_font_family())
                                    .text_size(px(10.5))
                                    .line_height(px(14.0))
                                    .text_color(if exists {
                                        palette.text_primary
                                    } else {
                                        palette.text_muted
                                    })
                                    .truncate()
                                    .child(path.clone()),
                            )
                            .when(is_copied, |el| {
                                el.child(
                                    div()
                                        .flex_shrink_0()
                                        .text_size(px(9.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(palette.accent_green)
                                        .child("✓"),
                                )
                            })
                            .when(exists && !is_copied, |el| {
                                el.child(
                                    div()
                                        .id(SharedString::from(format!("hov-reveal-{idx}")))
                                        .cursor_pointer()
                                        .flex_shrink_0()
                                        .px(px(5.5))
                                        .py(px(1.5))
                                        .rounded(px(4.0))
                                        .bg(palette.bg_surface)
                                        .hover(|s| {
                                            s.bg(palette.accent_blue_soft)
                                                .text_color(palette.accent_blue)
                                        })
                                        .text_size(px(9.0))
                                        .line_height(px(12.0))
                                        .text_color(palette.text_secondary)
                                        .on_click(move |_, _, cx| {
                                            cx.stop_propagation();
                                            let _ = reveal_file_in_os(&path_reveal);
                                        })
                                        .child(t!("preview.reveal_file").to_string()),
                                )
                            }),
                    );
                }
                if has_ocr {
                    let weak_copy = cx.weak_entity();
                    div()
                        .size_full()
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .child(list)
                        .child(
                            div()
                                .id("hover-file-ocr-scroll")
                                .flex_1()
                                .min_h(px(72.0))
                                .w_full()
                                .rounded(px(7.0))
                                .bg(palette.bg_code)
                                .px(px(9.0))
                                .py(px(7.0))
                                .overflow_hidden()
                                .child(render_selectable_text_box(
                                    "hover-file-ocr-selectable",
                                    &self.selectable_text,
                                    10.5,
                                    15.5,
                                    ui_font_family(),
                                    palette.text_primary,
                                    Rc::new(move |sel, cx| {
                                        let _ = weak_copy.update(cx, |this, cx| {
                                            this.copy_text_with_feedback("hov-copy-ocr", sel, cx);
                                        });
                                    }),
                                )),
                        )
                        .into_any_element()
                } else {
                    list.into_any_element()
                }
            }
            ClipKind::Text | ClipKind::RichText => match item.summary.subtype {
                SmartSubtype::Color => {
                    let hex_str = &prep.color_hex;
                    let swatch_bg = parse_hex_str_hsla(hex_str).unwrap_or(palette.accent_blue);
                    let swatch_fg = contrasting_fg_for_hex(hex_str);
                    let info = prep
                        .color_formats
                        .clone()
                        .unwrap_or_else(|| compute_color_formats(hex_str));
                    let best_ratio = info.vs_white.max(info.vs_black);
                    let wcag = format!("WCAG {:.1}:1", best_ratio);

                    let rows = [
                        ("HEX", info.hex.clone()),
                        ("RGB", info.rgb),
                        ("HSL", info.hsl),
                        ("OKLCH", info.oklch),
                    ];
                    let mut list = div().w_full().flex().flex_col().gap(px(2.5));
                    for (idx, (k, v)) in rows.into_iter().enumerate() {
                        let key_id = SharedString::from(format!("hov-clr-{idx}"));
                        let key_click = key_id.clone();
                        let is_copied = copied_key == Some(key_id.as_ref());
                        let v_copy = v.clone();
                        list = list.child(
                            div()
                                .id(key_id)
                                .cursor_pointer()
                                .w_full()
                                .h(px(22.0))
                                .rounded(px(5.5))
                                .bg(if is_copied {
                                    palette.accent_green_soft
                                } else {
                                    palette.bg_code
                                })
                                .hover(|s| {
                                    if is_copied {
                                        s
                                    } else {
                                        s.bg(palette.bg_elevated)
                                    }
                                })
                                .px(px(8.0))
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(6.0))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.copy_text_with_feedback(
                                        key_click.clone(),
                                        v_copy.clone(),
                                        cx,
                                    );
                                }))
                                .child(
                                    div()
                                        .w(px(36.0))
                                        .flex_shrink_0()
                                        .font_family(mono_font_family())
                                        .text_size(px(9.5))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(palette.text_muted)
                                        .child(k),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .font_family(mono_font_family())
                                        .text_size(px(10.5))
                                        .text_color(palette.text_primary)
                                        .truncate()
                                        .child(v),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .text_size(px(9.5))
                                        .text_color(if is_copied {
                                            palette.accent_green
                                        } else {
                                            palette.text_muted
                                        })
                                        .child(if is_copied {
                                            format!("{} ✓", t!("preview.copied"))
                                        } else {
                                            t!("preview.copy").to_string()
                                        }),
                                ),
                        );
                    }

                    div()
                        .size_full()
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .child(
                            div()
                                .w_full()
                                .h(px(46.0))
                                .flex_shrink_0()
                                .rounded(px(8.0))
                                .bg(swatch_bg)
                                .px(px(10.0))
                                .flex()
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .font_family(mono_font_family())
                                        .text_size(px(16.0))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(swatch_fg)
                                        .child(info.hex),
                                )
                                .child(
                                    div()
                                        .px(px(6.0))
                                        .py(px(2.0))
                                        .rounded(px(999.0))
                                        .bg(gpui_kit::hsla(
                                            swatch_fg.h,
                                            swatch_fg.s,
                                            swatch_fg.l,
                                            0.2,
                                        ))
                                        .font_family(mono_font_family())
                                        .text_size(px(9.0))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(swatch_fg)
                                        .child(wcag),
                                ),
                        )
                        .child(list)
                        .into_any_element()
                }
                SmartSubtype::Url => {
                    let raw_url = item.full_text.trim();
                    let parsed = prep
                        .url_parts
                        .clone()
                        .unwrap_or_else(|| parse_url_parts(raw_url));
                    let mut param_rows = div().w_full().flex().flex_col().gap(px(3.5));
                    for (idx, (k, v)) in parsed.params.iter().enumerate() {
                        let key_id = SharedString::from(format!("hov-url-p-{idx}"));
                        let key_click = key_id.clone();
                        let is_copied = copied_key == Some(key_id.as_ref());
                        let v_copy = v.clone();
                        let is_tracking = k.starts_with("utm_")
                            || matches!(
                                k.to_ascii_lowercase().as_str(),
                                "fbclid" | "gclid" | "spm" | "ref" | "igshid"
                            );
                        param_rows = param_rows.child(
                            div()
                                .id(key_id)
                                .cursor_pointer()
                                .w_full()
                                .flex_shrink_0()
                                .rounded(px(6.0))
                                .bg(if is_copied {
                                    palette.accent_green_soft
                                } else {
                                    palette.bg_elevated
                                })
                                .hover(|s| if is_copied { s } else { s.bg(palette.bg_hover) })
                                .px(px(8.0))
                                .py(px(4.0))
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(6.0))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.copy_text_with_feedback(
                                        key_click.clone(),
                                        v_copy.clone(),
                                        cx,
                                    );
                                }))
                                .child(
                                    div()
                                        .font_family(mono_font_family())
                                        .text_size(px(9.5))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(if is_tracking {
                                            palette.accent_amber
                                        } else {
                                            palette.accent_blue
                                        })
                                        .child(k.clone()),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .font_family(mono_font_family())
                                        .text_size(px(10.0))
                                        .text_color(if is_copied {
                                            palette.accent_green
                                        } else {
                                            palette.text_primary
                                        })
                                        .truncate()
                                        .text_right()
                                        .child(if is_copied {
                                            format!("{} ✓", t!("preview.copied"))
                                        } else {
                                            v.clone()
                                        }),
                                ),
                        );
                    }

                    div()
                        .id("hover-url-scroll")
                        .size_full()
                        .overflow_y_scroll()
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .child(
                            div()
                                .w_full()
                                .flex_shrink_0()
                                .rounded(px(8.0))
                                .bg(palette.bg_code)
                                .px(px(9.0))
                                .py(px(7.0))
                                .flex()
                                .flex_col()
                                .gap(px(4.0))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(5.0))
                                        .child(
                                            div()
                                                .px(px(5.0))
                                                .py(px(1.5))
                                                .rounded(px(4.0))
                                                .bg(palette.accent_blue_soft)
                                                .font_family(mono_font_family())
                                                .text_size(px(8.5))
                                                .font_weight(FontWeight::BOLD)
                                                .text_color(palette.accent_blue)
                                                .child(parsed.scheme.to_uppercase()),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .font_family(mono_font_family())
                                                .text_size(px(11.0))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(palette.text_primary)
                                                .truncate()
                                                .child(parsed.host),
                                        ),
                                )
                                .child(
                                    div()
                                        .font_family(mono_font_family())
                                        .text_size(px(10.5))
                                        .line_height(px(15.0))
                                        .text_color(palette.text_secondary)
                                        .child(prep.url_truncated.clone()),
                                ),
                        )
                        .when(!parsed.params.is_empty(), |el| el.child(param_rows))
                        .into_any_element()
                }
                SmartSubtype::Jwt => {
                    let Some(decoded) = prep.jwt_parts.as_ref() else {
                        return div().into_any_element();
                    };
                    let payload_vis = prep.jwt_payload_vis.clone();
                    let payload_hl = tokens_to_highlights(&prep.jwt_payload_tokens, palette);
                    let status_text = match decoded.is_expired {
                        Some(false) => ("● 有效", palette.accent_green),
                        Some(true) => ("● 已过期", palette.accent_red),
                        None => ("Claims", palette.text_muted),
                    };

                    div()
                        .size_full()
                        .flex()
                        .flex_col()
                        .gap(px(5.0))
                        .child(
                            div()
                                .w_full()
                                .flex_shrink_0()
                                .rounded(px(6.5))
                                .bg(palette.bg_code)
                                .px(px(8.0))
                                .py(px(4.5))
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .font_family(mono_font_family())
                                        .text_size(px(10.0))
                                        .text_color(palette.text_secondary)
                                        .truncate()
                                        .child(format!(
                                            "{} · {}",
                                            decoded.alg, prep.jwt_header_compact
                                        )),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .text_size(px(9.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(status_text.1)
                                        .child(status_text.0),
                                ),
                        )
                        .child(
                            div()
                                .id("hover-jwt-scroll")
                                .flex_1()
                                .min_h_0()
                                .w_full()
                                .rounded(px(8.0))
                                .bg(palette.bg_code)
                                .px(px(9.0))
                                .py(px(7.0))
                                .overflow_y_scroll()
                                .font_family(mono_font_family())
                                .text_size(px(10.5))
                                .line_height(px(15.0))
                                .text_color(palette.text_primary)
                                .child(StyledText::new(payload_vis).with_highlights(payload_hl)),
                        )
                        .into_any_element()
                }
                SmartSubtype::Timestamp => {
                    let info = prep
                        .timestamp_formats
                        .clone()
                        .unwrap_or_else(|| format_unix_timestamp(item.full_text.trim()));
                    let rows = [
                        (t!("preview.local_time").to_string(), info.iso_local),
                        ("UTC".to_owned(), info.iso_utc),
                        ("Sec".to_owned(), info.seconds),
                        ("Ms".to_owned(), info.millis),
                    ];
                    let mut list = div().size_full().flex().flex_col().gap(px(4.0));
                    for (idx, (k, v)) in rows.into_iter().enumerate() {
                        let key_id = SharedString::from(format!("hov-ts-{idx}"));
                        let key_click = key_id.clone();
                        let is_copied = copied_key == Some(key_id.as_ref());
                        let v_copy = v.clone();
                        list = list.child(
                            div()
                                .id(key_id)
                                .cursor_pointer()
                                .w_full()
                                .h(px(29.0))
                                .rounded(px(6.5))
                                .bg(if is_copied {
                                    palette.accent_green_soft
                                } else {
                                    palette.bg_code
                                })
                                .hover(|s| {
                                    if is_copied {
                                        s
                                    } else {
                                        s.bg(palette.bg_elevated)
                                    }
                                })
                                .px(px(9.0))
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(6.0))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.copy_text_with_feedback(
                                        key_click.clone(),
                                        v_copy.clone(),
                                        cx,
                                    );
                                }))
                                .child(
                                    div()
                                        .text_size(px(9.5))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(palette.text_muted)
                                        .child(k),
                                )
                                .child(
                                    div()
                                        .font_family(mono_font_family())
                                        .text_size(px(10.5))
                                        .text_color(if is_copied {
                                            palette.accent_green
                                        } else {
                                            palette.text_primary
                                        })
                                        .child(if is_copied {
                                            format!("{} ✓", t!("preview.copied"))
                                        } else {
                                            v
                                        }),
                                ),
                        );
                    }
                    list.into_any_element()
                }
                SmartSubtype::Base64 => {
                    if let Some(decoded_img) = image {
                        return div()
                            .size_full()
                            .rounded(px(8.0))
                            .bg(palette.bg_code)
                            .p(px(8.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                img(ImageSource::Image(decoded_img))
                                    .max_w_full()
                                    .max_h(px(148.0))
                                    .rounded(px(6.0))
                                    .object_fit(ObjectFit::Contain),
                            )
                            .into_any_element();
                    }
                    div()
                        .id("hover-b64-scroll")
                        .size_full()
                        .rounded(px(8.0))
                        .bg(palette.bg_code)
                        .px(px(9.0))
                        .py(px(7.0))
                        .overflow_y_scroll()
                        .font_family(mono_font_family())
                        .text_size(px(10.5))
                        .line_height(px(15.0))
                        .text_color(palette.text_primary)
                        .child(prep.base64_decoded_truncated.clone())
                        .into_any_element()
                }
                SmartSubtype::Json | SmartSubtype::Code => {
                    let weak_copy = cx.weak_entity();
                    div()
                        .id("hover-code-scroll")
                        .size_full()
                        .rounded(px(8.0))
                        .bg(palette.bg_code)
                        .px(px(9.0))
                        .py(px(7.0))
                        .overflow_hidden()
                        .child(render_selectable_text_box(
                            "hover-code-selectable",
                            &self.selectable_text,
                            10.5,
                            15.5,
                            mono_font_family(),
                            palette.text_primary,
                            Rc::new(move |sel, cx| {
                                let _ = weak_copy.update(cx, |this, cx| {
                                    this.copy_text_with_feedback("hov-copy-code", sel, cx);
                                });
                            }),
                        ))
                        .into_any_element()
                }
                SmartSubtype::Plain => {
                    let weak_copy = cx.weak_entity();
                    div()
                        .id("hover-plain-scroll")
                        .size_full()
                        .rounded(px(8.0))
                        .bg(palette.bg_code)
                        .px(px(10.0))
                        .py(px(8.0))
                        .overflow_hidden()
                        .child(render_selectable_text_box(
                            "hover-plain-selectable",
                            &self.selectable_text,
                            11.5,
                            18.0,
                            ui_font_family(),
                            palette.text_primary,
                            Rc::new(move |sel, cx| {
                                let _ = weak_copy.update(cx, |this, cx| {
                                    this.copy_text_with_feedback("hov-copy-plain", sel, cx);
                                });
                            }),
                        ))
                        .into_any_element()
                }
            },
        }
    }

    fn render_vault_hover_card(
        &self,
        entry: &VaultEntry,
        copied_key: Option<&str>,
        palette: &ThemePalette,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let user_copy_chip = self.copy_micro_chip(
            "hov-vault-user",
            &t!("preview.copy"),
            entry.username.clone(),
            copied_key,
            palette,
            cx,
        );
        let note_trimmed = entry.note.trim();
        let seq_text = if entry.auto_submit {
            "User → Tab → Pass → Enter"
        } else {
            "User → Tab → Pass"
        };

        div()
            .size_full()
            .rounded(px(HOVER_CARD_RADIUS))
            .font_family(ui_font_family())
            .text_color(palette.text_primary)
            .pt(px(10.0))
            .px(px(11.0))
            .pb(px(10.0))
            .flex()
            .flex_col()
            .gap(px(6.5))
            .overflow_hidden()
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(6.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .min_w_0()
                            .flex_1()
                            .child(
                                div()
                                    .size(px(7.0))
                                    .rounded(px(999.0))
                                    .flex_shrink_0()
                                    .bg(palette.accent_amber),
                            )
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .font_weight(ui_weight_bold())
                                    .text_color(palette.text_primary)
                                    .truncate()
                                    .child(entry.title.clone()),
                            ),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .px(px(6.0))
                            .py(px(1.5))
                            .rounded(px(4.0))
                            .bg(palette.accent_amber_soft)
                            .font_family(mono_font_family())
                            .text_size(px(9.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(palette.accent_amber)
                            .child("VAULT"),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .rounded(px(7.5))
                    .bg(palette.bg_code)
                    .px(px(9.0))
                    .py(px(6.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(6.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .font_family(mono_font_family())
                            .text_size(px(11.0))
                            .text_color(palette.text_primary)
                            .truncate()
                            .child(entry.username.clone()),
                    )
                    .child(user_copy_chip),
            )
            .child(
                div()
                    .w_full()
                    .rounded(px(7.5))
                    .bg(palette.bg_code)
                    .px(px(9.0))
                    .py(px(5.5))
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .font_family(mono_font_family())
                            .text_size(px(11.0))
                            .text_color(palette.text_muted)
                            .child("••••••••••••"),
                    )
                    .child(
                        div()
                            .font_family(mono_font_family())
                            .text_size(px(9.5))
                            .text_color(palette.accent_blue)
                            .child(seq_text),
                    ),
            )
            .when(!note_trimmed.is_empty(), |el| {
                el.child(
                    div()
                        .w_full()
                        .px(px(2.0))
                        .text_size(px(10.0))
                        .line_height(px(13.0))
                        .text_color(palette.text_muted)
                        .truncate()
                        .child(note_trimmed.to_owned()),
                )
            })
            .into_any_element()
    }
}

impl Render for HoverPreviewPopupView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let palette = self.cached_palette.clone();
        let geom = self.spec.geometry;
        let copied_key = self.active_copied_key();

        let p = if let Some(started_at) = self.entrance_started_at {
            let raw = (started_at.elapsed().as_secs_f32() * 1000.0
                / MotionSpec::IMAGE_HOVER_ENTER_MS)
                .clamp(0.0, 1.0);
            if raw < 1.0 {
                window.request_animation_frame();
                ease_out_expo_cubic(raw)
            } else {
                self.entrance_started_at = None;
                1.0
            }
        } else {
            1.0
        };

        let on_left = self.spec.opened_on_left;
        let slide_from = if on_left {
            MotionSpec::IMAGE_HOVER_SLIDE_X
        } else {
            -MotionSpec::IMAGE_HOVER_SLIDE_X
        };
        let slide_x = lerp_f32(slide_from, 0.0, p);
        let cur_opacity = lerp_f32(0.72, 1.0, p);
        let interior = self.render_card_interior(copied_key.as_deref(), &palette, cx);

        div()
            .id("hover-preview-host")
            .size_full()
            .p(px(WINDOW_SHADOW_MARGIN))
            .bg(gpui_kit::transparent_black())
            .flex()
            .items_center()
            .when(on_left, |d| d.justify_end())
            .when(!on_left, |d| d.justify_start())
            .on_mouse_move(cx.listener(Self::update_height_resize))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, cx| {
                    this.finish_height_resize(cx);
                }),
            )
            .child(
                div()
                    .id("hover-preview-card")
                    .on_hover(cx.listener(|this, hovered, window, cx| {
                        if *hovered {
                            // Activate the hover popup *before* the user's first mouse press so
                            // GPUI's asynchronous `WM_ACTIVATE -> active_status_change -> bounds_changed`
                            // cycle finishes upfront instead of cancelling `TextareaState.selecting`
                            // mid-drag on the very first text selection.
                            if !window.is_window_active() && is_own_process_foreground() {
                                activate_hover_preview_popup();
                            }
                            let text_focus = this.selectable_text.read(cx).focus_handle(cx);
                            if !text_focus.is_focused(window) {
                                window.focus(&text_focus, cx);
                            }
                        } else if !is_left_mouse_button_down()
                            && this.resizing_height.is_none()
                            && is_cursor_over_own_window() == Some(true)
                        {
                            restore_main_window_focus_from_hover_preview();
                        }
                        if this.pointer_inside != *hovered {
                            this.pointer_inside = *hovered;
                            cx.notify();
                        }
                    }))
                    .relative()
                    .left(px(slide_x))
                    .w(px(geom.card_w))
                    .h(px(geom.card_h))
                    .opacity(cur_opacity)
                    .rounded(px(HOVER_CARD_RADIUS))
                    .bg(palette.bg_surface)
                    .shadow(palette.window_shadows())
                    .child(
                        div()
                            .size_full()
                            .rounded(px(HOVER_CARD_RADIUS))
                            .overflow_hidden()
                            .child(interior),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clipboardx_model::{ClipItemId, ClipSummary};

    fn dummy_clip_item(kind: ClipKind, subtype: SmartSubtype, text: &str) -> ClipItem {
        ClipItem {
            summary: ClipSummary {
                id: ClipItemId(1),
                kind,
                subtype,
                content_hash: "h".to_owned(),
                preview_text: text.lines().next().unwrap_or("").to_owned(),
                alias: String::new(),
                ocr_text: String::new(),
                source_app_name: Some("Code".to_owned()),
                byte_size: text.len() as u64,
                is_pinned: false,
                pin_order: None,
                group_id: None,
                created_at_ms: 0,
                updated_at_ms: 0,
                sort_at_ms: 0,
                meta_json: "{}".to_owned(),
                use_count: 1,
                thumb_ref: None,
                detected_lang: Some("rust".to_owned()),
                match_snippet: None,
            },
            full_text: text.to_owned(),
            payload_inline: None,
            blob_ref: None,
        }
    }

    #[test]
    fn computes_immersive_aspect_preserving_image_dimensions() {
        let g16_9 = compute_hover_image_geometry(1920, 1080);
        assert_eq!(g16_9.card_w, 260.0);
        assert_eq!(g16_9.card_h, 146.0);

        let g1_1 = compute_hover_image_geometry(1024, 1024);
        assert_eq!(g1_1.card_w, 180.0);
        assert_eq!(g1_1.card_h, 180.0);

        let g9_16 = compute_hover_image_geometry(1080, 1920);
        assert_eq!(g9_16.card_w, 101.0);
        assert_eq!(g9_16.card_h, 180.0);

        let g32_9 = compute_hover_image_geometry(3840, 1080);
        assert_eq!(g32_9.card_w, 260.0);
        assert_eq!(g32_9.card_h, 73.0);
    }

    #[test]
    fn computes_bounded_adaptive_geometry_for_all_content_kinds() {
        let short_txt = dummy_clip_item(ClipKind::Text, SmartSubtype::Plain, "hello");
        let prep_short = PreparedPreview::from_item(&short_txt);
        let g_short = compute_spec_geometry(&HoverPreviewContent::Clip {
            item: Rc::new(short_txt),
            prepared: Rc::new(prep_short),
            image: None,
            image_orig_dims: (0, 0),
        });
        assert_eq!(g_short.card_w, 320.0);
        assert!(g_short.card_h >= 104.0 && g_short.card_h <= HOVER_POPUP_CANVAS_HEIGHT);

        let long_code = dummy_clip_item(
            ClipKind::Text,
            SmartSubtype::Code,
            &(0..50)
                .map(|i| format!("let line_{i} = {i};"))
                .collect::<Vec<_>>()
                .join("\n"),
        );
        let prep_code = PreparedPreview::from_item(&long_code);
        let g_code = compute_spec_geometry(&HoverPreviewContent::Clip {
            item: Rc::new(long_code),
            prepared: Rc::new(prep_code),
            image: None,
            image_orig_dims: (0, 0),
        });
        assert_eq!(g_code.card_w, 340.0);
        assert!(g_code.card_h <= HOVER_POPUP_CANVAS_HEIGHT);
    }

    #[test]
    fn cjk_wrapping_and_custom_height_override_work_as_expected() {
        let cjk_text = "今天认识新朋友的速度太快，主页的小按钮暂时进入“喝茶休息模式”了。\n大家不用愁，先在下面随便聊聊互相留个印象，等恢复后再一起交流。";
        let item = dummy_clip_item(ClipKind::Text, SmartSubtype::Plain, cjk_text);
        let prep = PreparedPreview::from_item(&item);
        let content = HoverPreviewContent::Clip {
            item: Rc::new(item),
            prepared: Rc::new(prep),
            image: None,
            image_orig_dims: (0, 0),
        };
        let adaptive = compute_spec_geometry(&content);
        assert!(
            adaptive.card_h >= 148.0,
            "CJK paragraph should reserve enough lines without slicing the bottom row, got {}",
            adaptive.card_h
        );
        let overridden = compute_spec_geometry_with_height(&content, Some(380.0));
        assert_eq!(overridden.card_h, 380.0);

        let clamped_high = compute_spec_geometry_with_height(&content, Some(999.0));
        assert_eq!(clamped_high.card_h, HOVER_POPUP_CANVAS_HEIGHT);

        let clamped_low = compute_spec_geometry_with_height(&content, Some(80.0));
        assert_eq!(clamped_low.card_h, AppConfig::HOVER_PREVIEW_HEIGHT_MIN);

        // Image without OCR stays aspect-preserving and ignores custom height override.
        let img_item = dummy_clip_item(ClipKind::Image, SmartSubtype::Plain, "");
        let img_prep = PreparedPreview::from_item(&img_item);
        let pure_img = HoverPreviewContent::Clip {
            item: Rc::new(img_item),
            prepared: Rc::new(img_prep),
            image: None,
            image_orig_dims: (1920, 1080),
        };
        assert!(!hover_content_supports_custom_height(&pure_img));
        assert_eq!(
            compute_spec_geometry_with_height(&pure_img, Some(380.0)).card_h,
            146.0
        );
    }
}
