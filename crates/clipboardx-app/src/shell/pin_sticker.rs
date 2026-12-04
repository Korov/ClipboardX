use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use clipboardx_model::{ClipItem, ClipKind, ClipboardPayload, SmartSubtype};
use gpui_kit::component::input::TextareaState;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, Context, Entity, FocusHandle, Focusable, FontWeight, Image, ImageSource,
    KeyDownEvent, MouseButton, MouseDownEvent, ObjectFit, Pixels, Render, ScrollDelta, ScrollEvent,
    SharedString, Window, WindowControlArea, div, img, px, size,
};
use rust_i18n::t;

use crate::history::preview::{PreparedPreview, compute_color_formats};
use crate::icons::{render_selectable_text_box, selected_textarea_snippet};
use crate::state::AppRuntime;
use crate::theme::{
    ThemePalette, contrasting_fg_for_hex, mono_font_family, parse_hex_str_hsla, ui_font_family,
    ui_weight_bold,
};

/// Logical outer transparent margin around pinned sticker windows reserved for soft ambient
/// drop shadows so white-background stickers separate cleanly from white app surfaces beneath.
/// Because `configure_pin_sticker_window()` suppresses Win11 DWM frames/borders, this compact
/// `16px` margin renders pure diffused shadow without any rectangular frame artifact.
pub const PIN_WINDOW_MARGIN: f32 = 16.0;
pub const PIN_CARD_RADIUS: f32 = 12.0;
pub const PIN_SCALE_MIN: f32 = 0.50;
pub const PIN_SCALE_MAX: f32 = 2.50;
pub const PIN_SCALE_STEP: f32 = 0.10;
pub const PIN_OPACITY_MIN: f32 = 0.30;
pub const PIN_OPACITY_MAX: f32 = 1.00;
pub const PIN_OPACITY_STEP: f32 = 0.10;
pub const PIN_OPACITY_PRESETS: [f32; 4] = [1.00, 0.80, 0.60, 0.40];

pub const PIN_IMG_BASE_MAX_W: f32 = 380.0;
pub const PIN_IMG_BASE_MAX_H: f32 = 320.0;
pub const PIN_IMG_BASE_MIN_SIDE: f32 = 120.0;

pub const PIN_NOTE_BASE_W: f32 = 336.0;
pub const PIN_NOTE_MIN_W: f32 = 252.0;
pub const PIN_NOTE_MIN_H: f32 = 152.0;
pub const PIN_NOTE_MAX_H: f32 = 360.0;
pub const PIN_NOTE_CARD_PAD: f32 = 10.0;
pub const PIN_NOTE_HEADER_H: f32 = 22.0;
pub const PIN_NOTE_FOOTER_H: f32 = 28.0;
pub const PIN_NOTE_GAP: f32 = 7.0;
pub const PIN_NOTE_WELL_PAD_X: f32 = 10.0;
pub const PIN_NOTE_WELL_PAD_TOP: f32 = 8.0;
pub const PIN_NOTE_WELL_PAD_BOTTOM: f32 = 10.0;
pub const PIN_NOTE_BOTTOM_BREATHING: f32 = 4.0;

/// Total non-content vertical chrome reserved inside a sticky note card so the scroll viewport
/// never clips the last visible line behind the bottom interactive toolbar.
pub const PIN_NOTE_CHROME_H: f32 = PIN_NOTE_CARD_PAD * 2.0
    + PIN_NOTE_HEADER_H
    + PIN_NOTE_FOOTER_H
    + PIN_NOTE_GAP * 2.0
    + PIN_NOTE_WELL_PAD_TOP
    + PIN_NOTE_WELL_PAD_BOTTOM;

pub const PIN_COLOR_BASE_W: f32 = 324.0;
pub const PIN_COLOR_BASE_H: f32 = 156.0;
pub const PIN_COLOR_MIN_W: f32 = 260.0;
pub const PIN_COLOR_MIN_H: f32 = 142.0;

/// Declarative window style contract for pinned desktop stickers.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PinWindowStyleSpec {
    pub outer_margin: f32,
    pub card_radius: f32,
    pub uses_native_drag_control_area: bool,
    pub chrome_height_note: f32,
}

/// Returns the SSOT window style parameters shared by sizing, rendering, and tests.
pub const fn pin_window_style_spec() -> PinWindowStyleSpec {
    PinWindowStyleSpec {
        outer_margin: PIN_WINDOW_MARGIN,
        card_radius: PIN_CARD_RADIUS,
        uses_native_drag_control_area: true,
        chrome_height_note: PIN_NOTE_CHROME_H,
    }
}

/// Computes `(font_px, line_px)` for sticky note body text at the given zoom scale.
pub fn compute_note_typography(scale: f32) -> (f32, f32) {
    let font_px = (11.5 * scale.clamp(0.75, 1.80)).round();
    let line_px = (font_px * 1.55).round().max(font_px + 5.0);
    (font_px, line_px)
}

/// Estimates visual wrapped line count for mixed CJK/ASCII note content inside a line budget
/// measured in full-width CJK character units.
pub fn estimate_wrapped_line_count(text: &str, max_units_per_line: f32) -> usize {
    let budget = max_units_per_line.max(8.0);
    let mut total_lines: usize = 0;

    for raw_line in text.split('\n') {
        let trimmed_cr = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if trimmed_cr.is_empty() {
            total_lines += 1;
            continue;
        }
        let mut units = 0.0_f32;
        for ch in trimmed_cr.chars() {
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

/// Computes the exact initial height for a text/code note card aligned to integer text lines so
/// the final visible line is never sliced in half by the bottom action bar.
pub fn compute_note_card_height(estimated_lines: usize) -> f32 {
    let style = pin_window_style_spec();
    let (_, base_line_px) = compute_note_typography(1.0);
    let visible_rows = estimated_lines.clamp(2, 12) as f32;
    let ideal = style.chrome_height_note + visible_rows * base_line_px + PIN_NOTE_BOTTOM_BREATHING;
    ideal.ceil().clamp(PIN_NOTE_MIN_H, PIN_NOTE_MAX_H)
}

/// Computes the initial logical `(width, height)` for a pinned image sticker preserving aspect ratio.
pub fn compute_pin_image_base_size(orig_w: u32, orig_h: u32) -> (f32, f32) {
    let w = orig_w.max(1) as f32;
    let h = orig_h.max(1) as f32;
    let fit = (PIN_IMG_BASE_MAX_W / w)
        .min(PIN_IMG_BASE_MAX_H / h)
        .min(1.0);
    let fitted_w = (w * fit).round();
    let fitted_h = (h * fit).round();
    let min_dim = fitted_w.min(fitted_h).max(1.0);
    if min_dim < PIN_IMG_BASE_MIN_SIDE {
        let up = (PIN_IMG_BASE_MIN_SIDE / min_dim)
            .min(PIN_IMG_BASE_MAX_W / fitted_w.max(1.0))
            .min(PIN_IMG_BASE_MAX_H / fitted_h.max(1.0));
        (
            (fitted_w * up)
                .round()
                .clamp(PIN_IMG_BASE_MIN_SIDE, PIN_IMG_BASE_MAX_W),
            (fitted_h * up)
                .round()
                .clamp(PIN_IMG_BASE_MIN_SIDE, PIN_IMG_BASE_MAX_H),
        )
    } else {
        (fitted_w, fitted_h)
    }
}

/// Computes initial logical `(width, height)` for a pinned sticker window based on item kind.
pub fn compute_pin_base_size(
    item: &ClipItem,
    prepared: &PreparedPreview,
    image_dims: (u32, u32),
) -> (f32, f32) {
    match item.summary.kind {
        ClipKind::Image => compute_pin_image_base_size(image_dims.0, image_dims.1),
        ClipKind::Text | ClipKind::RichText if item.summary.subtype == SmartSubtype::Color => {
            (PIN_COLOR_BASE_W, PIN_COLOR_BASE_H)
        }
        ClipKind::Files => {
            let rows = prepared.file_entries.len().clamp(1, 6) as f32;
            let file_h = (PIN_NOTE_CHROME_H + rows * 26.0 + PIN_NOTE_BOTTOM_BREATHING)
                .ceil()
                .clamp(PIN_NOTE_MIN_H, 296.0);
            (PIN_NOTE_BASE_W, file_h)
        }
        ClipKind::Text | ClipKind::RichText => {
            let content_w = PIN_NOTE_BASE_W - PIN_NOTE_CARD_PAD * 2.0 - PIN_NOTE_WELL_PAD_X * 2.0;
            let (font_px, _) = compute_note_typography(1.0);
            let max_units = (content_w / font_px).max(14.0);
            let estimated_lines = match item.summary.subtype {
                SmartSubtype::Json | SmartSubtype::Code | SmartSubtype::Jwt => {
                    let wrapped = if prepared.code_visible.is_empty() {
                        prepared.code_total_lines
                    } else {
                        estimate_wrapped_line_count(&prepared.code_visible, max_units)
                    };
                    wrapped.max(prepared.code_total_lines)
                }
                _ => {
                    let sample = if item.full_text.is_empty() {
                        item.summary.preview_text.as_str()
                    } else {
                        item.full_text.as_str()
                    };
                    let snippet: String = sample.chars().take(1200).collect();
                    estimate_wrapped_line_count(&snippet, max_units).max(prepared.line_count)
                }
            };
            (PIN_NOTE_BASE_W, compute_note_card_height(estimated_lines))
        }
    }
}

/// Computes scaled visual `(width, height)` enforcing toolbar-safe minimum dimensions per sticker type.
pub fn compute_visual_size(
    kind: ClipKind,
    subtype: SmartSubtype,
    base_w: f32,
    base_h: f32,
    scale: f32,
) -> (f32, f32) {
    let clamped_scale = scale.clamp(PIN_SCALE_MIN, PIN_SCALE_MAX);
    let raw_w = (base_w * clamped_scale).round();
    let raw_h = (base_h * clamped_scale).round();
    match kind {
        ClipKind::Image => (raw_w.max(120.0), raw_h.max(90.0)),
        ClipKind::Text | ClipKind::RichText if subtype == SmartSubtype::Color => {
            (raw_w.max(PIN_COLOR_MIN_W), raw_h.max(PIN_COLOR_MIN_H))
        }
        _ => (raw_w.max(PIN_NOTE_MIN_W), raw_h.max(PIN_NOTE_MIN_H)),
    }
}

/// Steps the sticker zoom scale smoothly within `[PIN_SCALE_MIN, PIN_SCALE_MAX]`.
pub fn step_pin_scale(current: f32, delta_steps: f32) -> f32 {
    let raw = current + delta_steps * PIN_SCALE_STEP;
    ((raw * 20.0).round() / 20.0).clamp(PIN_SCALE_MIN, PIN_SCALE_MAX)
}

/// Steps the sticker opacity smoothly within `[PIN_OPACITY_MIN, PIN_OPACITY_MAX]`.
pub fn step_pin_opacity(current: f32, delta_steps: f32) -> f32 {
    let raw = current + delta_steps * PIN_OPACITY_STEP;
    ((raw * 20.0).round() / 20.0).clamp(PIN_OPACITY_MIN, PIN_OPACITY_MAX)
}

/// Cycles clickable opacity presets `100% -> 80% -> 60% -> 40% -> 100%`.
pub fn cycle_pin_opacity(current: f32) -> f32 {
    for preset in PIN_OPACITY_PRESETS {
        if current > preset + 0.03 {
            return preset;
        }
    }
    PIN_OPACITY_PRESETS[0]
}

/// Computes a staggered `(dx, dy)` pixel offset so multiple simultaneous stickers never stack identically.
pub fn next_cascade_offset(seq: u64) -> (f32, f32) {
    let slot = (seq % 6) as f32;
    (slot * 28.0, slot * 28.0)
}

/// Payload snapshot pinned onto the desktop in an independent always-on-top borderless window.
#[derive(Clone)]
pub struct PinStickerPayload {
    pub sticker_id: u64,
    pub item: Rc<ClipItem>,
    pub prepared: Rc<PreparedPreview>,
    pub image: Option<Arc<Image>>,
    pub base_w: f32,
    pub base_h: f32,
}

type CloseStickerCallback = Rc<dyn Fn(u64, &mut App)>;

/// Independent borderless always-on-top sticker window ("Pin to Screen").
/// Supports image pins (hover capsule toolbar), text/code/file notes, and color swatch stickers
/// with drag-anywhere native window movement, clickable zoom/opacity/reset/copy/close controls,
/// wheel zoom, Ctrl+wheel opacity, and double-click / Esc dismissal.
pub struct PinStickerView {
    runtime: Rc<AppRuntime>,
    payload: PinStickerPayload,
    note_textarea: Entity<TextareaState>,
    on_close: CloseStickerCallback,
    focus_handle: FocusHandle,
    palette: ThemePalette,
    scale: f32,
    opacity: f32,
    card_hovered: bool,
    toolbar_hovered: bool,
    copied_feedback: Option<(String, Instant)>,
}

fn initial_pin_note_text(payload: &PinStickerPayload) -> String {
    let summary = &payload.item.summary;
    if summary.kind == ClipKind::Image
        || summary.kind == ClipKind::Files
        || summary.subtype == SmartSubtype::Color
    {
        return String::new();
    }
    let is_code = matches!(summary.subtype, SmartSubtype::Code | SmartSubtype::Json);
    if is_code && !payload.prepared.code_visible.is_empty() {
        payload.prepared.code_visible.clone()
    } else if payload.item.full_text.is_empty() {
        summary.preview_text.clone()
    } else {
        payload.item.full_text.chars().take(4000).collect()
    }
}

impl Focusable for PinStickerView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl PinStickerView {
    pub fn new(
        runtime: Rc<AppRuntime>,
        payload: PinStickerPayload,
        on_close: CloseStickerCallback,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let cfg = runtime.snapshot_config();
        let palette = ThemePalette::resolve_for_config(&cfg, window.appearance());
        let initial_opacity = (f32::from(cfg.pin_default_opacity_percent.clamp(30, 100)) / 100.0)
            .clamp(PIN_OPACITY_MIN, PIN_OPACITY_MAX);
        let initial_text = initial_pin_note_text(&payload);
        let note_textarea = cx.new(|cx| {
            TextareaState::new(window, cx)
                .soft_wrap(true)
                .default_value(initial_text)
        });
        let focus_handle = cx.focus_handle();
        window.focus(&focus_handle, cx);
        Self {
            runtime,
            payload,
            note_textarea,
            on_close,
            focus_handle,
            palette,
            scale: 1.0,
            opacity: initial_opacity,
            card_hovered: false,
            toolbar_hovered: false,
            copied_feedback: None,
        }
    }

    pub fn sync_theme(&mut self, window: &Window, cx: &mut Context<'_, Self>) {
        let cfg = self.runtime.snapshot_config();
        self.palette = ThemePalette::resolve_for_config(&cfg, window.appearance());
        cx.notify();
    }

    fn visual_size(&self) -> (f32, f32) {
        compute_visual_size(
            self.payload.item.summary.kind,
            self.payload.item.summary.subtype,
            self.payload.base_w,
            self.payload.base_h,
            self.scale,
        )
    }

    fn apply_window_size(&self, window: &mut Window) {
        let (w, h) = self.visual_size();
        let (total_w, total_h) = pin_window_total_size(w, h);
        window.resize(size(total_w, total_h));
    }

    fn adjust_scale(&mut self, delta_steps: f32, window: &mut Window, cx: &mut Context<'_, Self>) {
        let next = step_pin_scale(self.scale, delta_steps);
        if (next - self.scale).abs() > 0.001 {
            self.scale = next;
            self.apply_window_size(window);
            cx.notify();
        }
    }

    fn reset_scale_only(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if (self.scale - 1.0).abs() > 0.001 {
            self.scale = 1.0;
            self.apply_window_size(window);
            cx.notify();
        }
    }

    fn reset_view(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let changed = (self.scale - 1.0).abs() > 0.001 || (self.opacity - 1.0).abs() > 0.001;
        self.scale = 1.0;
        self.opacity = 1.0;
        if changed {
            self.apply_window_size(window);
            cx.notify();
        }
    }

    fn cycle_opacity(&mut self, cx: &mut Context<'_, Self>) {
        let next = cycle_pin_opacity(self.opacity);
        if (next - self.opacity).abs() > 0.001 {
            self.opacity = next;
            cx.notify();
        }
    }

    fn is_image_toolbar_visible(&self) -> bool {
        self.card_hovered || self.toolbar_hovered || self.copied_feedback.is_some()
    }

    fn close_self(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let sid = self.payload.sticker_id;
        let on_close = Rc::clone(&self.on_close);
        window.remove_window();
        cx.defer(move |cx| {
            on_close(sid, cx);
        });
    }

    fn set_copied_toast(&mut self, msg: String, cx: &mut Context<'_, Self>) {
        let now = Instant::now();
        self.copied_feedback = Some((msg, now));
        cx.notify();
        cx.spawn(async move |weak, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(1400))
                .await;
            let _ = weak.update(cx, |this, cx| {
                if this
                    .copied_feedback
                    .as_ref()
                    .is_some_and(|(_, ts)| *ts == now)
                {
                    this.copied_feedback = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn copy_primary_content(&mut self, cx: &mut Context<'_, Self>) {
        if let Some(selected) = selected_textarea_snippet(&self.note_textarea, cx) {
            self.copy_plain_snippet(selected, cx);
            return;
        }
        let id = self.payload.item.summary.id;
        if self.runtime.execute_paste(id, false, true).is_ok() {
            self.set_copied_toast(t!("pin.copied").to_string(), cx);
        }
    }

    fn copy_plain_snippet(&mut self, text: String, cx: &mut Context<'_, Self>) {
        let payload = ClipboardPayload::Text { plain: text };
        if self
            .runtime
            .execute_paste_payload(self.payload.item.summary.id, payload, true)
            .is_ok()
        {
            self.set_copied_toast(t!("pin.copied").to_string(), cx);
        }
    }

    fn handle_key_down(
        &mut self,
        ev: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let key = ev.keystroke.key.as_str();
        let secondary = ev.keystroke.modifiers.secondary(cx);
        match key {
            "escape" => {
                self.close_self(window, cx);
                cx.stop_propagation();
            }
            "c" if secondary => {
                self.copy_primary_content(cx);
                cx.stop_propagation();
            }
            "0" if secondary => {
                self.reset_view(window, cx);
                cx.stop_propagation();
            }
            "=" | "+" if secondary => {
                self.adjust_scale(1.0, window, cx);
                cx.stop_propagation();
            }
            "-" if secondary => {
                self.adjust_scale(-1.0, window, cx);
                cx.stop_propagation();
            }
            _ => {}
        }
    }

    fn handle_scroll_wheel(
        &mut self,
        ev: &ScrollEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let dy = match ev.delta {
            ScrollDelta::Lines(p) => p.y,
            ScrollDelta::Pixels(p) => f32::from(p.y) / 36.0,
        };
        if dy.abs() < 0.01 {
            return;
        }
        let step_dir = if dy > 0.0 { 1.0 } else { -1.0 };
        let ctrl_or_cmd = ev.modifiers.control || ev.modifiers.platform;
        if ctrl_or_cmd {
            let next = step_pin_opacity(self.opacity, step_dir);
            if (next - self.opacity).abs() > 0.001 {
                self.opacity = next;
                cx.notify();
            }
            cx.stop_propagation();
            return;
        }

        // Plain wheel zooms image & color stickers directly; for text/code/file notes, Shift+wheel
        // zooms so regular wheel scrolling moves smoothly through long note bodies.
        let is_zoomable_directly = self.payload.item.summary.kind == ClipKind::Image
            || self.payload.item.summary.subtype == SmartSubtype::Color;
        if is_zoomable_directly || ev.modifiers.shift {
            self.adjust_scale(step_dir, window, cx);
            cx.stop_propagation();
        }
    }

    fn handle_card_mouse_down(
        &mut self,
        ev: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if ev.click_count >= 2 {
            if self.runtime.snapshot_config().pin_double_click_close {
                self.close_self(window, cx);
            }
            // Always stop double-click propagation so Windows `WM_NCLBUTTONDBLCLK` on `HTCAPTION`
            // never maximizes the frameless sticker window even when double-click-close is off.
            cx.stop_propagation();
            return;
        }
        #[cfg(not(target_os = "windows"))]
        {
            window.start_window_move();
        }
        #[cfg(target_os = "windows")]
        {
            let _ = (window, cx);
        }
    }

    /// Builds the compact zero-border interactive action bar shared by note and color stickers.
    fn render_footer_toolbar(
        &self,
        id_prefix: &'static str,
        include_copy: bool,
        palette: &ThemePalette,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let scale_pct = (self.scale * 100.0).round() as u32;
        let opacity_pct = (self.opacity * 100.0).round() as u32;
        let can_zoom_out = self.scale > PIN_SCALE_MIN + 0.001;
        let can_zoom_in = self.scale < PIN_SCALE_MAX - 0.001;
        let is_modified = (self.scale - 1.0).abs() > 0.001 || (self.opacity - 1.0).abs() > 0.001;

        let mut bar = div()
            .id(SharedString::from(format!("{id_prefix}-toolbar")))
            .occlude()
            .w_full()
            .h(px(PIN_NOTE_FOOTER_H))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(6.0))
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .child(
                // Segmented zoom capsule: [-] [100%] [+]
                div()
                    .p(px(2.0))
                    .rounded(px(7.0))
                    .bg(palette.bg_code)
                    .flex()
                    .items_center()
                    .gap(px(2.0))
                    .child(pin_step_button(
                        SharedString::from(format!("{id_prefix}-zoom-out")),
                        "−",
                        can_zoom_out,
                        palette,
                        cx.listener(|this, _, win, cx| {
                            this.adjust_scale(-1.0, win, cx);
                        }),
                    ))
                    .child(pin_inline_pill(
                        SharedString::from(format!("{id_prefix}-zoom-pct")),
                        format!("{scale_pct}%"),
                        if (self.scale - 1.0).abs() > 0.001 {
                            palette.accent_blue
                        } else {
                            palette.text_primary
                        },
                        palette.bg_surface,
                        true,
                        palette,
                        cx.listener(|this, _, win, cx| {
                            this.reset_scale_only(win, cx);
                        }),
                    ))
                    .child(pin_step_button(
                        SharedString::from(format!("{id_prefix}-zoom-in")),
                        "+",
                        can_zoom_in,
                        palette,
                        cx.listener(|this, _, win, cx| {
                            this.adjust_scale(1.0, win, cx);
                        }),
                    )),
            );

        let mut right_group = div()
            .flex()
            .items_center()
            .gap(px(4.0))
            .child(pin_inline_pill(
                SharedString::from(format!("{id_prefix}-opacity")),
                format!("{} {opacity_pct}%", t!("pin.opacity_short")),
                if (self.opacity - 1.0).abs() > 0.001 {
                    palette.accent_purple
                } else {
                    palette.text_secondary
                },
                if (self.opacity - 1.0).abs() > 0.001 {
                    palette.accent_purple_soft
                } else {
                    palette.bg_elevated
                },
                false,
                palette,
                cx.listener(|this, _, _, cx| {
                    this.cycle_opacity(cx);
                }),
            ))
            .child(pin_inline_pill(
                SharedString::from(format!("{id_prefix}-reset")),
                "1:1".to_owned(),
                if is_modified {
                    palette.accent_blue
                } else {
                    palette.text_muted
                },
                if is_modified {
                    palette.accent_blue_soft
                } else {
                    palette.bg_elevated
                },
                true,
                palette,
                cx.listener(|this, _, win, cx| {
                    this.reset_view(win, cx);
                }),
            ));

        if include_copy {
            right_group = right_group.child(pin_inline_pill(
                SharedString::from(format!("{id_prefix}-copy")),
                t!("pin.copy").to_string(),
                palette.accent_blue,
                palette.accent_blue_soft,
                false,
                palette,
                cx.listener(|this, _, _, cx| {
                    this.copy_primary_content(cx);
                }),
            ));
        }

        bar = bar.child(right_group);
        bar.into_any_element()
    }

    fn render_image_sticker(
        &self,
        w: f32,
        h: f32,
        palette: &ThemePalette,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let scale_pct = (self.scale * 100.0).round() as u32;
        let opacity_pct = (self.opacity * 100.0).round() as u32;
        let ocr_text = self.payload.item.summary.ocr_text.trim().to_owned();
        let has_ocr = !ocr_text.is_empty();
        let item_id = self.payload.item.summary.id;
        let toast = self.copied_feedback.as_ref().map(|(m, _)| m.clone());
        let compact_bar = w < 268.0;
        let can_zoom_out = self.scale > PIN_SCALE_MIN + 0.001;
        let can_zoom_in = self.scale < PIN_SCALE_MAX - 0.001;

        let mut root = div()
            .id("pin-image-body")
            .relative()
            .w(px(w))
            .h(px(h))
            .rounded(px(PIN_CARD_RADIUS))
            .overflow_hidden()
            .bg(palette.bg_surface)
            .flex()
            .items_center()
            .justify_center()
            .child(if let Some(image) = &self.payload.image {
                img(ImageSource::Image(Arc::clone(image)))
                    .size_full()
                    .rounded(px(PIN_CARD_RADIUS))
                    .object_fit(ObjectFit::Cover)
                    .into_any_element()
            } else {
                div()
                    .text_size(px(11.0))
                    .text_color(palette.text_muted)
                    .child(t!("preview.image_loading").to_string())
                    .into_any_element()
            });

        if self.is_image_toolbar_visible() {
            let mut bar = div()
                .id("pin-image-hover-bar")
                .occlude()
                .px(px(6.0))
                .py(px(4.0))
                .rounded(px(999.0))
                .bg(palette.bg_elevated)
                .shadow(palette.window_shadows())
                .flex()
                .items_center()
                .gap(px(4.0))
                .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                    if this.toolbar_hovered != *hovered {
                        this.toolbar_hovered = *hovered;
                        cx.notify();
                    }
                }))
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                });

            if let Some(msg) = toast {
                bar = bar.child(
                    div()
                        .px(px(8.0))
                        .py(px(2.0))
                        .rounded(px(999.0))
                        .bg(palette.accent_green_soft)
                        .text_size(px(10.0))
                        .line_height(px(13.0))
                        .font_weight(ui_weight_bold())
                        .text_color(palette.accent_green)
                        .child(msg),
                );
            } else {
                if !compact_bar {
                    bar = bar.child(pin_action_chip(
                        "pin-img-zoom-out",
                        "−",
                        if can_zoom_out {
                            palette.text_primary
                        } else {
                            palette.text_muted
                        },
                        true,
                        palette,
                        cx.listener(|this, _, win, cx| {
                            this.adjust_scale(-1.0, win, cx);
                        }),
                    ));
                }
                bar = bar.child(pin_action_chip(
                    "pin-img-zoom-reset",
                    &format!("{scale_pct}%"),
                    palette.text_primary,
                    true,
                    palette,
                    cx.listener(|this, _, win, cx| {
                        this.reset_view(win, cx);
                    }),
                ));
                if !compact_bar {
                    bar = bar.child(pin_action_chip(
                        "pin-img-zoom-in",
                        "+",
                        if can_zoom_in {
                            palette.text_primary
                        } else {
                            palette.text_muted
                        },
                        true,
                        palette,
                        cx.listener(|this, _, win, cx| {
                            this.adjust_scale(1.0, win, cx);
                        }),
                    ));
                }

                bar = bar
                    .child(pin_action_chip(
                        "pin-img-opacity",
                        &format!("{opacity_pct}%"),
                        if (self.opacity - 1.0).abs() > 0.001 {
                            palette.accent_purple
                        } else {
                            palette.text_secondary
                        },
                        true,
                        palette,
                        cx.listener(|this, _, _, cx| {
                            this.cycle_opacity(cx);
                        }),
                    ))
                    .child(pin_action_chip(
                        "pin-act-ocr",
                        "OCR",
                        palette.accent_purple,
                        true,
                        palette,
                        cx.listener(move |this, _, _, cx| {
                            if has_ocr {
                                this.copy_plain_snippet(ocr_text.clone(), cx);
                            } else {
                                this.runtime.trigger_ocr_now(item_id);
                                this.set_copied_toast(t!("pin.ocr_triggered").to_string(), cx);
                            }
                        }),
                    ))
                    .child(pin_action_chip(
                        "pin-act-copy",
                        &t!("pin.copy"),
                        palette.accent_blue,
                        false,
                        palette,
                        cx.listener(|this, _, _, cx| {
                            this.copy_primary_content(cx);
                        }),
                    ))
                    .child(pin_action_chip(
                        "pin-act-close",
                        "×",
                        palette.accent_red,
                        false,
                        palette,
                        cx.listener(|this, _, win, cx| {
                            this.close_self(win, cx);
                        }),
                    ));
            }

            root = root.child(
                div()
                    .absolute()
                    .bottom(px(8.0))
                    .left_0()
                    .right_0()
                    .flex()
                    .justify_center()
                    .child(bar),
            );
        }

        root.into_any_element()
    }

    fn render_color_sticker(
        &self,
        w: f32,
        h: f32,
        palette: &ThemePalette,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let hex_raw = if self.payload.prepared.color_hex.is_empty() {
            self.payload.item.summary.preview_text.trim().to_owned()
        } else {
            self.payload.prepared.color_hex.clone()
        };
        let fmt = self
            .payload
            .prepared
            .color_formats
            .clone()
            .unwrap_or_else(|| compute_color_formats(&hex_raw));
        let swatch_bg = parse_hex_str_hsla(&fmt.hex).unwrap_or(palette.accent_blue);
        let swatch_fg = contrasting_fg_for_hex(&fmt.hex);
        let swatch_w = (96.0 * self.scale).round().clamp(72.0, 180.0);
        let toast = self.copied_feedback.as_ref().map(|(m, _)| m.clone());

        let hex_val = fmt.hex.clone();
        let rgb_val = fmt.rgb.clone();
        let oklch_val = fmt.oklch.clone();

        div()
            .id("pin-color-body")
            .w(px(w))
            .h(px(h))
            .rounded(px(PIN_CARD_RADIUS))
            .overflow_hidden()
            .bg(palette.bg_surface)
            .p(px(10.0))
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(px(10.0))
                    .child(
                        div()
                            .w(px(swatch_w))
                            .h_full()
                            .flex_shrink_0()
                            .rounded(px(9.0))
                            .bg(swatch_bg)
                            .p(px(8.0))
                            .flex()
                            .flex_col()
                            .justify_between()
                            .child(
                                div()
                                    .font_family(mono_font_family())
                                    .text_size(px(9.0))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(swatch_fg)
                                    .child(format!("WCAG {:.1}", fmt.vs_white.max(fmt.vs_black))),
                            )
                            .child(
                                div()
                                    .font_family(mono_font_family())
                                    .text_size(px((12.0 * self.scale.clamp(0.85, 1.35)).round()))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(swatch_fg)
                                    .truncate()
                                    .child(fmt.hex.clone()),
                            ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .flex()
                            .flex_col()
                            .justify_between()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .w_full()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(6.0))
                                    .child(
                                        div()
                                            .text_size(px(10.5))
                                            .line_height(px(14.0))
                                            .font_weight(ui_weight_bold())
                                            .text_color(if toast.is_some() {
                                                palette.accent_green
                                            } else {
                                                palette.text_primary
                                            })
                                            .truncate()
                                            .child(toast.unwrap_or_else(|| {
                                                t!("pin.color_title").to_string()
                                            })),
                                    )
                                    .child(
                                        div()
                                            .id("pin-color-close")
                                            .occlude()
                                            .cursor_pointer()
                                            .size(px(18.0))
                                            .rounded(px(5.0))
                                            .bg(palette.bg_elevated)
                                            .hover(|s| s.bg(palette.bg_hover))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .text_size(px(11.0))
                                            .text_color(palette.text_muted)
                                            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                cx.stop_propagation();
                                            })
                                            .on_click(cx.listener(|this, _, win, cx| {
                                                this.close_self(win, cx);
                                            }))
                                            .child("×"),
                                    ),
                            )
                            .child(color_copy_row(
                                "pin-c-hex",
                                "HEX",
                                &fmt.hex,
                                palette,
                                cx.listener(move |this, _, _, cx| {
                                    this.copy_plain_snippet(hex_val.clone(), cx);
                                }),
                            ))
                            .child(color_copy_row(
                                "pin-c-rgb",
                                "RGB",
                                &fmt.rgb,
                                palette,
                                cx.listener(move |this, _, _, cx| {
                                    this.copy_plain_snippet(rgb_val.clone(), cx);
                                }),
                            ))
                            .child(color_copy_row(
                                "pin-c-oklch",
                                "OKLCH",
                                &fmt.oklch,
                                palette,
                                cx.listener(move |this, _, _, cx| {
                                    this.copy_plain_snippet(oklch_val.clone(), cx);
                                }),
                            )),
                    ),
            )
            .child(self.render_footer_toolbar("pin-color", false, palette, cx))
            .into_any_element()
    }

    fn render_note_sticker(
        &self,
        w: f32,
        h: f32,
        palette: &ThemePalette,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let summary = &self.payload.item.summary;
        let is_code = matches!(
            summary.subtype,
            SmartSubtype::Code | SmartSubtype::Json | SmartSubtype::Jwt | SmartSubtype::Url
        );
        let title = if !summary.alias.trim().is_empty() {
            summary.alias.trim().to_owned()
        } else if let Some(app) = &summary.source_app_name {
            format!("{app} · {}", t!("pin.note_tag"))
        } else {
            t!("pin.note_title").to_string()
        };
        let (font_px, line_px) = compute_note_typography(self.scale);
        let toast = self.copied_feedback.as_ref().map(|(m, _)| m.clone());

        let body_el: AnyElement = if summary.kind == ClipKind::Files {
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .children(self.payload.prepared.file_entries.iter().take(24).map(
                    |(path, exists)| {
                        div()
                            .w_full()
                            .px(px(8.0))
                            .py(px(4.0))
                            .rounded(px(6.0))
                            .bg(palette.bg_surface)
                            .font_family(mono_font_family())
                            .text_size(px(10.0))
                            .line_height(px(14.0))
                            .text_color(if *exists {
                                palette.text_primary
                            } else {
                                palette.text_muted
                            })
                            .truncate()
                            .child(path.clone())
                    },
                ))
                .into_any_element()
        } else if is_code && !self.payload.prepared.code_visible.is_empty() {
            let weak_copy = cx.weak_entity();
            render_selectable_text_box(
                "pin-note-code-selectable",
                &self.note_textarea,
                font_px,
                line_px,
                mono_font_family(),
                palette.text_primary,
                Rc::new(move |sel, cx| {
                    let _ = weak_copy.update(cx, |this, cx| {
                        this.copy_plain_snippet(sel, cx);
                    });
                }),
            )
        } else {
            let weak_copy = cx.weak_entity();
            render_selectable_text_box(
                "pin-note-plain-selectable",
                &self.note_textarea,
                font_px,
                line_px,
                ui_font_family(),
                palette.text_primary,
                Rc::new(move |sel, cx| {
                    let _ = weak_copy.update(cx, |this, cx| {
                        this.copy_plain_snippet(sel, cx);
                    });
                }),
            )
        };
        let has_selection = selected_textarea_snippet(&self.note_textarea, cx).is_some();

        div()
            .id("pin-note-body")
            .w(px(w))
            .h(px(h))
            .rounded(px(PIN_CARD_RADIUS))
            .overflow_hidden()
            .bg(palette.bg_surface)
            .p(px(PIN_NOTE_CARD_PAD))
            .flex()
            .flex_col()
            .gap(px(PIN_NOTE_GAP))
            .child(
                div()
                    .w_full()
                    .h(px(PIN_NOTE_HEADER_H))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .size(px(7.0))
                                    .flex_shrink_0()
                                    .rounded(px(999.0))
                                    .bg(palette.accent_blue),
                            )
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .line_height(px(15.0))
                                    .font_weight(ui_weight_bold())
                                    .text_color(if toast.is_some() {
                                        palette.accent_green
                                    } else {
                                        palette.text_primary
                                    })
                                    .truncate()
                                    .child(toast.unwrap_or(title)),
                            ),
                    )
                    .child(
                        div()
                            .id("pin-note-header-actions")
                            .occlude()
                            .flex()
                            .items_center()
                            .gap(px(5.0))
                            .flex_shrink_0()
                            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                cx.stop_propagation();
                            })
                            .child(
                                div()
                                    .id("pin-note-copy")
                                    .cursor_pointer()
                                    .px(px(8.0))
                                    .py(px(3.0))
                                    .rounded(px(6.0))
                                    .bg(palette.accent_blue_soft)
                                    .hover(|s| s.bg(palette.bg_selected))
                                    .text_size(px(10.0))
                                    .line_height(px(13.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.accent_blue)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.copy_primary_content(cx);
                                    }))
                                    .child(if has_selection {
                                        t!("pin.copy_selected").to_string()
                                    } else {
                                        t!("pin.copy").to_string()
                                    }),
                            )
                            .child(
                                div()
                                    .id("pin-note-close")
                                    .cursor_pointer()
                                    .size(px(20.0))
                                    .rounded(px(6.0))
                                    .bg(palette.bg_elevated)
                                    .hover(|s| s.bg(palette.bg_hover))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_size(px(12.0))
                                    .text_color(palette.text_muted)
                                    .on_click(cx.listener(|this, _, win, cx| {
                                        this.close_self(win, cx);
                                    }))
                                    .child("×"),
                            ),
                    ),
            )
            .child(if summary.kind == ClipKind::Files {
                div()
                    .id("pin-note-scroll")
                    .occlude()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .rounded(px(8.0))
                    .bg(palette.bg_window)
                    .overflow_y_scroll()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    .child(
                        div()
                            .w_full()
                            .px(px(PIN_NOTE_WELL_PAD_X))
                            .pt(px(PIN_NOTE_WELL_PAD_TOP))
                            .pb(px(PIN_NOTE_WELL_PAD_BOTTOM))
                            .child(body_el),
                    )
                    .into_any_element()
            } else {
                // Avoid nesting an outer `overflow_y_scroll()` around `Textarea` (which manages
                // its own viewport scroll): nested scroll collapses `h(relative(1.0))` to a tiny
                // strip and causes aggressive drag-to-scroll jumps on click.
                div()
                    .id("pin-note-scroll")
                    .occlude()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .rounded(px(8.0))
                    .bg(if is_code {
                        palette.bg_code
                    } else {
                        palette.bg_window
                    })
                    .px(px(PIN_NOTE_WELL_PAD_X))
                    .pt(px(PIN_NOTE_WELL_PAD_TOP))
                    .pb(px(PIN_NOTE_WELL_PAD_BOTTOM))
                    .overflow_hidden()
                    .child(body_el)
                    .into_any_element()
            })
            .child(self.render_footer_toolbar("pin-note", false, palette, cx))
            .into_any_element()
    }
}

fn pin_sticker_shadows(is_dark: bool) -> Vec<gpui_kit::BoxShadow> {
    let (primary_alpha, contact_alpha) = if is_dark { (0.42, 0.24) } else { (0.20, 0.10) };
    vec![
        gpui_kit::BoxShadow {
            color: gpui_kit::hsla(0.0, 0.0, 0.0, primary_alpha),
            offset: gpui_kit::point(px(0.0), px(4.0)),
            blur_radius: px(12.0),
            spread_radius: px(-2.0),
            inset: false,
        },
        gpui_kit::BoxShadow {
            color: gpui_kit::hsla(0.0, 0.0, 0.0, contact_alpha),
            offset: gpui_kit::point(px(0.0), px(1.0)),
            blur_radius: px(4.0),
            spread_radius: px(0.0),
            inset: false,
        },
    ]
}

impl Render for PinStickerView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let palette = self.palette.clone();
        let style = pin_window_style_spec();
        let (w, h) = self.visual_size();

        let card: AnyElement = match self.payload.item.summary.kind {
            ClipKind::Image => self.render_image_sticker(w, h, &palette, cx),
            ClipKind::Text | ClipKind::RichText
                if self.payload.item.summary.subtype == SmartSubtype::Color =>
            {
                self.render_color_sticker(w, h, &palette, cx)
            }
            _ => self.render_note_sticker(w, h, &palette, cx),
        };

        let mut shell = div()
            .id("pin-sticker-shell")
            .w(px(w))
            .h(px(h))
            .rounded(px(style.card_radius))
            .shadow(pin_sticker_shadows(palette.is_dark))
            .opacity(self.opacity)
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                if this.card_hovered != *hovered {
                    this.card_hovered = *hovered;
                    cx.notify();
                }
            }))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::handle_card_mouse_down))
            .on_scroll(cx.listener(Self::handle_scroll_wheel))
            .child(
                div()
                    .size_full()
                    .rounded(px(style.card_radius))
                    .overflow_hidden()
                    .child(card),
            );
        if style.uses_native_drag_control_area {
            shell = shell.window_control_area(WindowControlArea::Drag);
        }

        div()
            .id(SharedString::from(format!(
                "pin-sticker-host-{}",
                self.payload.sticker_id
            )))
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::handle_key_down))
            .size_full()
            .p(px(style.outer_margin))
            .bg(gpui_kit::transparent_black())
            .font_family(ui_font_family())
            .child(shell)
    }
}

fn pin_step_button(
    id: SharedString,
    label: &'static str,
    enabled: bool,
    palette: &ThemePalette,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let mut el = div()
        .id(id)
        .w(px(20.0))
        .h(px(20.0))
        .rounded(px(5.0))
        .bg(palette.bg_surface)
        .flex()
        .items_center()
        .justify_center()
        .font_family(mono_font_family())
        .text_size(px(11.0))
        .line_height(px(12.0))
        .font_weight(FontWeight::BOLD)
        .text_color(if enabled {
            palette.text_primary
        } else {
            palette.text_muted
        });
    if enabled {
        el = el
            .cursor_pointer()
            .hover(|s| s.bg(palette.bg_hover))
            .on_click(on_click);
    }
    el.child(label).into_any_element()
}

fn pin_inline_pill(
    id: SharedString,
    label: String,
    color: gpui_kit::Hsla,
    bg: gpui_kit::Hsla,
    mono: bool,
    palette: &ThemePalette,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let mut el = div()
        .id(id)
        .cursor_pointer()
        .h(px(20.0))
        .px(px(7.0))
        .rounded(px(5.0))
        .bg(bg)
        .hover(|s| s.bg(palette.bg_hover))
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(9.5))
        .line_height(px(12.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(color)
        .on_click(on_click);
    if mono {
        el = el.font_family(mono_font_family());
    }
    el.child(label).into_any_element()
}

fn pin_action_chip(
    id: &'static str,
    label: &str,
    color: gpui_kit::Hsla,
    mono: bool,
    palette: &ThemePalette,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let mut el = div()
        .id(id)
        .cursor_pointer()
        .px(px(7.0))
        .py(px(2.5))
        .rounded(px(999.0))
        .bg(palette.bg_surface)
        .hover(|s| s.bg(palette.bg_hover))
        .text_size(px(9.5))
        .line_height(px(12.0))
        .font_weight(FontWeight::BOLD)
        .text_color(color)
        .on_click(on_click);
    if mono {
        el = el.font_family(mono_font_family());
    }
    el.child(label.to_owned()).into_any_element()
}

fn color_copy_row(
    id: &'static str,
    tag: &'static str,
    value: &str,
    palette: &ThemePalette,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    div()
        .id(id)
        .occlude()
        .cursor_pointer()
        .w_full()
        .px(px(8.0))
        .py(px(3.0))
        .rounded(px(6.0))
        .bg(palette.bg_window)
        .hover(|s| s.bg(palette.bg_hover))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(6.0))
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        })
        .on_click(on_click)
        .child(
            div()
                .font_family(mono_font_family())
                .text_size(px(9.0))
                .font_weight(FontWeight::BOLD)
                .text_color(palette.text_muted)
                .child(tag),
        )
        .child(
            div()
                .font_family(mono_font_family())
                .text_size(px(9.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette.text_primary)
                .truncate()
                .child(value.to_owned()),
        )
        .into_any_element()
}

/// Computes window total bounds `(total_w, total_h)` matching the tight sticker frame with zero
/// oversized transparent outer shadow box.
pub fn pin_window_total_size(base_w: f32, base_h: f32) -> (Pixels, Pixels) {
    let pad = pin_window_style_spec().outer_margin * 2.0;
    (px(base_w + pad), px(base_h + pad))
}

#[cfg(test)]
mod tests {
    use super::*;
    use clipboardx_model::{ClipItemId, ClipSummary};

    fn make_text_item(text: &str, subtype: SmartSubtype) -> ClipItem {
        ClipItem {
            summary: ClipSummary {
                id: ClipItemId(1),
                content_hash: "test-hash".to_owned(),
                kind: ClipKind::Text,
                subtype,
                detected_lang: None,
                preview_text: text.chars().take(120).collect(),
                alias: String::new(),
                ocr_text: String::new(),
                thumb_ref: None,
                source_app_name: Some("Notepad".to_owned()),
                is_pinned: false,
                pin_order: None,
                group_id: None,
                use_count: 1,
                byte_size: text.len() as u64,
                meta_json: "{}".to_owned(),
                created_at_ms: 0,
                updated_at_ms: 0,
                sort_at_ms: 0,
                match_snippet: None,
            },
            full_text: text.to_owned(),
            payload_inline: None,
            blob_ref: None,
        }
    }

    #[test]
    fn pin_window_style_reserves_compact_shadow_margin_and_soft_shadows() {
        let spec = pin_window_style_spec();
        assert_eq!(spec.outer_margin, PIN_WINDOW_MARGIN);
        assert!(spec.outer_margin > 0.0 && spec.outer_margin <= 20.0);
        assert!(spec.uses_native_drag_control_area);
        assert_eq!(spec.card_radius, PIN_CARD_RADIUS);

        let (tw, th) = pin_window_total_size(336.0, 210.0);
        assert_eq!(f32::from(tw), 336.0 + PIN_WINDOW_MARGIN * 2.0);
        assert_eq!(f32::from(th), 210.0 + PIN_WINDOW_MARGIN * 2.0);
        assert_eq!(pin_sticker_shadows(false).len(), 2);
        assert_eq!(pin_sticker_shadows(true).len(), 2);
    }

    #[test]
    fn pin_image_base_size_preserves_aspect_ratio_and_bounds() {
        let (w, h) = compute_pin_image_base_size(1920, 1080);
        assert_eq!(w, 380.0);
        assert!((h - 214.0).abs() <= 1.0);

        let (pw, ph) = compute_pin_image_base_size(600, 1200);
        assert_eq!(ph, 320.0);
        assert_eq!(pw, 160.0);

        let (tw, th) = compute_pin_image_base_size(40, 40);
        assert_eq!((tw, th), (120.0, 120.0));
    }

    #[test]
    fn pin_scale_and_opacity_step_and_clamp_strictly() {
        assert_eq!(step_pin_scale(1.0, 1.0), 1.1);
        assert_eq!(step_pin_scale(1.0, -1.0), 0.9);
        assert_eq!(step_pin_scale(PIN_SCALE_MAX, 5.0), PIN_SCALE_MAX);
        assert_eq!(step_pin_scale(PIN_SCALE_MIN, -5.0), PIN_SCALE_MIN);

        assert_eq!(step_pin_opacity(1.0, -1.0), 0.9);
        assert_eq!(step_pin_opacity(PIN_OPACITY_MIN, -3.0), PIN_OPACITY_MIN);
        assert_eq!(step_pin_opacity(PIN_OPACITY_MAX, 3.0), PIN_OPACITY_MAX);
    }

    #[test]
    fn pin_opacity_cycle_presets_wrap_cleanly() {
        assert_eq!(cycle_pin_opacity(1.00), 0.80);
        assert_eq!(cycle_pin_opacity(0.90), 0.80);
        assert_eq!(cycle_pin_opacity(0.80), 0.60);
        assert_eq!(cycle_pin_opacity(0.60), 0.40);
        assert_eq!(cycle_pin_opacity(0.40), 1.00);
        assert_eq!(cycle_pin_opacity(0.30), 1.00);
    }

    #[test]
    fn wrapped_line_estimation_accounts_for_cjk_ascii_and_newlines() {
        assert_eq!(
            estimate_wrapped_line_count("第一行\n第二行\n第三行", 24.0),
            3
        );
        // 48 CJK characters wrap into 2 lines at a 24-unit budget.
        let cjk = "测".repeat(48);
        assert_eq!(estimate_wrapped_line_count(&cjk, 24.0), 2);
        // 49 CJK characters spill onto a 3rd line so the bottom line never clips.
        let cjk_spill = "测".repeat(49);
        assert_eq!(estimate_wrapped_line_count(&cjk_spill, 24.0), 3);
        // Preserves empty blank lines between paragraphs.
        assert_eq!(estimate_wrapped_line_count("a\n\nb", 24.0), 3);
    }

    #[test]
    fn note_layout_height_fits_integer_lines_without_bottom_clipping() {
        let (_, line_px) = compute_note_typography(1.0);
        for rows in 2..=12 {
            let total_h = compute_note_card_height(rows);
            let available_body_h = total_h - PIN_NOTE_CHROME_H;
            assert!(
                available_body_h >= rows as f32 * line_px + PIN_NOTE_BOTTOM_BREATHING,
                "rows={rows}: available_body_h={available_body_h} must fit {rows} full lines ({line_px}px each) plus breathing room"
            );
        }

        // Long multi-paragraph notes cap cleanly at 12 integer lines (<= PIN_NOTE_MAX_H)
        // so the viewport never slices a partial line while relying on the scroll container.
        let capped_h = compute_note_card_height(50);
        assert_eq!(capped_h, compute_note_card_height(12));
        assert!(capped_h <= PIN_NOTE_MAX_H);
        assert!(capped_h - PIN_NOTE_CHROME_H >= 12.0 * line_px + PIN_NOTE_BOTTOM_BREATHING);
    }

    #[test]
    fn compute_pin_base_size_handles_note_color_and_long_cjk_content() {
        let short_cjk = make_text_item(
            "会议待办事项：\n1. 排查桌面贴纸外围灰框\n2. 修复左键拖动响应\n3. 优化底栏操作按钮与滚动留白",
            SmartSubtype::Plain,
        );
        let prepared_short = PreparedPreview::from_item(&short_cjk);
        let (w, h) = compute_pin_base_size(&short_cjk, &prepared_short, (0, 0));
        let (_, line_px) = compute_note_typography(1.0);
        assert_eq!(w, PIN_NOTE_BASE_W);
        assert!(h - PIN_NOTE_CHROME_H >= 4.0 * line_px + PIN_NOTE_BOTTOM_BREATHING);

        let color_item = make_text_item("#2563EB", SmartSubtype::Color);
        let prepared_color = PreparedPreview::from_item(&color_item);
        assert_eq!(
            compute_pin_base_size(&color_item, &prepared_color, (0, 0)),
            (PIN_COLOR_BASE_W, PIN_COLOR_BASE_H)
        );
    }

    #[test]
    fn visual_size_enforces_minimum_toolbar_safe_bounds() {
        let (nw, nh) = compute_visual_size(ClipKind::Text, SmartSubtype::Plain, 336.0, 220.0, 0.50);
        assert_eq!((nw, nh), (PIN_NOTE_MIN_W, PIN_NOTE_MIN_H));

        let (cw, ch) = compute_visual_size(ClipKind::Text, SmartSubtype::Color, 324.0, 156.0, 0.50);
        assert_eq!((cw, ch), (PIN_COLOR_MIN_W, PIN_COLOR_MIN_H));

        let (iw, ih) =
            compute_visual_size(ClipKind::Image, SmartSubtype::Plain, 200.0, 160.0, 0.50);
        assert_eq!((iw, ih), (120.0, 90.0));
    }

    #[test]
    fn cascade_offsets_stagger_multiple_stickers() {
        assert_eq!(next_cascade_offset(0), (0.0, 0.0));
        assert_eq!(next_cascade_offset(1), (28.0, 28.0));
        assert_eq!(next_cascade_offset(6), (0.0, 0.0));
    }
}
