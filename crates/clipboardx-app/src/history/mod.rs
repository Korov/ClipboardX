pub mod preview;

use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use clipboardx_core::inspector::parse_data_image_uri;
use clipboardx_model::{
    ClipItem, ClipItemId, ClipKind, ClipSummary, ClipboardPayload, FilterTab, Group, GroupId,
    HotkeyKeyDecision, LayoutSpec, PinMoveDirection, SmartSubtype, VaultEntry, VaultEntryId,
    VaultUnlockPolicy,
};
use clipboardx_platform::{
    AutofillAction, NativeDragData, is_cursor_over_own_window, is_native_drag_active,
    open_external_url, reveal_file_in_os, start_native_drag, write_temp_drag_png,
};
use gpui_kit::assets::IconName;
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, Context, Entity, FocusHandle, Focusable, FontWeight, Image, ImageFormat,
    ImageSource, KeyDownEvent, ListAlignment, ListState, MouseButton, MouseMoveEvent, MouseUpEvent,
    ObjectFit, Pixels, Point, Render, SharedString, StyledText, Subscription, Task, Window, canvas,
    div, img, list, px,
};
use rust_i18n::t;

use crate::history::preview::{
    PreparedPreview, PreviewCallbacks, PreviewRenderProps, build_query_highlights,
    clamp_textarea_preview_text, decode_base64_bytes, format_relative_time, render_preview_card,
};
use crate::icons::{
    AppIcon, allows_search_focus, app_icon, handle_hotkey_key_down, input_shield,
    is_blind_dragging, kit_icon, reset_blind_drag_click_guard, selected_textarea_snippet,
    sync_readonly_textarea, was_blind_drag_consumed,
};
use crate::shell::hover_preview_popup::HoverPreviewContent;
use crate::state::AppRuntime;
use crate::theme::{
    ThemePalette, extract_color_swatch_hsla, lerp_f32, mono_font_family, sync_component_theme,
    ui_font_family, ui_weight_bold,
};
use crate::vault::{
    RowContextMenuCb, RowHoverCb, RowIndexCb, VaultCallbacks, VaultPaneProps, VaultRowActions,
    VaultUiState, render_vault_list_row, render_vault_right_pane,
};

const WARM_THUMB_BATCH: usize = 2;
const TAB_HOVER_DWELL_MS: u64 = 55;
const SLIM_LIST_TOP_LOGICAL_Y: f32 = 70.0;
const INITIAL_FETCH_LIMIT: usize = 120;
const MAX_FETCH_LIMIT: usize = 2400;

#[inline]
fn spx(ui_scale: f32, base: f32) -> f32 {
    ((base * ui_scale) * 2.0).round() / 2.0
}

/// Target item kind for the slim-mode external hover preview popup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HoverPreviewTarget {
    Clip(ClipItemId),
    Vault(VaultEntryId),
}

/// Request payload emitted when hovering or keyboard-navigating rows in slim mode.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HoverPreviewRequest {
    pub target: HoverPreviewTarget,
    /// Logical vertical center of the row inside the main panel's visual shell.
    pub row_visual_center_y: f32,
    /// Whether triggered by keyboard navigation (`Up` / `Down`) for zero-debounce display.
    pub immediate: bool,
}

/// Window action requested by the panel view to the shell controller.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PanelRequest {
    HideWindow,
    AfterPaste,
    OpenSettings,
    OpenSettingsAbout,
    ToggleCompact,
    ToggleWindowPin,
    PinToScreen(ClipItemId),
    HoverPreview(Option<HoverPreviewRequest>),
}

#[derive(Debug, Clone)]
enum RowEntry {
    Clip(ClipSummary),
    Vault(VaultEntry),
}

#[derive(Debug, Clone)]
struct ContextMenuState {
    row_index: usize,
    position: Point<Pixels>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ContextMenuTone {
    Primary,
    AccentBlue,
    AccentPurple,
    Danger,
}

impl ContextMenuTone {
    fn resolve(self, palette: &ThemePalette) -> gpui_kit::Hsla {
        match self {
            Self::Primary => palette.text_primary,
            Self::AccentBlue => palette.accent_blue,
            Self::AccentPurple => palette.accent_purple,
            Self::Danger => palette.accent_red,
        }
    }
}

#[derive(Debug, Clone)]
enum ContextMenuAction {
    ClipPaste {
        id: ClipItemId,
        plain: bool,
    },
    ClipCopyOnly(ClipItemId),
    ClipPinToScreen(ClipItemId),
    ClipToggleTopPin {
        id: ClipItemId,
        is_top_pinned: bool,
    },
    ClipMovePinned {
        id: ClipItemId,
        direction: PinMoveDirection,
    },
    ClipCopyOcr {
        id: ClipItemId,
        text: String,
    },
    ClipToggleFavorite(ClipItemId),
    ClipEditAlias,
    ClipAssignGroup,
    ClipEditContent,
    ClipDelete(ClipItemId),
    VaultAutofill {
        entry: VaultEntry,
        action: AutofillAction,
    },
    VaultEdit(VaultEntry),
    VaultDelete(VaultEntryId),
}

#[derive(Debug, Clone, Copy)]
struct RowIconDragState {
    item_id: ClipItemId,
    source_row_index: usize,
    is_top_pinned: bool,
    start_pos: Point<Pixels>,
    active: bool,
    target_pinned_index: Option<usize>,
}

/// RAII re-entrancy guard ensuring at most one modal OS `DoDragDrop` loop is active at a time.
struct NativeDragFlightGuard(Arc<AtomicBool>);

impl NativeDragFlightGuard {
    fn try_acquire(flag: &Arc<AtomicBool>) -> Option<Self> {
        flag.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| Self(Arc::clone(flag)))
    }
}

impl Drop for NativeDragFlightGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

#[derive(Debug, Clone)]
struct ContextMenuItem {
    id: &'static str,
    icon: IconName,
    label: String,
    tone: ContextMenuTone,
    action: ContextMenuAction,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct ContextMenuLayout {
    left: f32,
    top: f32,
    width: f32,
    height: f32,
    flipped_upward: bool,
}

/// Computes the next `(active_index, pointer_hovered_index)` on row hover enter/leave:
/// - Hovering into a row updates both `active_index` and `pointer_hovered_index`.
/// - Leaving a row clears only `pointer_hovered_index` (when it matches `idx`) while keeping
///   `active_index` pinned on the last hovered row so the single `bg_hover` highlight & preview stay put.
pub(crate) fn next_hover_state(
    active_index: Option<usize>,
    pointer_hovered_index: Option<usize>,
    idx: usize,
    entered: bool,
) -> (Option<usize>, Option<usize>) {
    if entered {
        (Some(idx), Some(idx))
    } else if pointer_hovered_index == Some(idx) {
        (active_index, None)
    } else {
        (active_index, pointer_hovered_index)
    }
}

/// Continuous visual interpolation state while morphing between slim (`open = 0.0`)
/// and dual-pane (`open = 1.0`) layouts inside the floating shell.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DrawerTransitionVisual {
    /// Eased openness factor in `[0.0, 1.0]`: `0.0` matches slim pixel-for-pixel,
    /// `1.0` matches dual-pane pixel-for-pixel.
    pub open: f32,
    /// Current outer shell logical width for this animation frame.
    pub current_w: f32,
    /// Slim baseline logical width (`open = 0.0`).
    pub slim_w: f32,
    /// Dual-pane target logical width (`open = 1.0`).
    pub dual_w: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct DrawerLayoutMetrics {
    body_px: f32,
    body_gap: f32,
    left_w: f32,
    right_viewport_w: f32,
    target_right_w: f32,
    right_opacity: f32,
    right_slide_x: f32,
    extra_chrome_opacity: f32,
    show_right_drawer: bool,
}

fn compute_drawer_layout(dt: DrawerTransitionVisual, left_list_width: f32) -> DrawerLayoutMetrics {
    let open = dt.open.clamp(0.0, 1.0);
    let body_px = lerp_f32(8.0, 10.0, open);
    let body_gap = lerp_f32(0.0, 10.0, open);
    let slim_inner_w = (dt.slim_w - 16.0).max(120.0);
    let avail_w = (dt.current_w - body_px * 2.0).max(120.0);
    let left_w = lerp_f32(slim_inner_w, left_list_width, open).min(avail_w);
    let right_viewport_w = (avail_w - left_w - body_gap).max(0.0);
    let target_right_w = (dt.dual_w - 20.0 - left_list_width - 10.0).max(160.0);
    let right_opacity = ((open - 0.10) / 0.72).clamp(0.0, 1.0);
    let right_slide_x = (1.0 - open) * 14.0;
    let extra_chrome_opacity = ((open - 0.35) / 0.55).clamp(0.0, 1.0);
    let show_right_drawer = open > 0.005 && right_viewport_w > 1.0;

    DrawerLayoutMetrics {
        body_px,
        body_gap,
        left_w,
        right_viewport_w,
        target_right_w,
        right_opacity,
        right_slide_x,
        extra_chrome_opacity,
        show_right_drawer,
    }
}

/// Primary clipboard & account-vault panel rendering both the 680x420 dual-pane layout
/// and the 328x420 slim single-column mode with 180ms VSync-driven smooth collapse animation,
/// unified single hover-sticky highlight, hover-to-switch tabs, instant image preview, and context menus.
pub struct HistoryPanel {
    runtime: Rc<AppRuntime>,
    on_request: Rc<dyn Fn(PanelRequest)>,
    focus_handle: FocusHandle,
    search_input: Entity<InputState>,
    alias_input: Entity<InputState>,
    alias_editing_id: Option<ClipItemId>,
    group_input: Entity<InputState>,
    group_editing_id: Option<ClipItemId>,
    content_input: Entity<TextareaState>,
    content_editing_id: Option<ClipItemId>,
    preview_textarea: Entity<TextareaState>,
    group_popover_open: bool,
    image_actual_size: bool,
    vault_ui: VaultUiState,
    _subscriptions: Vec<Subscription>,
    list_state: ListState,

    palette: ThemePalette,
    is_slim: bool,
    drawer_transition: Option<DrawerTransitionVisual>,
    window_pinned: bool,

    active_tab: FilterTab,
    hover_tab_task: Option<Task<()>>,
    active_group: Option<GroupId>,
    groups: Vec<Group>,
    search_query: String,
    fetch_limit: usize,
    rows: Rc<[RowEntry]>,
    total_count: u64,
    active_index: Option<usize>,
    pointer_hovered_index: Option<usize>,
    pressed_clip_id: Option<ClipItemId>,
    row_icon_drag: Option<RowIconDragState>,
    native_drag_in_flight: Arc<AtomicBool>,
    revealed_sensitive_id: Option<ClipItemId>,
    context_menu: Option<ContextMenuState>,
    selected_item: Option<ClipItem>,
    prepared_preview: Option<PreparedPreview>,
    item_cache: HashMap<ClipItemId, (ClipItem, PreparedPreview)>,
    selected_vault: Option<VaultEntry>,
    vault_initialized: bool,
    vault_has_passphrase: bool,
    cached_image: Option<(ClipItemId, Arc<Image>)>,
    copied_feedback: Option<(String, Instant)>,
    copied_clear_task: Option<Task<()>>,
    vault_delete_confirm_task: Option<Task<()>>,
}

impl Focusable for HistoryPanel {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl HistoryPanel {
    /// Constructs a new panel bound to shared runtime state and window controls.
    pub fn new(
        runtime: Rc<AppRuntime>,
        on_request: Rc<dyn Fn(PanelRequest)>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let cfg = runtime.snapshot_config();
        let palette = ThemePalette::resolve_for_config(&cfg, window.appearance());
        sync_component_theme(&palette, Some(window), cx);

        let is_slim = cfg.is_compact_mode;

        let focus_handle = cx.focus_handle();
        let search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(if is_slim {
                t!("search.placeholder_slim").to_string()
            } else {
                t!("search.placeholder").to_string()
            })
        });
        let alias_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(t!("preview.alias_placeholder").to_string())
        });
        let group_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(t!("groups.create_placeholder").to_string())
        });
        let content_input = cx.new(|cx| {
            TextareaState::new(window, cx).placeholder(t!("editor.placeholder").to_string())
        });
        let preview_textarea = cx.new(|cx| TextareaState::new(window, cx).soft_wrap(true));

        let vault_ui = VaultUiState::new(
            window,
            cx,
            |panel, window, cx| {
                panel.submit_vault_unlock_passphrase(window, cx);
            },
            |panel, window, cx| {
                panel.save_vault_editor(window, cx);
            },
        );

        let search_sub = cx.subscribe_in(&search_input, window, |this, state, ev, _window, cx| {
            if matches!(ev, InputEvent::Change) {
                let text = state.read(cx).value().to_string();
                if text != this.search_query {
                    this.search_query = text;
                    this.fetch_limit = INITIAL_FETCH_LIMIT;
                    this.active_index = None;
                    this.pointer_hovered_index = None;
                    this.refresh_items_with_scroll(cx, true);
                }
            }
        });

        let alias_sub = cx.subscribe_in(&alias_input, window, |this, _state, ev, window, cx| {
            if matches!(ev, InputEvent::PressEnter { .. }) {
                this.commit_alias_edit(window, cx);
            }
        });

        let group_sub = cx.subscribe_in(&group_input, window, |this, _state, ev, window, cx| {
            if matches!(ev, InputEvent::PressEnter { .. }) {
                this.commit_group_create(window, cx);
            }
        });

        if allows_search_focus() {
            let search_focus = search_input.read(cx).focus_handle(cx);
            window.focus(&search_focus, cx);
        } else {
            window.focus(&focus_handle, cx);
        }

        let mut panel = Self {
            runtime,
            on_request,
            focus_handle,
            search_input,
            alias_input,
            alias_editing_id: None,
            group_input,
            group_editing_id: None,
            content_input,
            content_editing_id: None,
            preview_textarea,
            group_popover_open: false,
            image_actual_size: false,
            vault_ui,
            _subscriptions: vec![search_sub, alias_sub, group_sub],
            list_state: ListState::new(0, ListAlignment::Top, px(240.0))
                .with_uniform_item_height(px(cfg.scaled_list_row_stride())),
            palette,
            is_slim,
            drawer_transition: None,
            window_pinned: false,
            active_tab: FilterTab::All,
            hover_tab_task: None,
            active_group: None,
            groups: Vec::new(),
            search_query: String::new(),
            fetch_limit: INITIAL_FETCH_LIMIT,
            rows: Rc::from([]),
            total_count: 0,
            active_index: None,
            pointer_hovered_index: None,
            pressed_clip_id: None,
            row_icon_drag: None,
            native_drag_in_flight: Arc::new(AtomicBool::new(false)),
            revealed_sensitive_id: None,
            context_menu: None,
            selected_item: None,
            prepared_preview: None,
            item_cache: HashMap::new(),
            selected_vault: None,
            vault_initialized: false,
            vault_has_passphrase: false,
            cached_image: None,
            copied_feedback: None,
            copied_clear_task: None,
            vault_delete_confirm_task: None,
        };
        panel.refresh_items(cx);
        panel
    }

    pub fn is_slim(&self) -> bool {
        self.is_slim
    }

    /// Updates the continuous slim <-> dual drawer transition visual state driven by the shell.
    pub fn set_drawer_transition(
        &mut self,
        transition: Option<DrawerTransitionVisual>,
        cx: &mut Context<'_, Self>,
    ) {
        if self.drawer_transition != transition {
            self.drawer_transition = transition;
            cx.notify();
        }
    }

    pub fn set_window_pinned(&mut self, pinned: bool, cx: &mut Context<'_, Self>) {
        if self.window_pinned != pinned {
            self.window_pinned = pinned;
            cx.notify();
        }
    }

    pub fn is_editing_inline(&self) -> bool {
        self.is_editing_inline_form() || self.group_popover_open || self.context_menu.is_some()
    }

    /// Returns `true` while an in-list pin reorder drag or an OS-native drag-out session is active.
    pub fn is_dragging_clip(&self) -> bool {
        self.row_icon_drag.is_some()
            || self.native_drag_in_flight.load(Ordering::Acquire)
            || is_native_drag_active()
    }

    /// Returns `true` when focus loss should NOT auto-hide or collapse the panel
    /// (inline editing forms, active clip drag-out sessions, or active IME composition).
    /// Transient popovers (context menus / group dropdowns) intentionally dismiss on outside clicks.
    pub fn is_blur_exempt(&self, window: &mut Window, cx: &mut App) -> bool {
        self.is_editing_inline_form()
            || self.is_dragging_clip()
            || self.has_active_ime_composition(window, cx)
    }

    /// Dismisses any open transient popover (`context_menu` / `group_popover_open`) when the user
    /// clicks outside the panel or the window loses focus.
    pub fn dismiss_transient_popovers(&mut self, cx: &mut Context<'_, Self>) -> bool {
        let had_popover = self.context_menu.is_some() || self.group_popover_open;
        if had_popover {
            self.context_menu = None;
            self.group_popover_open = false;
            cx.notify();
        }
        had_popover
    }

    pub fn is_editing_inline_form(&self) -> bool {
        self.vault_ui.editor_open
            || self.alias_editing_id.is_some()
            || self.group_editing_id.is_some()
            || self.content_editing_id.is_some()
    }

    /// Focuses the search input unless the shared `WindowInputArbiter` is actively holding
    /// hotkey repeat protection (`HotkeyHeld`), in which case focus remains on the panel host.
    pub fn focus_search(&self, window: &mut Window, cx: &mut App) {
        if !allows_search_focus() {
            window.focus(&self.focus_handle, cx);
            return;
        }
        let focus = self.search_input.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
    }

    /// Moves keyboard focus to the panel host so hotkey repeat keystrokes never reach text inputs.
    pub fn focus_panel_host(&self, window: &mut Window, cx: &mut App) {
        window.focus(&self.focus_handle, cx);
    }

    /// Seamlessly restores focus to the search input once hotkey hold protection lifts,
    /// provided no inline subform currently holds focus.
    pub fn focus_search_if_unlocked(&self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if !self.is_subform_focused(window, cx) {
            self.focus_search(window, cx);
        }
    }

    /// Reloads history items, groups, unlocked vault entries, and image thumbnails,
    /// preserving the current virtualized scroll offset unless a filter/query reset occurred.
    pub fn refresh_items(&mut self, cx: &mut Context<'_, Self>) {
        self.refresh_items_with_scroll(cx, false);
    }

    fn refresh_items_with_scroll(&mut self, cx: &mut Context<'_, Self>, reset_scroll: bool) {
        let prev_scroll = self.list_state.logical_scroll_top();
        let selected_clip_id = self
            .active_index
            .and_then(|index| match self.rows.get(index) {
                Some(RowEntry::Clip(summary)) => Some(summary.id),
                _ => None,
            });
        let cfg = self.runtime.snapshot_config();
        let tab = self.active_tab;
        let query = self.search_query.clone();
        let group = self.active_group;

        self.groups = self.runtime.service.list_groups().unwrap_or_default();
        self.pointer_hovered_index = None;

        if tab == FilterTab::Accounts
            && !self
                .runtime
                .vault
                .is_unlocked(cfg.vault_unlock_policy, cfg.vault_timeout_minutes)
        {
            let _ = self
                .runtime
                .vault
                .try_unlock_trusted(cfg.vault_unlock_policy);
        }

        let vault_unlocked = self
            .runtime
            .vault
            .is_unlocked(cfg.vault_unlock_policy, cfg.vault_timeout_minutes);
        self.vault_initialized = self.runtime.vault.exists();
        self.vault_has_passphrase = self.runtime.vault.has_passphrase_envelope();

        let mut combined = Vec::new();

        if tab == FilterTab::Accounts {
            if vault_unlocked {
                let entries = self
                    .runtime
                    .vault
                    .list_entries(&query, 200)
                    .unwrap_or_default();
                self.total_count = entries.len() as u64;
                for entry in entries {
                    combined.push(RowEntry::Vault(entry));
                }
            } else {
                self.total_count = 0;
            }
        } else {
            if tab == FilterTab::All
                && vault_unlocked
                && !query.trim().is_empty()
                && let Ok(vault_hits) = self.runtime.vault.list_entries(query.trim(), 5)
            {
                for entry in vault_hits {
                    combined.push(RowEntry::Vault(entry));
                }
            }
            let active_app = self.runtime.last_foreground_app_name();
            let clip_hits = self
                .runtime
                .service
                .query_summaries_with_context(
                    tab,
                    group,
                    &query,
                    cfg.hide_favorites_in_all,
                    active_app.as_deref(),
                    self.fetch_limit,
                )
                .unwrap_or_default();
            for clip in clip_hits {
                combined.push(RowEntry::Clip(clip));
            }
            self.total_count = self
                .runtime
                .service
                .total_count()
                .unwrap_or(combined.len() as u64);
        }

        self.rows = Rc::from(combined);
        self.selected_item = None;
        self.prepared_preview = None;
        self.list_state
            .reset_with_uniform_height(self.rows.len(), px(cfg.scaled_list_row_stride()));
        if !reset_scroll
            && !self.rows.is_empty()
            && (prev_scroll.item_ix > 0 || f32::from(prev_scroll.offset_in_item) > 0.5)
        {
            let mut clamped_scroll = prev_scroll;
            clamped_scroll.item_ix = clamped_scroll.item_ix.min(self.rows.len() - 1);
            self.list_state.scroll_to(clamped_scroll);
        }
        self.warm_visible_thumbnails();

        if self.rows.is_empty() {
            self.active_index = None;
            self.pointer_hovered_index = None;
            self.context_menu = None;
            self.selected_item = None;
            self.prepared_preview = None;
            self.selected_vault = None;
            self.cached_image = None;
            if self.is_slim {
                (self.on_request)(PanelRequest::HoverPreview(None));
            }
        } else {
            if !reset_scroll
                && let Some(id) = selected_clip_id
                && let Some(index) = self
                    .rows
                    .iter()
                    .position(|row| matches!(row, RowEntry::Clip(summary) if summary.id == id))
                && self.active_index != Some(index)
            {
                self.active_index = Some(index);
                self.context_menu = None;
                self.list_state.scroll_to_reveal_item(index);
            }
            if let Some(menu) = &self.context_menu
                && menu.row_index >= self.rows.len()
            {
                self.context_menu = None;
            }
            match self.active_index {
                None => {
                    self.active_index = Some(0);
                }
                Some(idx) if idx >= self.rows.len() => {
                    self.active_index = Some(self.rows.len() - 1);
                }
                _ => {}
            }
            self.load_preview_entry();
        }
        cx.notify();
    }

    fn maybe_load_more(&mut self, cx: &mut Context<'_, Self>) -> bool {
        if self.active_tab != FilterTab::Accounts
            && self.rows.len() >= self.fetch_limit
            && (self.rows.len() as u64) < self.total_count
            && self.fetch_limit < MAX_FETCH_LIMIT
        {
            self.fetch_limit = (self.fetch_limit + INITIAL_FETCH_LIMIT).min(MAX_FETCH_LIMIT);
            self.refresh_items_with_scroll(cx, false);
            true
        } else {
            false
        }
    }

    /// Loads encrypted image thumbnails into the shared runtime cache and precomputes the first
    /// visible `PreparedPreview` entries so rapid pointer sweeps across list rows hit 100% in-memory cache.
    fn warm_visible_thumbnails(&mut self) {
        let mut loaded_thumbs = 0usize;
        let mut loaded_previews = 0usize;
        for row in self.rows.iter() {
            if loaded_thumbs >= WARM_THUMB_BATCH && loaded_previews >= 2 {
                break;
            }
            let RowEntry::Clip(summary) = row else {
                continue;
            };
            if summary.kind == ClipKind::Image && loaded_thumbs < WARM_THUMB_BATCH {
                loaded_thumbs += 1;
                let _ = self.runtime.warm_image_thumb_from_summary(summary);
            }
            if loaded_previews < 2 {
                loaded_previews += 1;
                let valid_cached = self.item_cache.get(&summary.id).is_some_and(|(it, _)| {
                    it.summary.updated_at_ms == summary.updated_at_ms
                        && it.summary.is_pinned == summary.is_pinned
                        && it.summary.pin_order == summary.pin_order
                        && it.summary.group_id == summary.group_id
                        && it.summary.alias == summary.alias
                        && it.summary.ocr_text == summary.ocr_text
                });
                if !valid_cached && let Ok(item) = self.runtime.service.get_item(summary.id) {
                    let prep = PreparedPreview::from_item(&item);
                    if self.item_cache.len() >= 16 {
                        self.item_cache.clear();
                    }
                    self.item_cache.insert(summary.id, (item, prep));
                }
            }
        }
    }

    /// Updates the rendered theme palette smoothly during the 280ms theme cross-fade.
    pub fn set_animated_palette(&mut self, palette: ThemePalette, cx: &mut Context<'_, Self>) {
        self.palette = palette;
        cx.notify();
    }

    /// Tier-1 (10s standby) reclamation: drops `item_cache` parsed previews, active preview
    /// state, and read-only/editor text buffers while preserving GPU thumbnail handles for instant
    /// re-open within the 10s–60s window.
    pub fn reclaim_light_idle_caches(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.item_cache.clear();
        self.item_cache.shrink_to_fit();
        self.prepared_preview = None;
        self.selected_item = None;
        self.selected_vault = None;
        self.row_icon_drag = None;
        self.revealed_sensitive_id = None;
        sync_readonly_textarea(&self.preview_textarea, "", window, cx);
        if self.content_editing_id.is_none() {
            sync_readonly_textarea(&self.content_input, "", window, cx);
        }
    }

    /// Tier-2 (60s deep standby) reclamation: runs Tier-1 cleanup and also releases any retained
    /// `Arc<Image>` preview handle so the shell can drop its GPU sprite atlas texture explicitly.
    pub fn reclaim_deep_idle_caches(
        &mut self,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Option<Arc<Image>> {
        self.reclaim_light_idle_caches(window, cx);
        self.cached_image.take().map(|(_, img)| img)
    }

    /// Updates localized input placeholders after settings/locale changes without disrupting theme fades.
    pub fn refresh_locale_placeholders(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let placeholder = if self.is_slim {
            t!("search.placeholder_slim").to_string()
        } else {
            t!("search.placeholder").to_string()
        };
        self.search_input
            .update(cx, |s, cx| s.set_placeholder(placeholder, window, cx));
        self.alias_input.update(cx, |s, cx| {
            s.set_placeholder(t!("preview.alias_placeholder").to_string(), window, cx)
        });
        self.group_input.update(cx, |s, cx| {
            s.set_placeholder(t!("groups.create_placeholder").to_string(), window, cx)
        });
        self.content_input.update(cx, |s, cx| {
            s.set_placeholder(t!("editor.placeholder").to_string(), window, cx)
        });
        cx.notify();
    }

    /// Applies the visual slim/dual state driven by the shell's zero-reflow morph animation.
    pub fn apply_slim_mode(
        &mut self,
        target_slim: bool,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.is_slim = target_slim;
        self.context_menu = None;
        self.runtime.set_compact_mode(target_slim);

        if target_slim && !FilterTab::ALL_SLIM.contains(&self.active_tab) {
            self.active_tab = FilterTab::All;
            self.refresh_items(cx);
        } else if !target_slim {
            self.load_preview_entry();
        }

        let placeholder = if target_slim {
            t!("search.placeholder_slim").to_string()
        } else {
            t!("search.placeholder").to_string()
        };
        self.search_input.update(cx, |state, cx| {
            state.set_placeholder(placeholder, window, cx);
        });
        cx.notify();
    }

    /// Requests the shell controller to perform a smooth `328 <-> 680` drawer toggle.
    pub fn toggle_compact(&mut self, _window: &mut Window, _cx: &mut Context<'_, Self>) {
        self.context_menu = None;
        (self.on_request)(PanelRequest::HoverPreview(None));
        (self.on_request)(PanelRequest::ToggleCompact);
    }

    fn active_preview_index(&self) -> Option<usize> {
        self.active_index
    }

    fn switch_filter_tab(&mut self, tab: FilterTab, cx: &mut Context<'_, Self>) {
        if self.active_tab == tab {
            return;
        }
        self.active_tab = tab;
        self.fetch_limit = INITIAL_FETCH_LIMIT;
        self.vault_ui.editor_open = false;
        self.vault_ui.reveal_password = false;
        self.vault_ui.confirm_delete_id = None;
        self.alias_editing_id = None;
        self.group_editing_id = None;
        self.context_menu = None;
        self.active_index = None;
        self.pointer_hovered_index = None;
        (self.on_request)(PanelRequest::HoverPreview(None));
        self.refresh_items_with_scroll(cx, true);
    }

    /// Computes the logical vertical center coordinate of list row `ix` inside the visual shell.
    pub(crate) fn row_visual_center_y(&self, ix: usize) -> f32 {
        let cfg = self.runtime.snapshot_config();
        let stride = cfg.scaled_list_row_stride();
        let top = self.list_state.logical_scroll_top();
        let delta_rows = (ix as isize - top.item_ix as isize) as f32;
        let rel_y = delta_rows * stride - f32::from(top.offset_in_item);
        let half = stride * 0.5;
        let top_y = (SLIM_LIST_TOP_LOGICAL_Y * cfg.ui_scale_factor()).round();
        let center = top_y + rel_y + half;
        center.clamp(top_y + half, cfg.effective_window_height() - 33.0)
    }

    pub(crate) fn hover_preview_request_for_index(
        &self,
        ix: usize,
        immediate: bool,
    ) -> Option<HoverPreviewRequest> {
        let target = match self.rows.get(ix)? {
            RowEntry::Clip(summary) => HoverPreviewTarget::Clip(summary.id),
            RowEntry::Vault(entry) => HoverPreviewTarget::Vault(entry.id),
        };
        Some(HoverPreviewRequest {
            target,
            row_visual_center_y: self.row_visual_center_y(ix),
            immediate,
        })
    }

    /// Resolves full preview data for the external slim-mode hover popup, reusing `item_cache`
    /// and warmed GPU thumbnail handles so adjacent row scrubs incur zero SQLite or decode overhead.
    pub fn resolve_hover_preview_content(
        &mut self,
        target: HoverPreviewTarget,
    ) -> Option<HoverPreviewContent> {
        match target {
            HoverPreviewTarget::Clip(id) => {
                let summary_hint = self.rows.iter().find_map(|r| match r {
                    RowEntry::Clip(s) if s.id == id => Some(s),
                    _ => None,
                });
                let (item, prepared) = if let Some(cached) =
                    self.item_cache.get(&id).filter(|(it, _)| {
                        summary_hint.is_none_or(|s| {
                            it.summary.updated_at_ms == s.updated_at_ms
                                && it.summary.is_pinned == s.is_pinned
                                && it.summary.pin_order == s.pin_order
                                && it.summary.group_id == s.group_id
                                && it.summary.alias == s.alias
                                && it.summary.ocr_text == s.ocr_text
                        })
                    }) {
                    cached.clone()
                } else {
                    let fetched = self.runtime.service.get_item(id).ok()?;
                    let prep = PreparedPreview::from_item(&fetched);
                    if self.item_cache.len() >= 16 {
                        self.item_cache.clear();
                    }
                    self.item_cache.insert(id, (fetched.clone(), prep.clone()));
                    (fetched, prep)
                };

                let (image, image_orig_dims) = if item.summary.kind == ClipKind::Image {
                    if let Some(cached) = self.runtime.get_or_load_image_thumb(id) {
                        (Some(cached.image), (cached.orig_w, cached.orig_h))
                    } else {
                        (
                            None,
                            (prepared.image_dims.0 as u32, prepared.image_dims.1 as u32),
                        )
                    }
                } else if item.summary.subtype == SmartSubtype::Base64 {
                    (load_data_uri_image(item.full_text.trim()), (0, 0))
                } else {
                    (None, (0, 0))
                };

                Some(HoverPreviewContent::Clip {
                    item: Rc::new(item),
                    prepared: Rc::new(prepared),
                    image,
                    image_orig_dims,
                })
            }
            HoverPreviewTarget::Vault(vid) => self.rows.iter().find_map(|r| match r {
                RowEntry::Vault(entry) if entry.id == vid => {
                    Some(HoverPreviewContent::Vault(Rc::new(entry.clone())))
                }
                _ => None,
            }),
        }
    }

    fn load_preview_entry(&mut self) {
        let target = self
            .active_preview_index()
            .and_then(|idx| self.rows.get(idx));
        match target {
            Some(RowEntry::Clip(summary)) => {
                self.selected_vault = None;
                self.vault_ui.reveal_password = false;
                self.vault_ui.confirm_delete_id = None;
                let id = summary.id;
                if self.revealed_sensitive_id != Some(id) {
                    self.revealed_sensitive_id = None;
                }
                if self
                    .selected_item
                    .as_ref()
                    .is_some_and(|it| it.summary.id == id)
                    && self
                        .prepared_preview
                        .as_ref()
                        .is_some_and(|p| p.item_id == id)
                {
                    return;
                }
                let resolved = if let Some(cached) = self.item_cache.get(&id).filter(|(it, _)| {
                    it.summary.updated_at_ms == summary.updated_at_ms
                        && it.summary.is_pinned == summary.is_pinned
                        && it.summary.pin_order == summary.pin_order
                        && it.summary.group_id == summary.group_id
                        && it.summary.alias == summary.alias
                        && it.summary.ocr_text == summary.ocr_text
                }) {
                    Some(cached.clone())
                } else {
                    self.runtime.service.get_item(id).ok().map(|item| {
                        let prep = PreparedPreview::from_item(&item);
                        if self.item_cache.len() >= 16 {
                            self.item_cache.clear();
                        }
                        self.item_cache.insert(id, (item.clone(), prep.clone()));
                        (item, prep)
                    })
                };
                match resolved {
                    Some((item, prep)) => {
                        let same_cached = self
                            .cached_image
                            .as_ref()
                            .is_some_and(|(cached_id, _)| *cached_id == id);
                        if !same_cached {
                            self.cached_image = if item.summary.kind == ClipKind::Image {
                                self.runtime
                                    .get_or_load_image_thumb(id)
                                    .map(|entry| (id, entry.image))
                            } else if item.summary.subtype == SmartSubtype::Base64 {
                                load_data_uri_image(item.full_text.trim())
                                    .map(|decoded| (id, decoded))
                            } else {
                                None
                            };
                        }
                        self.selected_item = Some(item);
                        self.prepared_preview = Some(prep);
                    }
                    None => {
                        self.selected_item = None;
                        self.prepared_preview = None;
                        self.cached_image = None;
                    }
                }
            }
            Some(RowEntry::Vault(entry)) => {
                self.selected_item = None;
                self.prepared_preview = None;
                self.cached_image = None;
                if self.selected_vault.as_ref().map(|e| e.id) != Some(entry.id) {
                    self.vault_ui.reveal_password = false;
                    self.vault_ui.confirm_delete_id = None;
                }
                self.selected_vault = Some(entry.clone());
            }
            None => {
                self.selected_item = None;
                self.prepared_preview = None;
                self.selected_vault = None;
                self.vault_ui.reveal_password = false;
                self.vault_ui.confirm_delete_id = None;
                self.cached_image = None;
            }
        }
    }

    fn select_index(&mut self, index: usize, cx: &mut Context<'_, Self>) {
        if self.rows.is_empty() {
            return;
        }
        let clamped = index.min(self.rows.len() - 1);
        if self.active_index != Some(clamped)
            || (self.selected_item.is_none() && self.selected_vault.is_none())
        {
            self.active_index = Some(clamped);
            self.alias_editing_id = None;
            self.context_menu = None;
            self.list_state.scroll_to_reveal_item(clamped);
            if self.is_slim {
                let req = self.hover_preview_request_for_index(clamped, true);
                (self.on_request)(PanelRequest::HoverPreview(req));
            } else {
                self.load_preview_entry();
            }
            cx.notify();
        }
    }

    fn activate_selected(&mut self, shift: bool) {
        let Some(idx) = self.active_index else {
            return;
        };
        let Some(row) = self.rows.get(idx).cloned() else {
            return;
        };
        self.activate_row_entry(row, shift);
    }

    fn activate_row_entry(&self, row: RowEntry, shift: bool) {
        match row {
            RowEntry::Clip(summary) => {
                if shift && summary.kind == ClipKind::Image && !summary.ocr_text.trim().is_empty() {
                    let payload = ClipboardPayload::Text {
                        plain: summary.ocr_text.trim().to_owned(),
                    };
                    if let Err(err) = self
                        .runtime
                        .execute_paste_payload(summary.id, payload, false)
                    {
                        tracing::warn!(error = %err, "OCR paste execution failed");
                    }
                    (self.on_request)(PanelRequest::AfterPaste);
                    return;
                }
                if let Err(err) = self.runtime.execute_paste(summary.id, shift, false) {
                    tracing::warn!(error = %err, "paste execution failed");
                }
                (self.on_request)(PanelRequest::AfterPaste);
            }
            RowEntry::Vault(entry) => {
                let action = if shift {
                    AutofillAction::PasswordOnly
                } else {
                    AutofillAction::FullSequence
                };
                self.runtime.execute_vault_autofill(entry, action);
                (self.on_request)(PanelRequest::AfterPaste);
            }
        }
    }

    fn activate_slot(&mut self, one_based_slot: usize) {
        let Some(idx) = one_based_slot.checked_sub(1) else {
            return;
        };
        let Some(row) = self.rows.get(idx).cloned() else {
            return;
        };
        self.activate_row_entry(row, false);
    }

    fn submit_vault_unlock_passphrase(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let pass =
            zeroize::Zeroizing::new(self.vault_ui.passphrase_input.read(cx).value().to_string());
        if pass.len() < 4 {
            self.vault_ui.unlock_key_mismatch = false;
            self.vault_ui.unlock_error = Some(t!("vault.passphrase_too_short").to_string());
            cx.notify();
            return;
        }

        let cfg = self.runtime.snapshot_config();
        let cache_trusted = cfg.vault_unlock_policy == VaultUnlockPolicy::TrustedDeviceNoPrompt;

        let res = if !self.runtime.vault.exists() || !self.runtime.vault.has_passphrase_envelope() {
            if self
                .runtime
                .vault
                .is_unlocked(cfg.vault_unlock_policy, cfg.vault_timeout_minutes)
            {
                self.runtime
                    .vault
                    .attach_passphrase_while_unlocked(pass.as_bytes())
            } else {
                self.runtime
                    .vault
                    .init_with_passphrase(pass.as_bytes(), cache_trusted)
            }
        } else {
            self.runtime
                .vault
                .unlock_with_passphrase(pass.as_bytes(), cache_trusted)
        };

        match res {
            Ok(()) => {
                self.vault_ui.unlock_error = None;
                self.vault_ui.unlock_key_mismatch = false;
                self.vault_ui
                    .passphrase_input
                    .update(cx, |s, cx| s.set_value("", window, cx));
                let search_focus = self.search_input.read(cx).focus_handle(cx);
                window.focus(&search_focus, cx);
                self.refresh_items(cx);
            }
            Err(err) => {
                let msg = err.to_string();
                tracing::warn!(error = %msg, "vault passphrase unlock failed");
                let is_mismatch = msg.contains("verify vault.db key failed")
                    || msg.contains("unlock encrypted vault.db failed");
                self.vault_ui.unlock_key_mismatch = is_mismatch;
                self.vault_ui.unlock_error = Some(if is_mismatch {
                    t!("vault.key_mismatch").to_string()
                } else {
                    t!("vault.wrong_passphrase").to_string()
                });
                cx.notify();
            }
        }
    }

    fn save_vault_editor(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let draft = self.vault_ui.read_draft(cx);
        if draft.title.trim().is_empty() || draft.username.trim().is_empty() {
            self.vault_ui.editor_error = Some("请输入名称与账号".to_owned());
            cx.notify();
            return;
        }

        let res = if let Some(id) = self.vault_ui.editing_id {
            self.runtime.vault.update_entry(id, &draft)
        } else {
            self.runtime.vault.create_entry(&draft).map(|_| ())
        };

        match res {
            Ok(()) => {
                self.vault_ui.editor_open = false;
                self.vault_ui.editing_id = None;
                self.vault_ui.editor_error = None;
                let search_focus = self.search_input.read(cx).focus_handle(cx);
                window.focus(&search_focus, cx);
                self.refresh_items(cx);
            }
            Err(err) => {
                self.vault_ui.editor_error = Some(err.to_string());
                cx.notify();
            }
        }
    }

    fn begin_alias_edit(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.open_note_and_group_editor(true, window, cx);
    }

    fn begin_group_edit(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.open_note_and_group_editor(false, window, cx);
    }

    /// Opens the unified note and group editor for the currently selected clip item.
    fn open_note_and_group_editor(
        &mut self,
        focus_alias: bool,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.is_slim {
            self.toggle_compact(window, cx);
        }
        let Some(item) = &self.selected_item else {
            return;
        };
        self.group_popover_open = false;
        self.content_editing_id = None;
        self.alias_editing_id = Some(item.summary.id);
        self.group_editing_id = Some(item.summary.id);
        self.alias_input.update(cx, |s, cx| {
            s.set_value(item.summary.alias.clone(), window, cx)
        });
        self.group_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        let focus = if focus_alias {
            self.alias_input.read(cx).focus_handle(cx)
        } else {
            self.group_input.read(cx).focus_handle(cx)
        };
        window.focus(&focus, cx);
        cx.notify();
    }

    fn close_note_and_group_editor(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.alias_editing_id = None;
        self.group_editing_id = None;
        let search_focus = self.search_input.read(cx).focus_handle(cx);
        window.focus(&search_focus, cx);
        cx.notify();
    }

    fn commit_alias_edit(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(id) = self.alias_editing_id.or(self.group_editing_id) else {
            return;
        };
        let text = self.alias_input.read(cx).value().to_string();
        if let Err(err) = self.runtime.service.update_alias(id, &text) {
            tracing::warn!(error = %err, "update alias failed");
        }
        let pending_group = self.group_input.read(cx).value().trim().to_owned();
        if !pending_group.is_empty()
            && let Ok(gid) = self.runtime.service.create_group(&pending_group)
        {
            let _ = self.runtime.service.assign_group(id, Some(gid));
        }
        self.alias_editing_id = None;
        self.group_editing_id = None;
        let search_focus = self.search_input.read(cx).focus_handle(cx);
        window.focus(&search_focus, cx);
        self.refresh_items(cx);
    }

    /// Opens the inline multi-line editor for editable text clip items.
    fn begin_content_edit(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.is_slim {
            self.toggle_compact(window, cx);
        }
        let Some(item) = &self.selected_item else {
            return;
        };
        if !matches!(item.summary.kind, ClipKind::Text | ClipKind::RichText) {
            self.open_note_and_group_editor(true, window, cx);
            return;
        }
        self.group_popover_open = false;
        self.alias_editing_id = None;
        self.group_editing_id = None;
        self.content_editing_id = Some(item.summary.id);
        let initial = item.full_text.clone();
        self.content_input
            .update(cx, |s, cx| s.set_value(initial, window, cx));
        let focus = self.content_input.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
        cx.notify();
    }

    fn format_content_editor(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let raw = self.content_input.read(cx).value().to_string();
        let next = serde_json::from_str::<serde_json::Value>(raw.trim())
            .and_then(|v| serde_json::to_string_pretty(&v))
            .unwrap_or_else(|_| raw.replace("\r\n", "\n"));
        self.content_input
            .update(cx, |s, cx| s.set_value(next, window, cx));
        cx.notify();
    }

    fn trim_content_editor(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let trimmed = self.content_input.read(cx).value().trim().to_owned();
        self.content_input
            .update(cx, |s, cx| s.set_value(trimmed, window, cx));
        cx.notify();
    }

    /// Saves the edited text content either in place or as a new entry, optionally pasting immediately.
    fn save_content_edit(
        &mut self,
        as_new: bool,
        paste_after: bool,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(source_id) = self.content_editing_id.take() else {
            return;
        };
        let next_text = self.content_input.read(cx).value().to_string();
        if next_text.trim().is_empty() {
            self.close_content_editor(window, cx);
            return;
        }

        let target_id = if as_new {
            let (alias, gid) = self
                .selected_item
                .as_ref()
                .map(|it| (it.summary.alias.clone(), it.summary.group_id))
                .unwrap_or_default();
            self.runtime
                .service
                .create_text_item(&next_text, &alias, gid)
        } else {
            self.runtime.service.update_item_text(source_id, &next_text)
        };

        let search_focus = self.search_input.read(cx).focus_handle(cx);
        window.focus(&search_focus, cx);
        self.item_cache.clear();
        self.refresh_items(cx);

        if let Ok(saved_id) = target_id
            && paste_after
        {
            let _ = self.runtime.execute_paste(saved_id, false, false);
            (self.on_request)(PanelRequest::AfterPaste);
        }
    }

    fn close_content_editor(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.content_editing_id = None;
        let search_focus = self.search_input.read(cx).focus_handle(cx);
        window.focus(&search_focus, cx);
        cx.notify();
    }

    fn toggle_pin_selected(&mut self, cx: &mut Context<'_, Self>) {
        if let Some(idx) = self.active_index
            && let Some(RowEntry::Clip(summary)) = self.rows.get(idx)
        {
            if let Err(err) = self.runtime.service.toggle_pin(summary.id) {
                tracing::warn!(error = %err, "toggle pin failed");
            } else {
                self.refresh_items(cx);
            }
        }
    }

    fn delete_selected(&mut self, cx: &mut Context<'_, Self>) {
        let Some(idx) = self.active_index else {
            return;
        };
        match self.rows.get(idx) {
            Some(RowEntry::Clip(summary))
                if self.runtime.service.delete_item(summary.id).is_ok() =>
            {
                self.refresh_items(cx);
            }
            Some(RowEntry::Vault(entry)) if self.runtime.vault.delete_entry(entry.id).is_ok() => {
                self.refresh_items(cx);
            }
            _ => {}
        }
    }

    fn assign_item_group(
        &mut self,
        item_id: ClipItemId,
        group_id: Option<GroupId>,
        cx: &mut Context<'_, Self>,
    ) {
        if let Err(err) = self.runtime.service.assign_group(item_id, group_id) {
            tracing::warn!(error = %err, "assign group failed");
        }
        self.item_cache.remove(&item_id);
        self.refresh_items(cx);
    }

    fn commit_group_create(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(item_id) = self.group_editing_id.or(self.alias_editing_id) else {
            return;
        };
        let name = self.group_input.read(cx).value().trim().to_owned();
        if !name.is_empty()
            && let Ok(gid) = self.runtime.service.create_group(&name)
        {
            self.group_input
                .update(cx, |s, cx| s.set_value("", window, cx));
            self.assign_item_group(item_id, Some(gid), cx);
        }
    }

    fn delete_custom_group(&mut self, gid: GroupId, cx: &mut Context<'_, Self>) {
        if self.runtime.service.delete_group(gid).is_ok() {
            if self.active_group == Some(gid) {
                self.active_group = None;
            }
            self.item_cache.clear();
            self.refresh_items(cx);
        }
    }

    fn is_subform_focused(&self, window: &Window, cx: &App) -> bool {
        if self.vault_ui.editor_open
            || self.alias_editing_id.is_some()
            || self.group_editing_id.is_some()
            || self.content_editing_id.is_some()
        {
            return true;
        }
        let pass_focus = self.vault_ui.passphrase_input.read(cx).focus_handle(cx);
        pass_focus.is_focused(window)
    }

    fn has_active_ime_composition(&self, window: &mut Window, cx: &mut App) -> bool {
        for input in [&self.search_input, &self.alias_input, &self.group_input] {
            if input.update(cx, |s, cx| {
                gpui_kit::EntityInputHandler::marked_text_range(s, window, cx).is_some()
            }) {
                return true;
            }
        }
        if self.content_editing_id.is_some()
            && self.content_input.update(cx, |s, cx| {
                gpui_kit::EntityInputHandler::marked_text_range(s, window, cx).is_some()
            })
        {
            return true;
        }
        self.vault_ui.has_ime_composition(window, cx)
    }

    fn handle_capture_key_down(
        &mut self,
        ev: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.has_active_ime_composition(window, cx) {
            return;
        }

        let key = ev.keystroke.key.as_str();
        let mods = ev.keystroke.modifiers;
        let secondary = mods.secondary(cx);

        match handle_hotkey_key_down(key) {
            HotkeyKeyDecision::SwallowRepeat => {
                cx.stop_propagation();
                return;
            }
            HotkeyKeyDecision::ReleasedAndFocusSearch => {
                self.focus_search_if_unlocked(window, cx);
            }
            HotkeyKeyDecision::PassThrough => {}
        }

        if key == "escape" {
            if self.group_popover_open {
                self.group_popover_open = false;
                cx.notify();
                cx.stop_propagation();
                return;
            }
            if self.context_menu.is_some() {
                self.context_menu = None;
                cx.notify();
                cx.stop_propagation();
                return;
            }
            if self.vault_ui.editor_open {
                self.vault_ui.editor_open = false;
                self.focus_search(window, cx);
                cx.notify();
                cx.stop_propagation();
                return;
            }
            if self.content_editing_id.is_some() {
                self.close_content_editor(window, cx);
                cx.stop_propagation();
                return;
            }
            if self.alias_editing_id.is_some() || self.group_editing_id.is_some() {
                self.close_note_and_group_editor(window, cx);
                cx.stop_propagation();
                return;
            }
            let pass_focused = self
                .vault_ui
                .passphrase_input
                .read(cx)
                .focus_handle(cx)
                .is_focused(window);
            if pass_focused {
                let has_val = !self.vault_ui.passphrase_input.read(cx).value().is_empty();
                if has_val {
                    self.vault_ui
                        .passphrase_input
                        .update(cx, |s, cx| s.set_value("", window, cx));
                } else {
                    self.active_tab = FilterTab::All;
                    self.focus_search(window, cx);
                    self.refresh_items_with_scroll(cx, true);
                }
                cx.stop_propagation();
                return;
            }
        }

        if key == "enter" && secondary && self.content_editing_id.is_some() {
            self.save_content_edit(false, true, window, cx);
            cx.stop_propagation();
            return;
        }

        if self.is_subform_focused(window, cx) {
            return;
        }

        match key {
            "up" if secondary && mods.shift => {
                if let Some(idx) = self.active_index
                    && let Some(RowEntry::Clip(summary)) = self.rows.get(idx)
                    && summary.is_top_pinned()
                {
                    let id = summary.id;
                    self.move_pinned_and_follow(id, PinMoveDirection::Up, cx);
                }
                cx.stop_propagation();
            }
            "down" if secondary && mods.shift => {
                if let Some(idx) = self.active_index
                    && let Some(RowEntry::Clip(summary)) = self.rows.get(idx)
                    && summary.is_top_pinned()
                {
                    let id = summary.id;
                    self.move_pinned_and_follow(id, PinMoveDirection::Down, cx);
                }
                cx.stop_propagation();
            }
            "up" => {
                if !self.rows.is_empty() {
                    let next = match self.active_index {
                        Some(cur) => cur.saturating_sub(1),
                        None => self.rows.len() - 1,
                    };
                    self.select_index(next, cx);
                }
                cx.stop_propagation();
            }
            "down" => {
                if !self.rows.is_empty() {
                    if self
                        .active_index
                        .is_some_and(|cur| cur + 4 >= self.rows.len())
                    {
                        let _ = self.maybe_load_more(cx);
                    }
                    let next = match self.active_index {
                        Some(cur) => (cur + 1).min(self.rows.len() - 1),
                        None => 0,
                    };
                    self.select_index(next, cx);
                }
                cx.stop_propagation();
            }
            "pageup" => {
                if !self.rows.is_empty() {
                    let next = self.active_index.unwrap_or(0).saturating_sub(7);
                    self.select_index(next, cx);
                }
                cx.stop_propagation();
            }
            "pagedown" => {
                if !self.rows.is_empty() {
                    if self
                        .active_index
                        .is_some_and(|cur| cur + 10 >= self.rows.len())
                    {
                        let _ = self.maybe_load_more(cx);
                    }
                    let next = (self.active_index.unwrap_or(0) + 7).min(self.rows.len() - 1);
                    self.select_index(next, cx);
                }
                cx.stop_propagation();
            }
            "home" if self.search_query.is_empty() && !secondary => {
                if !self.rows.is_empty() {
                    self.select_index(0, cx);
                }
                cx.stop_propagation();
            }
            "end" if self.search_query.is_empty() && !secondary => {
                if !self.rows.is_empty() {
                    let _ = self.maybe_load_more(cx);
                    self.select_index(self.rows.len() - 1, cx);
                }
                cx.stop_propagation();
            }
            "enter" => {
                self.activate_selected(mods.shift);
                cx.stop_propagation();
            }
            "escape" => {
                if self.active_group.is_some() {
                    self.active_group = None;
                    self.fetch_limit = INITIAL_FETCH_LIMIT;
                    self.refresh_items_with_scroll(cx, true);
                } else if !self.search_query.is_empty() {
                    self.search_query.clear();
                    self.fetch_limit = INITIAL_FETCH_LIMIT;
                    self.search_input
                        .update(cx, |state, cx| state.set_value("", window, cx));
                    self.refresh_items_with_scroll(cx, true);
                } else {
                    (self.on_request)(PanelRequest::HideWindow);
                }
                cx.stop_propagation();
            }
            "\\" if secondary => {
                self.toggle_compact(window, cx);
                cx.stop_propagation();
            }
            "p" if secondary => {
                self.toggle_pin_selected(cx);
                cx.stop_propagation();
            }
            "t" if secondary => {
                if let Some(idx) = self.active_index
                    && let Some(RowEntry::Clip(summary)) = self.rows.get(idx)
                {
                    (self.on_request)(PanelRequest::PinToScreen(summary.id));
                }
                cx.stop_propagation();
            }
            "e" if secondary => {
                self.begin_content_edit(window, cx);
                cx.stop_propagation();
            }
            "f2" if !secondary && !mods.alt => {
                self.begin_alias_edit(window, cx);
                cx.stop_propagation();
            }
            "m" if secondary => {
                self.begin_alias_edit(window, cx);
                cx.stop_propagation();
            }
            "g" if secondary => {
                self.begin_group_edit(window, cx);
                cx.stop_propagation();
            }
            "n" if secondary => {
                self.active_tab = FilterTab::Accounts;
                let cfg = self.runtime.snapshot_config();
                if self
                    .runtime
                    .vault
                    .is_unlocked(cfg.vault_unlock_policy, cfg.vault_timeout_minutes)
                {
                    if self.is_slim {
                        self.toggle_compact(window, cx);
                    }
                    self.vault_ui.open_new(window, cx);
                }
                self.refresh_items_with_scroll(cx, true);
                cx.stop_propagation();
            }
            "delete" | "backspace" if secondary || mods.alt => {
                self.delete_selected(cx);
                cx.stop_propagation();
            }
            "f" if secondary => {
                let focus = self.search_input.read(cx).focus_handle(cx);
                window.focus(&focus, cx);
                cx.stop_propagation();
            }
            _ if secondary && key.len() == 1 => {
                if let Some(digit) = key.chars().next().and_then(|c| c.to_digit(10))
                    && (1..=9).contains(&digit)
                {
                    self.activate_slot(digit as usize);
                    cx.stop_propagation();
                }
            }
            _ => {}
        }
    }

    fn current_copied_label(&mut self) -> Option<String> {
        if let Some((label, at)) = &self.copied_feedback {
            if at.elapsed() < Duration::from_millis(1500) {
                return Some(label.clone());
            }
            self.copied_feedback = None;
        }
        None
    }

    fn record_copied_feedback(&mut self, key: String, cx: &mut Context<'_, Self>) {
        self.copied_feedback = Some((key, Instant::now()));
        cx.notify();
        self.copied_clear_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(1550))
                .await;
            let _ = this.update(cx, |panel, cx| {
                if panel
                    .copied_feedback
                    .as_ref()
                    .is_some_and(|(_, at)| at.elapsed() >= Duration::from_millis(1500))
                {
                    panel.copied_feedback = None;
                    cx.notify();
                }
            });
        }));
    }

    fn save_image_to_disk(&mut self, id: ClipItemId, cx: &mut Context<'_, Self>) {
        let Ok(ClipboardPayload::Image { png_bytes, .. }) =
            self.runtime.service.load_payload_for_paste(id, false)
        else {
            return;
        };
        let default_dir = self.runtime.backup_dir();
        let suggested = format!("clipboardx-{}.png", id.0);
        let modal_guard = self.runtime.enter_modal_dialog();
        let rx = cx.prompt_for_new_path(&default_dir, Some(&suggested));
        cx.spawn(async move |this, cx| {
            let _modal_guard = modal_guard;
            if let Ok(Ok(Some(path))) = rx.await {
                if let Err(err) = std::fs::write(&path, &png_bytes) {
                    tracing::warn!(error = %err, "save PNG image failed");
                    return;
                }
                let _ = this.update(cx, |panel, cx| {
                    panel.record_copied_feedback("top-img-save-chip".to_owned(), cx);
                });
            }
        })
        .detach();
    }

    fn select_clip_by_id(&mut self, id: ClipItemId, cx: &mut Context<'_, Self>) {
        if let Some(new_idx) = self
            .rows
            .iter()
            .position(|row| matches!(row, RowEntry::Clip(s) if s.id == id))
        {
            self.select_index(new_idx, cx);
        }
    }

    fn toggle_top_pin_and_follow(
        &mut self,
        id: ClipItemId,
        is_top_pinned: bool,
        cx: &mut Context<'_, Self>,
    ) {
        if is_top_pinned {
            let _ = self.runtime.service.unpin_item(id);
        } else {
            let _ = self.runtime.service.pin_item(id);
        }
        self.item_cache.remove(&id);
        self.refresh_items(cx);
        self.select_clip_by_id(id, cx);
    }

    fn move_pinned_and_follow(
        &mut self,
        id: ClipItemId,
        direction: PinMoveDirection,
        cx: &mut Context<'_, Self>,
    ) {
        if self.runtime.service.move_pinned_item(id, direction).is_ok() {
            self.item_cache.clear();
            self.refresh_items(cx);
            self.select_clip_by_id(id, cx);
        }
    }

    fn pinned_clip_count(&self) -> usize {
        self.rows
            .iter()
            .filter(|row| matches!(row, RowEntry::Clip(s) if s.is_top_pinned()))
            .count()
    }

    fn build_native_drag_data(&self, id: ClipItemId) -> Option<NativeDragData> {
        let item = self.runtime.service.get_item(id).ok()?;
        match item.summary.kind {
            ClipKind::Files => {
                let meta: serde_json::Value =
                    serde_json::from_str(&item.summary.meta_json).unwrap_or_default();
                let paths: Vec<PathBuf> = meta["paths"]
                    .as_array()
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|v| v.as_str().map(PathBuf::from))
                            .collect()
                    })
                    .unwrap_or_else(|| {
                        item.full_text
                            .lines()
                            .map(str::trim)
                            .filter(|l| !l.is_empty())
                            .map(PathBuf::from)
                            .collect()
                    });
                let existing: Vec<PathBuf> = paths.into_iter().filter(|p| p.exists()).collect();
                if existing.is_empty() {
                    Some(NativeDragData::Text(item.full_text))
                } else {
                    Some(NativeDragData::Files(existing))
                }
            }
            ClipKind::Image => {
                let hash = item.blob_ref.as_deref()?;
                let png_bytes = self
                    .runtime
                    .service
                    .store()
                    .blobs()
                    .get_image_png_bytes(hash)
                    .ok()?;
                let temp_path = write_temp_drag_png(&png_bytes, &format!("clip-{}", id.0)).ok()?;
                Some(NativeDragData::Files(vec![temp_path]))
            }
            ClipKind::Text | ClipKind::RichText => Some(NativeDragData::Text(item.full_text)),
        }
    }

    fn launch_native_drag_for_clip(&mut self, id: ClipItemId, cx: &mut Context<'_, Self>) {
        self.row_icon_drag = None;
        self.pressed_clip_id = None;
        (self.on_request)(PanelRequest::HoverPreview(None));
        let Some(guard) = NativeDragFlightGuard::try_acquire(&self.native_drag_in_flight) else {
            cx.notify();
            return;
        };
        let Some(drag_data) = self.build_native_drag_data(id) else {
            drop(guard);
            cx.notify();
            return;
        };
        cx.notify();
        // Defer modal OS `DoDragDrop` to the top-level foreground executor tick so it runs
        // outside GPUI's `AppCell`/`Entity` mutable borrow stack and cannot trigger `BorrowMutError`
        // when the nested Win32 modal loop re-enters `WndProc`.
        cx.foreground_executor()
            .spawn(async move {
                let _guard = guard;
                let _ = start_native_drag(&drag_data);
            })
            .detach();
    }

    fn handle_row_icon_drag_move(
        &mut self,
        ev: &MouseMoveEvent,
        _window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(mut drag) = self.row_icon_drag else {
            return;
        };
        if ev.pressed_button != Some(MouseButton::Left) {
            self.row_icon_drag = None;
            cx.notify();
            return;
        }
        let dx = f32::from(ev.position.x - drag.start_pos.x);
        let dy = f32::from(ev.position.y - drag.start_pos.y);
        if !drag.active {
            if dx.hypot(dy) < 5.0 {
                return;
            }
            drag.active = true;
            self.pressed_clip_id = None;
            (self.on_request)(PanelRequest::HoverPreview(None));
        }

        let horizontal_pull_out = dx.abs() >= 36.0 && dx.abs() > dy.abs() * 1.35;
        let outside_panel = is_cursor_over_own_window() == Some(false);
        if !drag.is_top_pinned || outside_panel || horizontal_pull_out {
            self.launch_native_drag_for_clip(drag.item_id, cx);
            return;
        }

        let pinned_count = self.pinned_clip_count();
        if pinned_count > 1 {
            let cfg = self.runtime.snapshot_config();
            let stride = cfg.scaled_list_row_stride().max(24.0);
            let delta_rows = (dy / stride).round() as isize;
            let base_pin_idx = self
                .rows
                .iter()
                .take(drag.source_row_index)
                .filter(|r| matches!(r, RowEntry::Clip(s) if s.is_top_pinned()))
                .count() as isize;
            let clamped = (base_pin_idx + delta_rows).clamp(0, (pinned_count - 1) as isize);
            drag.target_pinned_index = Some(clamped as usize);
        }
        self.row_icon_drag = Some(drag);
        cx.notify();
    }

    fn handle_row_icon_drag_end(
        &mut self,
        _ev: &MouseUpEvent,
        _window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(drag) = self.row_icon_drag.take() else {
            return;
        };
        if !drag.active {
            if let Some(cur_idx) = self
                .rows
                .iter()
                .position(|row| matches!(row, RowEntry::Clip(s) if s.id == drag.item_id))
            {
                self.select_index(cur_idx, cx);
            }
            let _ = self.runtime.execute_paste(drag.item_id, false, false);
            (self.on_request)(PanelRequest::AfterPaste);
            return;
        }

        if drag.is_top_pinned
            && let Some(target_idx) = drag.target_pinned_index
            && self
                .runtime
                .service
                .move_pinned_to(drag.item_id, target_idx)
                .is_ok()
        {
            self.item_cache.clear();
            self.refresh_items(cx);
            self.select_clip_by_id(drag.item_id, cx);
            return;
        }
        cx.notify();
    }
}

impl Render for HistoryPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        self.runtime.flush_evicted_gpu_images(Some(window), cx);
        let palette = self.palette.clone();
        let cfg = self.runtime.snapshot_config();
        let drawer_open = self
            .drawer_transition
            .map_or(if self.is_slim { 0.0 } else { 1.0 }, |dt| {
                dt.open.clamp(0.0, 1.0)
            });
        let left_list_width = cfg.scaled_left_list_width();
        let drawer_layout = self
            .drawer_transition
            .map(|dt| compute_drawer_layout(dt, left_list_width));
        let slim_visual = if self.drawer_transition.is_some() {
            drawer_open < 0.5
        } else {
            self.is_slim
        };
        let is_accounts = self.active_tab == FilterTab::Accounts;

        if !slim_visual
            && !is_accounts
            && self.content_editing_id.is_none()
            && let (Some(item), Some(prep)) = (&self.selected_item, &self.prepared_preview)
            && matches!(item.summary.kind, ClipKind::Text | ClipKind::RichText)
        {
            let text_opt = if cfg.mask_sensitive_preview
                && self.revealed_sensitive_id != Some(item.summary.id)
                && let Some(sens) = prep.semantic.sensitive.as_ref()
            {
                Some(sens.masked_preview.as_str())
            } else {
                match item.summary.subtype {
                    SmartSubtype::Plain => Some(prep.plain_truncated.as_str()),
                    SmartSubtype::Code | SmartSubtype::Json => Some(prep.code_visible.as_str()),
                    _ => None,
                }
            };
            if let Some(text) = text_opt {
                let bounded = clamp_textarea_preview_text(text);
                sync_readonly_textarea(&self.preview_textarea, &bounded, window, cx);
            }
        }

        let copied_badge = self.current_copied_label();
        let is_paused = self.runtime.is_paused();
        let vault_unlocked = self
            .runtime
            .vault
            .is_unlocked(cfg.vault_unlock_policy, cfg.vault_timeout_minutes);
        if !vault_unlocked
            && (self.selected_vault.is_some()
                || self.rows.iter().any(|r| matches!(r, RowEntry::Vault(_))))
        {
            self.selected_vault = None;
            self.vault_ui.reveal_password = false;
            self.vault_ui.confirm_delete_id = None;
            if is_accounts {
                self.rows = Rc::from([]);
                self.total_count = 0;
                self.active_index = None;
            } else {
                let filtered: Vec<RowEntry> = self
                    .rows
                    .iter()
                    .filter(|r| !matches!(r, RowEntry::Vault(_)))
                    .cloned()
                    .collect();
                self.rows = Rc::from(filtered);
                if let Some(idx) = self.active_index
                    && idx >= self.rows.len()
                {
                    self.active_index = self.rows.len().checked_sub(1);
                }
            }
            self.list_state
                .reset_with_uniform_height(self.rows.len(), px(cfg.scaled_list_row_stride()));
            if self.is_slim {
                (self.on_request)(PanelRequest::HoverPreview(None));
            }
        }

        let show_right = drawer_layout.map_or(!self.is_slim, |l| l.show_right_drawer);
        let show_slim_locked_vault = !show_right && slim_visual && is_accounts && !vault_unlocked;
        let body_px = drawer_layout.map_or(if slim_visual { 8.0 } else { 10.0 }, |l| l.body_px);
        let body_gap = drawer_layout.map_or(if show_right { 10.0 } else { 0.0 }, |l| l.body_gap);
        let extra_chrome_opacity = drawer_layout.map_or(if slim_visual { 0.0 } else { 1.0 }, |l| {
            l.extra_chrome_opacity
        });
        let show_extra_chrome = extra_chrome_opacity > 0.01;

        let count_text = if is_accounts {
            t!("vault.count_entries", count = self.total_count).to_string()
        } else {
            t!("search.count_items", count = self.total_count).to_string()
        };

        let cached_image = self.selected_item.as_ref().and_then(|item| {
            self.cached_image
                .as_ref()
                .filter(|(cached_id, _)| *cached_id == item.summary.id)
                .map(|(_, img)| Arc::clone(img))
        });

        let active_index = self.active_index;
        let pointer_hovered_index = self.pointer_hovered_index;
        let rows_snapshot = Rc::clone(&self.rows);
        let runtime_for_list = Rc::clone(&self.runtime);
        let groups_for_list = self.groups.clone();
        let search_query_for_list = self.search_query.clone();
        let mask_sensitive_for_list = cfg.mask_sensitive_preview;
        let active_row_drag = self.row_icon_drag;
        let ui_scale = cfg.ui_scale_factor();
        let list_palette = palette.clone();
        let list_weak = cx.weak_entity();
        let window_pinned = self.window_pinned;
        let update_state = self.runtime.update_status();
        let has_update_badge = update_state.has_actionable_update();
        let update_banner_info = if self.runtime.is_update_banner_dismissed() {
            None
        } else {
            update_state.release_info().cloned()
        };
        let update_is_ready = matches!(
            update_state,
            crate::state::UpdateStatus::ReadyToRestart { .. }
        );
        let update_is_downloading =
            matches!(update_state, crate::state::UpdateStatus::Downloading(_));

        let mut right_pane = if show_right || show_slim_locked_vault {
            Some(self.build_right_pane(
                vault_unlocked,
                &cfg,
                cached_image,
                copied_badge.as_deref(),
                &palette,
                cx,
            ))
        } else {
            None
        };

        let context_overlay = self.render_context_menu_overlay(slim_visual, &palette, cx);
        let group_popover_overlay = self.render_group_popover_overlay(slim_visual, &palette, cx);

        let footer_hint = if self.active_group.is_some() {
            t!("groups.filter_active_hint").to_string()
        } else if is_accounts {
            t!("footer.vault_hint").to_string()
        } else if slim_visual {
            t!("footer.slim_hint").to_string()
        } else {
            t!("footer.dual_hint").to_string()
        };

        let status_dot_color = if is_paused || (is_accounts && !vault_unlocked) {
            palette.accent_amber
        } else {
            palette.accent_green
        };
        let status_label = if is_paused {
            t!("footer.paused").to_string()
        } else if is_accounts {
            t!("footer.vault_encrypted").to_string()
        } else if slim_visual {
            t!("footer.docked_right").to_string()
        } else {
            t!("footer.encrypted_local").to_string()
        };

        let row_drag_listener = {
            let weak_move = cx.weak_entity();
            let weak_up = cx.weak_entity();
            canvas(
                |_, _, _| (),
                move |_, _, window, _| {
                    let weak_move = weak_move.clone();
                    window.on_mouse_event(move |ev: &MouseMoveEvent, phase, window, cx| {
                        if !phase.capture() {
                            return;
                        }
                        let _ = weak_move.update(cx, |this, cx| {
                            if this.row_icon_drag.is_some() {
                                this.handle_row_icon_drag_move(ev, window, cx);
                            }
                        });
                    });
                    let weak_up = weak_up.clone();
                    window.on_mouse_event(move |ev: &MouseUpEvent, phase, window, cx| {
                        if !phase.capture() || ev.button != MouseButton::Left {
                            return;
                        }
                        let _ = weak_up.update(cx, |this, cx| {
                            if this.row_icon_drag.is_some() {
                                this.handle_row_icon_drag_end(ev, window, cx);
                            }
                        });
                    });
                },
            )
            .absolute()
            .size(px(0.0))
        };

        div()
            .id("clipboardx-history-root")
            .track_focus(&self.focus_handle)
            .capture_key_down(cx.listener(Self::handle_capture_key_down))
            .relative()
            .size_full()
            .font_family(ui_font_family())
            .text_color(palette.text_primary)
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(row_drag_listener)
            // 1. Topbar (full-width search input + borderless icon actions)
            .child(
                div()
                    .w_full()
                    .pt(px(10.0))
                    .pb(px(6.0))
                    .pl(px(lerp_f32(10.0, 14.0, drawer_open)))
                    .pr(px(lerp_f32(10.0, 12.0, drawer_open)))
                    .flex()
                    .items_center()
                    .gap(px(lerp_f32(6.0, 8.0, drawer_open)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h(px(spx(ui_scale, 26.0)))
                            .rounded(px(8.0))
                            .bg(palette.bg_input)
                            .px(px(10.0))
                            .flex()
                            .items_center()
                            .gap(px(7.0))
                            .child(app_icon(
                                AppIcon::Search,
                                spx(ui_scale, lerp_f32(12.0, 13.0, drawer_open)),
                                palette.text_muted,
                            ))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(spx(ui_scale, 11.5)))
                                    .line_height(px(spx(ui_scale, 15.0)))
                                    .child(input_shield(
                                        "history-search-shield",
                                        Input::new(&self.search_input)
                                            .appearance(false)
                                            .bordered(false)
                                            .focus_bordered(false)
                                            .cleanable(true)
                                            .text_size(px(spx(ui_scale, 11.5)))
                                            .into_any_element(),
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(lerp_f32(2.0, 4.0, drawer_open)))
                            .flex_shrink_0()
                            .when(is_accounts, |el| {
                                el.child(clean_topbar_icon_btn(
                                    "btn-new-account",
                                    AppIcon::Plus,
                                    palette.accent_blue,
                                    Some(palette.accent_blue_soft),
                                    &palette,
                                    drawer_open,
                                    cx.listener(|this, _, window, cx| {
                                        if this.is_slim {
                                            this.toggle_compact(window, cx);
                                        }
                                        if this.runtime.vault.is_unlocked(
                                            this.runtime.snapshot_config().vault_unlock_policy,
                                            this.runtime.snapshot_config().vault_timeout_minutes,
                                        ) {
                                            this.vault_ui.open_new(window, cx);
                                            cx.notify();
                                        } else {
                                            let focus = this
                                                .vault_ui
                                                .passphrase_input
                                                .read(cx)
                                                .focus_handle(cx);
                                            window.focus(&focus, cx);
                                        }
                                    }),
                                ))
                            })
                            .child(pin_window_topbar_btn(
                                "btn-pin-window",
                                window_pinned,
                                &palette,
                                drawer_open,
                                cx.listener(|this, _, _, _| {
                                    (this.on_request)(PanelRequest::ToggleWindowPin);
                                }),
                            ))
                            .child(clean_topbar_icon_btn(
                                "btn-compact",
                                if slim_visual {
                                    AppIcon::ExpandSidebar
                                } else {
                                    AppIcon::CollapseSidebar
                                },
                                palette.text_secondary,
                                None,
                                &palette,
                                drawer_open,
                                cx.listener(|this, _, window, cx| {
                                    this.toggle_compact(window, cx);
                                }),
                            ))
                            .when(!(slim_visual && is_accounts), |el| {
                                el.child(settings_topbar_icon_btn(
                                    "btn-settings",
                                    has_update_badge,
                                    &palette,
                                    drawer_open,
                                    cx.listener(|this, _, _, _| {
                                        if this.runtime.update_status().has_actionable_update() {
                                            (this.on_request)(PanelRequest::OpenSettingsAbout);
                                        } else {
                                            (this.on_request)(PanelRequest::OpenSettings);
                                        }
                                    }),
                                ))
                            })
                            .child(clean_topbar_icon_btn(
                                "btn-close",
                                AppIcon::Close,
                                palette.text_secondary,
                                None,
                                &palette,
                                drawer_open,
                                cx.listener(|this, _, _, _| {
                                    (this.on_request)(PanelRequest::HideWindow);
                                }),
                            )),
                    ),
            )
            // 2. Filter Strip (slim tabs stay rock-steady; dual-only tabs & group count fade cleanly)
            .child(
                div()
                    .w_full()
                    .overflow_hidden()
                    .pt(px(2.0))
                    .pb(px(lerp_f32(6.0, 8.0, drawer_open)))
                    .px(px(lerp_f32(10.0, 14.0, drawer_open)))
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .flex_shrink_0()
                            .gap(px(lerp_f32(2.0, 4.0, drawer_open)))
                            .children(FilterTab::ALL_FULL.iter().copied().filter_map(|tab| {
                                let is_extra_tab = !FilterTab::ALL_SLIM.contains(&tab);
                                if is_extra_tab && !show_extra_chrome {
                                    return None;
                                }
                                let active = self.active_tab == tab;
                                let label = t!(tab.i18n_key()).to_string();
                                let tab_opacity = if is_extra_tab {
                                    extra_chrome_opacity
                                } else {
                                    1.0
                                };

                                Some(
                                    div()
                                        .id(SharedString::from(format!("tab-{}", tab.i18n_key())))
                                        .cursor_pointer()
                                        .px(px(lerp_f32(8.0, 9.0, drawer_open)))
                                        .py(px(3.0))
                                        .rounded(px(7.0))
                                        .opacity(tab_opacity)
                                        .bg(if active {
                                            palette.bg_selected
                                        } else {
                                            gpui_kit::transparent_black()
                                        })
                                        .hover(|s| if active { s } else { s.bg(palette.bg_hover) })
                                        .flex()
                                        .items_center()
                                        .text_size(px(spx(ui_scale, 11.0)))
                                        .line_height(px(spx(ui_scale, 14.0)))
                                        .font_weight(if active {
                                            FontWeight::MEDIUM
                                        } else {
                                            FontWeight::NORMAL
                                        })
                                        .text_color(if active {
                                            palette.accent_blue
                                        } else {
                                            palette.text_muted
                                        })
                                        .on_hover(cx.listener(
                                            move |this, entered: &bool, _, cx| {
                                                if !*entered {
                                                    this.hover_tab_task = None;
                                                    return;
                                                }
                                                if !is_blind_dragging()
                                                    && this.active_tab != tab
                                                    && !this.is_editing_inline()
                                                {
                                                    this.hover_tab_task =
                                                        Some(cx.spawn(async move |weak, cx| {
                                                            cx.background_executor()
                                                                .timer(Duration::from_millis(
                                                                    TAB_HOVER_DWELL_MS,
                                                                ))
                                                                .await;
                                                            let _ = weak.update(cx, |panel, cx| {
                                                                if !is_blind_dragging()
                                                                    && !panel.is_editing_inline()
                                                                {
                                                                    panel
                                                                        .switch_filter_tab(tab, cx);
                                                                }
                                                            });
                                                        }));
                                                }
                                            },
                                        ))
                                        .on_mouse_down(MouseButton::Left, |_, _, _| {
                                            reset_blind_drag_click_guard();
                                        })
                                        .on_mouse_up(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                if !is_blind_dragging()
                                                    && !was_blind_drag_consumed()
                                                {
                                                    this.hover_tab_task = None;
                                                    this.switch_filter_tab(tab, cx);
                                                }
                                            }),
                                        )
                                        .child(label),
                                )
                            })),
                    )
                    .child(div().id("filter-drag-spacer").flex_1().h_full())
                    .when(show_extra_chrome, |el| {
                        let active_group_name = self.active_group.and_then(|gid| {
                            self.groups
                                .iter()
                                .find(|g| g.id == gid)
                                .map(|g| g.name.clone())
                        });
                        let group_btn_label = match &active_group_name {
                            Some(name) => t!("groups.filter_active", name = name).to_string(),
                            None => t!("groups.filter_btn").to_string(),
                        };
                        let group_active = active_group_name.is_some() || self.group_popover_open;

                        el.child(
                            div()
                                .flex_shrink_0()
                                .opacity(extra_chrome_opacity)
                                .flex()
                                .items_center()
                                .gap(px(8.0))
                                .when(!is_accounts, |row| {
                                    row.child(
                                        div()
                                            .id("filter-group-dropdown-btn")
                                            .cursor_pointer()
                                            .px(px(8.0))
                                            .py(px(2.5))
                                            .rounded(px(6.0))
                                            .bg(if group_active {
                                                palette.accent_blue_soft
                                            } else {
                                                gpui_kit::transparent_black()
                                            })
                                            .hover(|s| {
                                                if group_active {
                                                    s
                                                } else {
                                                    s.bg(palette.bg_hover)
                                                }
                                            })
                                            .text_size(px(10.0))
                                            .line_height(px(13.0))
                                            .font_weight(if group_active {
                                                FontWeight::MEDIUM
                                            } else {
                                                FontWeight::NORMAL
                                            })
                                            .text_color(if group_active {
                                                palette.accent_blue
                                            } else {
                                                palette.text_muted
                                            })
                                            .on_mouse_down(MouseButton::Left, |_, _, _| {
                                                reset_blind_drag_click_guard();
                                            })
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                if !was_blind_drag_consumed() {
                                                    this.context_menu = None;
                                                    this.group_popover_open =
                                                        !this.group_popover_open;
                                                    cx.notify();
                                                }
                                            }))
                                            .child(group_btn_label),
                                    )
                                })
                                .child(
                                    div()
                                        .id("filter-count-drag")
                                        .text_size(px(10.0))
                                        .line_height(px(13.0))
                                        .text_color(palette.text_muted)
                                        .child(count_text),
                                ),
                        )
                    }),
            )
            // 2.5 In-App Update Notification Banner (dismissible per session)
            .when_some(update_banner_info, |el, info| {
                let banner_bg = if update_is_ready {
                    palette.accent_blue_soft
                } else {
                    palette.accent_green_soft
                };
                let accent_fg = if update_is_ready {
                    palette.accent_blue
                } else {
                    palette.accent_green
                };
                let title_str = if update_is_ready {
                    t!("settings.about.banner_ready", version = info.version).to_string()
                } else if update_is_downloading {
                    t!("settings.about.banner_downloading", version = info.version).to_string()
                } else {
                    t!("settings.about.banner_available", version = info.version).to_string()
                };
                let summary_opt = if slim_visual || update_is_ready || update_is_downloading {
                    None
                } else {
                    info.headline_note()
                };
                let cta_label = if update_is_ready {
                    t!("settings.about.banner_restart_btn").to_string()
                } else {
                    t!("settings.about.banner_view_btn").to_string()
                };
                let rt_dismiss = Rc::clone(&self.runtime);
                let rt_apply = Rc::clone(&self.runtime);
                let on_req_banner = Rc::clone(&self.on_request);
                let on_req_cta = Rc::clone(&self.on_request);

                el.child(
                    div()
                        .w_full()
                        .px(px(if slim_visual { 8.0 } else { 12.0 }))
                        .pb(px(6.0))
                        .child(
                            div()
                                .id("main-update-banner")
                                .w_full()
                                .h(px(28.0))
                                .pl(px(10.0))
                                .pr(px(6.0))
                                .rounded(px(7.0))
                                .bg(banner_bg)
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(8.0))
                                .on_mouse_down(MouseButton::Left, |_, _, _| {
                                    reset_blind_drag_click_guard();
                                })
                                .on_click(move |_, _, _| {
                                    if !was_blind_drag_consumed() {
                                        (on_req_banner)(PanelRequest::OpenSettingsAbout);
                                    }
                                })
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .flex()
                                        .items_center()
                                        .gap(px(6.0))
                                        .child(app_icon(AppIcon::NewVer, 12.0, accent_fg))
                                        .child(
                                            div()
                                                .flex_shrink_0()
                                                .text_size(px(10.5))
                                                .line_height(px(14.0))
                                                .font_weight(FontWeight::BOLD)
                                                .text_color(accent_fg)
                                                .child(title_str),
                                        )
                                        .when_some(summary_opt, |row, summary| {
                                            row.child(
                                                div()
                                                    .flex_shrink_0()
                                                    .text_size(px(10.5))
                                                    .line_height(px(14.0))
                                                    .text_color(palette.text_muted)
                                                    .child("·"),
                                            )
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .truncate()
                                                    .text_size(px(10.5))
                                                    .line_height(px(14.0))
                                                    .text_color(palette.text_secondary)
                                                    .child(summary),
                                            )
                                        }),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .flex()
                                        .items_center()
                                        .gap(px(5.0))
                                        .child(
                                            div()
                                                .id("main-update-banner-cta")
                                                .cursor_pointer()
                                                .px(px(7.0))
                                                .py(px(2.0))
                                                .rounded(px(5.0))
                                                .bg(accent_fg)
                                                .text_size(px(9.5))
                                                .line_height(px(13.0))
                                                .font_weight(FontWeight::BOLD)
                                                .text_color(palette.accent_on_primary)
                                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                    reset_blind_drag_click_guard();
                                                    cx.stop_propagation();
                                                })
                                                .on_click(move |_, _, cx| {
                                                    cx.stop_propagation();
                                                    if !was_blind_drag_consumed() {
                                                        if update_is_ready {
                                                            if let Ok(true) =
                                                                rt_apply.apply_staged_update()
                                                            {
                                                                cx.quit();
                                                            }
                                                        } else {
                                                            (on_req_cta)(
                                                                PanelRequest::OpenSettingsAbout,
                                                            );
                                                        }
                                                    }
                                                })
                                                .child(cta_label),
                                        )
                                        .child(
                                            div()
                                                .id("main-update-banner-dismiss")
                                                .cursor_pointer()
                                                .size(px(18.0))
                                                .rounded(px(4.0))
                                                .hover(|s| s.bg(palette.bg_hover))
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                    reset_blind_drag_click_guard();
                                                    cx.stop_propagation();
                                                })
                                                .on_click(move |_, _, cx| {
                                                    cx.stop_propagation();
                                                    if !was_blind_drag_consumed() {
                                                        rt_dismiss.dismiss_update_banner();
                                                    }
                                                })
                                                .child(app_icon(
                                                    AppIcon::Close,
                                                    9.0,
                                                    palette.text_muted,
                                                )),
                                        ),
                                ),
                        ),
                )
            })
            // 3. History List + Right Preview Pane
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .pb(px(6.0))
                    .px(px(body_px))
                    .flex()
                    .gap(px(body_gap))
                    .child(
                        div()
                            .when_some(drawer_layout, |el, layout| {
                                el.w(px(layout.left_w)).flex_shrink_0()
                            })
                            .when(drawer_layout.is_none() && show_right, |el| {
                                el.w(px(left_list_width)).flex_shrink_0()
                            })
                            .when(drawer_layout.is_none() && !show_right, |el| {
                                el.flex_1().min_w_0()
                            })
                            .h_full()
                            .overflow_hidden()
                            .child(if show_slim_locked_vault {
                                right_pane
                                    .take()
                                    .unwrap_or_else(|| div().into_any_element())
                            } else if slim_visual && rows_snapshot.is_empty() {
                                render_slim_empty_state(is_accounts, &palette)
                            } else {
                                let total_count_for_list = self.total_count;
                                let fetch_limit_for_list = self.fetch_limit;
                                list(self.list_state.clone(), move |ix, _window, cx| {
                                    let Some(entry) = rows_snapshot.get(ix) else {
                                        return div().into_any_element();
                                    };
                                    if ix + 15 >= rows_snapshot.len()
                                        && rows_snapshot.len() >= fetch_limit_for_list
                                        && (rows_snapshot.len() as u64) < total_count_for_list
                                        && fetch_limit_for_list < MAX_FETCH_LIMIT
                                    {
                                        let weak_more = list_weak.clone();
                                        cx.defer(move |cx| {
                                            let _ = weak_more.update(cx, |panel, cx| {
                                                let _ = panel.maybe_load_more(cx);
                                            });
                                        });
                                    }
                                    let is_active = active_index == Some(ix);
                                    let is_pointer_hovered = pointer_hovered_index == Some(ix);

                                    let weak_press = list_weak.clone();
                                    let on_clip_press: ClipItemCb =
                                        Rc::new(move |clip_id, cx: &mut App| {
                                            let _ = weak_press.update(cx, |panel, _| {
                                                panel.pressed_clip_id = Some(clip_id);
                                            });
                                        });

                                    let weak_clip_act = list_weak.clone();
                                    let on_clip_activate: ClipItemCb =
                                        Rc::new(move |clip_id, cx: &mut App| {
                                            let _ = weak_clip_act.update(cx, |panel, cx| {
                                                let pressed = panel.pressed_clip_id.take();
                                                if !should_activate_pressed_clip(pressed, clip_id) {
                                                    return;
                                                }
                                                if let Some(cur_idx) = panel.rows.iter().position(
                                                    |row| matches!(row, RowEntry::Clip(s) if s.id == clip_id),
                                                ) {
                                                    panel.select_index(cur_idx, cx);
                                                }
                                                let _ = panel
                                                    .runtime
                                                    .execute_paste(clip_id, false, false);
                                                (panel.on_request)(PanelRequest::AfterPaste);
                                            });
                                        });

                                    let weak_act = list_weak.clone();
                                    let on_activate: RowIndexCb =
                                        Rc::new(move |idx, cx: &mut App| {
                                            let _ = weak_act.update(cx, |panel, cx| {
                                                panel.select_index(idx, cx);
                                                panel.activate_selected(false);
                                            });
                                        });

                                    let weak_hov = list_weak.clone();
                                    let on_hover: RowHoverCb =
                                        Rc::new(move |idx, entered, cx: &mut App| {
                                            let _ = weak_hov.update(cx, |panel, cx| {
                                                if panel.context_menu.is_some() {
                                                    return;
                                                }
                                                let (next_active, next_pointer) = next_hover_state(
                                                    panel.active_index,
                                                    panel.pointer_hovered_index,
                                                    idx,
                                                    entered,
                                                );
                                                let active_changed =
                                                    panel.active_index != next_active;
                                                let pointer_changed =
                                                    panel.pointer_hovered_index != next_pointer;
                                                if !active_changed && !pointer_changed {
                                                    return;
                                                }
                                                panel.active_index = next_active;
                                                panel.pointer_hovered_index = next_pointer;

                                                if !panel.is_slim && !panel.is_editing_inline() {
                                                    if active_changed {
                                                        panel.load_preview_entry();
                                                    }
                                                } else if panel.is_slim {
                                                    let hover_req = next_pointer.and_then(|ix| {
                                                        panel.hover_preview_request_for_index(
                                                            ix, false,
                                                        )
                                                    });
                                                    (panel.on_request)(PanelRequest::HoverPreview(
                                                        hover_req,
                                                    ));
                                                }
                                                cx.notify();
                                            });
                                        });

                                    let weak_ctx = list_weak.clone();
                                    let on_context_menu: RowContextMenuCb =
                                        Rc::new(move |idx, pos, cx: &mut App| {
                                            let _ = weak_ctx.update(cx, |panel, cx| {
                                                (panel.on_request)(PanelRequest::HoverPreview(
                                                    None,
                                                ));
                                                panel.select_index(idx, cx);
                                                panel.pointer_hovered_index = None;
                                                panel.context_menu = Some(ContextMenuState {
                                                    row_index: idx,
                                                    position: pos,
                                                });
                                                cx.notify();
                                            });
                                        });

                                    match entry {
                                        RowEntry::Clip(summary) => {
                                            let thumb = if summary.kind == ClipKind::Image {
                                                runtime_for_list
                                                    .cached_image_thumb(summary.id)
                                                    .map(|cached| cached.image)
                                            } else {
                                                None
                                            };
                                            let group_label = summary.group_id.and_then(|gid| {
                                                groups_for_list
                                                    .iter()
                                                    .find(|g| g.id == gid)
                                                    .map(|g| g.name.as_str())
                                            });
                                            let weak_drag = list_weak.clone();
                                            let on_icon_drag_start: RowIconDragStartCb = Rc::new(
                                                move |row_ix, clip_id, is_top_pinned, pos, cx| {
                                                    let _ = weak_drag.update(cx, |panel, cx| {
                                                        if panel
                                                            .native_drag_in_flight
                                                            .load(Ordering::Acquire)
                                                        {
                                                            return;
                                                        }
                                                        panel.row_icon_drag =
                                                            Some(RowIconDragState {
                                                                item_id: clip_id,
                                                                source_row_index: row_ix,
                                                                is_top_pinned,
                                                                start_pos: pos,
                                                                active: false,
                                                                target_pinned_index: None,
                                                            });
                                                        cx.notify();
                                                    });
                                                },
                                            );
                                            let is_drag_source = active_row_drag
                                                .is_some_and(|d| d.item_id == summary.id);
                                            let is_pin_drop_target =
                                                active_row_drag.is_some_and(|d| {
                                                    d.active
                                                        && d.is_top_pinned
                                                        && summary.is_top_pinned()
                                                        && d.item_id != summary.id
                                                        && d.target_pinned_index.is_some_and(|t| {
                                                            let cur_pin_idx = rows_snapshot
                                                                .iter()
                                                                .take(ix)
                                                                .filter(|r| {
                                                                    matches!(r, RowEntry::Clip(s) if s.is_top_pinned())
                                                                })
                                                                .count();
                                                            cur_pin_idx == t
                                                        })
                                                });
                                            let actions = ClipRowActions {
                                                on_press: on_clip_press,
                                                on_activate: on_clip_activate,
                                                on_hover,
                                                on_context_menu,
                                                on_icon_drag_start,
                                            };
                                            render_clip_row(
                                                ClipRowProps {
                                                    ix,
                                                    summary,
                                                    thumb,
                                                    group_label,
                                                    search_query: &search_query_for_list,
                                                    mask_sensitive: mask_sensitive_for_list,
                                                    is_active,
                                                    is_pointer_hovered,
                                                    is_drag_source,
                                                    is_pin_drop_target,
                                                    slim_visual,
                                                    ui_scale,
                                                },
                                                &list_palette,
                                                actions,
                                            )
                                        }
                                        RowEntry::Vault(v_entry) => {
                                            let weak_del = list_weak.clone();
                                            render_vault_list_row(
                                                ix,
                                                v_entry,
                                                is_active,
                                                is_pointer_hovered,
                                                ui_scale,
                                                &list_palette,
                                                VaultRowActions {
                                                    on_activate,
                                                    on_hover,
                                                    on_context_menu,
                                                    on_quick_delete: Rc::new(move |id, cx| {
                                                        let _ = weak_del.update(cx, |panel, cx| {
                                                            let _ = panel
                                                                .runtime
                                                                .vault
                                                                .delete_entry(id);
                                                            panel.refresh_items(cx);
                                                        });
                                                    }),
                                                },
                                            )
                                        }
                                    }
                                })
                                .size_full()
                                .into_any_element()
                            }),
                    )
                    .when(show_right, |el| {
                        if let Some(layout) = drawer_layout {
                            el.child(
                                div()
                                    .w(px(layout.right_viewport_w))
                                    .flex_shrink_0()
                                    .h_full()
                                    .overflow_hidden()
                                    .when_some(right_pane, |d, pane| {
                                        d.child(
                                            div()
                                                .relative()
                                                .left(px(layout.right_slide_x))
                                                .w(px(layout.target_right_w))
                                                .h_full()
                                                .flex_shrink_0()
                                                .opacity(layout.right_opacity)
                                                .child(pane),
                                        )
                                    }),
                            )
                        } else {
                            el.child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .h_full()
                                    .overflow_hidden()
                                    .when_some(right_pane, |d, pane| d.child(pane)),
                            )
                        }
                    }),
            )
            // 4. Compact Status Footer
            .child(
                div()
                    .id("history-footer-drag")
                    .w_full()
                    .pt(px(2.0))
                    .pb(px(8.0))
                    .px(px(lerp_f32(12.0, 14.0, drawer_open)))
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(10.0))
                            .line_height(px(13.0))
                            .text_color(palette.text_muted)
                            .truncate()
                            .child(footer_hint),
                    )
                    .child(
                        div()
                            .id("footer-status-pill")
                            .when(is_paused, |el| el.cursor_pointer())
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .gap(px(5.0))
                            .on_mouse_down(MouseButton::Left, |_, _, _| {
                                reset_blind_drag_click_guard();
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if is_paused && !was_blind_drag_consumed() {
                                    let _ = this.runtime.toggle_pause();
                                    cx.notify();
                                }
                            }))
                            .child(div().size(px(6.0)).rounded(px(999.0)).bg(status_dot_color))
                            .child(
                                div()
                                    .text_size(px(10.0))
                                    .line_height(px(13.0))
                                    .text_color(palette.text_muted)
                                    .child(status_label),
                            ),
                    ),
            )
            .when_some(group_popover_overlay, |el, overlay| el.child(overlay))
            .when_some(context_overlay, |el, overlay| el.child(overlay))
    }
}

impl HistoryPanel {
    /// Renders the floating group filter popover anchored under the filter strip.
    fn render_group_popover_overlay(
        &self,
        slim_visual: bool,
        palette: &ThemePalette,
        cx: &mut Context<'_, Self>,
    ) -> Option<AnyElement> {
        if !self.group_popover_open || slim_visual || self.active_tab == FilterTab::Accounts {
            return None;
        }

        let dot_colors = [
            palette.accent_blue,
            palette.accent_purple,
            palette.accent_green,
            palette.accent_amber,
            palette.text_muted,
        ];

        let mut card = div()
            .id("group-popover-card")
            .occlude()
            .absolute()
            .right(px(28.0))
            .top(px(68.0))
            .w(px(172.0))
            .rounded(px(10.0))
            .bg(palette.bg_surface)
            .shadow(palette.window_shadows())
            .p(px(6.0))
            .flex()
            .flex_col()
            .gap(px(2.0))
            .child({
                let active = self.active_group.is_none();
                div()
                    .id("group-pop-all")
                    .cursor_pointer()
                    .w_full()
                    .rounded(px(7.0))
                    .bg(if active {
                        palette.accent_blue_soft
                    } else {
                        gpui_kit::transparent_black()
                    })
                    .hover(|s| if active { s } else { s.bg(palette.bg_hover) })
                    .px(px(8.0))
                    .py(px(5.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.active_group = None;
                        this.group_popover_open = false;
                        this.refresh_items(cx);
                    }))
                    .child(
                        div()
                            .text_size(px(11.0))
                            .line_height(px(14.0))
                            .font_weight(if active {
                                FontWeight::MEDIUM
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(if active {
                                palette.accent_blue
                            } else {
                                palette.text_primary
                            })
                            .child(t!("groups.all").to_string()),
                    )
            });

        let mut scroll_list = div()
            .id("group-popover-scroll")
            .max_h(px(208.0))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(2.0));

        for (idx, g) in self.groups.iter().enumerate() {
            let gid = g.id;
            let active = self.active_group == Some(gid);
            let dot_color = dot_colors[idx % dot_colors.len()];
            scroll_list = scroll_list.child(
                div()
                    .id(SharedString::from(format!("group-pop-{}", gid.0)))
                    .cursor_pointer()
                    .w_full()
                    .flex_shrink_0()
                    .rounded(px(7.0))
                    .bg(if active {
                        palette.accent_blue_soft
                    } else {
                        gpui_kit::transparent_black()
                    })
                    .hover(|s| if active { s } else { s.bg(palette.bg_hover) })
                    .px(px(8.0))
                    .py(px(5.0))
                    .flex()
                    .items_center()
                    .gap(px(7.0))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.active_group = Some(gid);
                        this.group_popover_open = false;
                        this.refresh_items(cx);
                    }))
                    .child(div().size(px(6.0)).rounded(px(999.0)).bg(dot_color))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(11.0))
                            .line_height(px(14.0))
                            .font_weight(if active {
                                FontWeight::MEDIUM
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(if active {
                                palette.accent_blue
                            } else {
                                palette.text_primary
                            })
                            .truncate()
                            .child(g.name.clone()),
                    ),
            );
        }

        if self.groups.is_empty() {
            scroll_list = scroll_list.child(
                div()
                    .px(px(8.0))
                    .py(px(4.0))
                    .text_size(px(10.0))
                    .text_color(palette.text_muted)
                    .child(t!("groups.empty").to_string()),
            );
        }

        card = card.child(scroll_list);

        card = card.child(
            div()
                .id("group-pop-new")
                .cursor_pointer()
                .mt(px(3.0))
                .w_full()
                .rounded(px(7.0))
                .bg(palette.bg_elevated)
                .hover(|s| s.bg(palette.bg_hover))
                .px(px(8.0))
                .py(px(5.0))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(10.0))
                .line_height(px(14.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette.accent_blue)
                .on_click(cx.listener(|this, _, window, cx| {
                    this.group_popover_open = false;
                    this.open_note_and_group_editor(false, window, cx);
                }))
                .child(t!("groups.new_btn").to_string()),
        );

        Some(
            div()
                .id("group-popover-backdrop")
                .occlude()
                .absolute()
                .inset_0()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.group_popover_open = false;
                        cx.notify();
                    }),
                )
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(|this, _, _, cx| {
                        this.group_popover_open = false;
                        cx.notify();
                    }),
                )
                .child(card)
                .into_any_element(),
        )
    }

    fn execute_context_menu_action(
        &mut self,
        action: ContextMenuAction,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.context_menu = None;
        match action {
            ContextMenuAction::ClipPaste { id, plain } => {
                let _ = self.runtime.execute_paste(id, plain, false);
                (self.on_request)(PanelRequest::AfterPaste);
            }
            ContextMenuAction::ClipCopyOnly(id) => {
                let _ = self.runtime.execute_paste(id, false, true);
                cx.notify();
            }
            ContextMenuAction::ClipPinToScreen(id) => {
                (self.on_request)(PanelRequest::PinToScreen(id));
                cx.notify();
            }
            ContextMenuAction::ClipToggleTopPin { id, is_top_pinned } => {
                self.toggle_top_pin_and_follow(id, is_top_pinned, cx);
            }
            ContextMenuAction::ClipMovePinned { id, direction } => {
                self.move_pinned_and_follow(id, direction, cx);
            }
            ContextMenuAction::ClipCopyOcr { id, text } => {
                let payload = ClipboardPayload::Text { plain: text };
                let _ = self.runtime.execute_paste_payload(id, payload, true);
                cx.notify();
            }
            ContextMenuAction::ClipToggleFavorite(id) => {
                let _ = self.runtime.service.toggle_pin(id);
                self.refresh_items(cx);
            }
            ContextMenuAction::ClipEditAlias => {
                self.begin_alias_edit(window, cx);
            }
            ContextMenuAction::ClipAssignGroup => {
                self.begin_group_edit(window, cx);
            }
            ContextMenuAction::ClipEditContent => {
                self.begin_content_edit(window, cx);
            }
            ContextMenuAction::ClipDelete(id) => {
                let _ = self.runtime.service.delete_item(id);
                self.refresh_items(cx);
            }
            ContextMenuAction::VaultAutofill { entry, action } => {
                self.runtime.execute_vault_autofill(entry, action);
                (self.on_request)(PanelRequest::AfterPaste);
            }
            ContextMenuAction::VaultEdit(entry) => {
                if self.is_slim {
                    self.toggle_compact(window, cx);
                }
                self.vault_ui.open_edit(&entry, window, cx);
                cx.notify();
            }
            ContextMenuAction::VaultDelete(id) => {
                let _ = self.runtime.vault.delete_entry(id);
                self.refresh_items(cx);
            }
        }
    }

    /// Renders a borderless elevated context menu on right-click whose rendered items, exact height,
    /// and bottom-edge upward flip coordinates all derive from a single `Vec<ContextMenuItem>` list.
    fn render_context_menu_overlay(
        &self,
        slim_visual: bool,
        palette: &ThemePalette,
        cx: &mut Context<'_, Self>,
    ) -> Option<AnyElement> {
        let menu_state = self.context_menu.as_ref()?;
        let row = self.rows.get(menu_state.row_index)?;
        let items = build_context_menu_items(row);
        if items.is_empty() {
            return None;
        }

        let cfg = self.runtime.snapshot_config();
        let win_w = if slim_visual {
            cfg.scaled_slim_width()
        } else {
            cfg.scaled_dual_width()
        };
        let win_h = cfg.effective_window_height();

        // Convert window-space click coordinates into the visual shell coordinate space
        // by subtracting the outer transparent shadow margin so the menu aligns under the cursor.
        let shadow_margin = crate::shell::WINDOW_SHADOW_MARGIN;
        let raw_x: f32 = f32::from(menu_state.position.x) - shadow_margin;
        let raw_y: f32 = f32::from(menu_state.position.y) - shadow_margin;
        let layout = compute_context_menu_layout(&items, raw_x, raw_y, win_w, win_h);

        let mut card = div()
            .id("context-menu-card")
            .occlude()
            .absolute()
            .left(px(layout.left))
            .top(px(layout.top))
            .w(px(layout.width))
            .rounded(px(9.0))
            .bg(palette.bg_surface)
            .shadow(palette.window_shadows())
            .p(px(CONTEXT_MENU_PAD_Y))
            .flex()
            .flex_col()
            .gap(px(CONTEXT_MENU_ITEM_GAP))
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            });

        for item in items {
            let fg = item.tone.resolve(palette);
            let action = item.action;
            card = card.child(ctx_menu_item(
                item.id,
                item.icon,
                &item.label,
                fg,
                palette,
                cx.listener(move |this, _, win, cx| {
                    this.execute_context_menu_action(action.clone(), win, cx);
                }),
            ));
        }

        Some(
            div()
                .id("context-menu-backdrop")
                .occlude()
                .absolute()
                .inset_0()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.context_menu = None;
                        cx.notify();
                    }),
                )
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(|this, _, _, cx| {
                        this.context_menu = None;
                        cx.notify();
                    }),
                )
                .child(card)
                .into_any_element(),
        )
    }

    fn build_right_pane(
        &self,
        vault_unlocked: bool,
        cfg: &clipboardx_model::AppConfig,
        cached_image: Option<Arc<Image>>,
        copied_badge: Option<&str>,
        palette: &ThemePalette,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        // Inline multi-line content editor for text/code clip items.
        if self.content_editing_id.is_some() {
            return self.render_content_editor_card(palette, cx);
        }

        // Unified note (alias) and group assignment card.
        if let Some(target_item_id) = self.alias_editing_id.or(self.group_editing_id) {
            return self.render_note_and_group_card(target_item_id, palette, cx);
        }

        let is_vault_context = self.active_tab == FilterTab::Accounts
            || self.vault_ui.editor_open
            || self.selected_vault.is_some();

        if is_vault_context {
            let weak_unlock = cx.weak_entity();
            let weak_trusted = cx.weak_entity();
            let weak_reset = cx.weak_entity();
            let weak_lock = cx.weak_entity();
            let weak_reveal = cx.weak_entity();
            let weak_submit = cx.weak_entity();
            let weak_edit = cx.weak_entity();
            let weak_del = cx.weak_entity();
            let weak_save = cx.weak_entity();
            let weak_cancel = cx.weak_entity();
            let weak_ed_sub = cx.weak_entity();
            let rt_autofill = Rc::clone(&self.runtime);
            let req_hide = Rc::clone(&self.on_request);

            let callbacks = VaultCallbacks {
                on_unlock_passphrase: Rc::new(move |window, cx| {
                    if was_blind_drag_consumed() {
                        return;
                    }
                    let _ = weak_unlock.update(cx, |p, cx| {
                        p.submit_vault_unlock_passphrase(window, cx);
                    });
                }),
                on_unlock_trusted: Rc::new(move |window, cx| {
                    if was_blind_drag_consumed() {
                        return;
                    }
                    let _ = weak_trusted.update(cx, |p, cx| {
                        p.runtime.update_config(|c| {
                            c.vault_unlock_policy = VaultUnlockPolicy::TrustedDeviceNoPrompt
                        });
                        match p
                            .runtime
                            .vault
                            .try_unlock_trusted(VaultUnlockPolicy::TrustedDeviceNoPrompt)
                        {
                            Ok(true) => {
                                p.vault_ui.unlock_error = None;
                                p.vault_ui.unlock_key_mismatch = false;
                                let sf = p.search_input.read(cx).focus_handle(cx);
                                window.focus(&sf, cx);
                                p.refresh_items(cx);
                            }
                            Ok(false) => {
                                p.vault_has_passphrase = p.runtime.vault.has_passphrase_envelope();
                                p.vault_ui.unlock_key_mismatch = !p.vault_has_passphrase;
                                p.vault_ui.unlock_error = Some(if p.vault_ui.unlock_key_mismatch {
                                    t!("vault.key_mismatch").to_string()
                                } else {
                                    t!("vault.unlock_hint").to_string()
                                });
                                cx.notify();
                            }
                            Err(err) => {
                                let msg = err.to_string();
                                tracing::warn!(error = %msg, "trusted vault unlock failed");
                                p.vault_ui.unlock_key_mismatch = true;
                                p.vault_ui.unlock_error =
                                    Some(t!("vault.key_mismatch").to_string());
                                cx.notify();
                            }
                        }
                    });
                }),
                on_reset_vault: Rc::new(move |window, cx| {
                    if was_blind_drag_consumed() {
                        return;
                    }
                    let _ = weak_reset.update(cx, |p, cx| {
                        if let Err(err) = p.runtime.vault.reset_vault() {
                            tracing::warn!(error = %err, "vault reset failed");
                            p.vault_ui.unlock_error = Some(err.to_string());
                            cx.notify();
                            return;
                        }
                        p.vault_ui.unlock_error = None;
                        p.vault_ui.unlock_key_mismatch = false;
                        p.vault_ui
                            .passphrase_input
                            .update(cx, |s, cx| s.set_value("", window, cx));
                        p.refresh_items(cx);
                    });
                }),
                on_lock: Rc::new(move |cx| {
                    if was_blind_drag_consumed() {
                        return;
                    }
                    let _ = weak_lock.update(cx, |p, cx| {
                        p.runtime.vault.lock();
                        p.refresh_items(cx);
                    });
                }),
                on_autofill: Rc::new(move |entry, action| {
                    if was_blind_drag_consumed() {
                        return;
                    }
                    rt_autofill.execute_vault_autofill(entry, action);
                    req_hide(PanelRequest::AfterPaste);
                }),
                on_toggle_reveal: Rc::new(move |cx| {
                    if was_blind_drag_consumed() {
                        return;
                    }
                    let _ = weak_reveal.update(cx, |p, cx| {
                        p.vault_ui.reveal_password = !p.vault_ui.reveal_password;
                        cx.notify();
                    });
                }),
                on_toggle_entry_submit: Rc::new(move |id: VaultEntryId, cx| {
                    if was_blind_drag_consumed() {
                        return;
                    }
                    let _ = weak_submit.update(cx, |p, cx| {
                        let _ = p.runtime.vault.toggle_auto_submit(id);
                        p.refresh_items(cx);
                    });
                }),
                on_edit_entry: Rc::new(move |entry, window, cx| {
                    if was_blind_drag_consumed() {
                        return;
                    }
                    let _ = weak_edit.update(cx, |p, cx| {
                        p.vault_ui.open_edit(&entry, window, cx);
                        cx.notify();
                    });
                }),
                on_delete_entry: Rc::new(move |id, cx| {
                    if was_blind_drag_consumed() {
                        return;
                    }
                    let _ = weak_del.update(cx, |p, cx| {
                        if p.vault_ui.confirm_delete_id == Some(id) {
                            p.vault_ui.confirm_delete_id = None;
                            p.vault_delete_confirm_task = None;
                            let _ = p.runtime.vault.delete_entry(id);
                            p.refresh_items(cx);
                        } else {
                            p.vault_ui.confirm_delete_id = Some(id);
                            cx.notify();
                            p.vault_delete_confirm_task = Some(cx.spawn(async move |this, cx| {
                                cx.background_executor().timer(Duration::from_secs(3)).await;
                                let _ = this.update(cx, |panel, cx| {
                                    if panel.vault_ui.confirm_delete_id == Some(id) {
                                        panel.vault_ui.confirm_delete_id = None;
                                        cx.notify();
                                    }
                                });
                            }));
                        }
                    });
                }),
                on_save_editor: Rc::new(move |window, cx| {
                    if was_blind_drag_consumed() {
                        return;
                    }
                    let _ = weak_save.update(cx, |p, cx| {
                        p.save_vault_editor(window, cx);
                    });
                }),
                on_cancel_editor: Rc::new(move |cx| {
                    if was_blind_drag_consumed() {
                        return;
                    }
                    let _ = weak_cancel.update(cx, |p, cx| {
                        p.vault_ui.editor_open = false;
                        cx.notify();
                    });
                }),
                on_toggle_editor_submit: Rc::new(move |cx| {
                    if was_blind_drag_consumed() {
                        return;
                    }
                    let _ = weak_ed_sub.update(cx, |p, cx| {
                        p.vault_ui.editor_auto_submit = !p.vault_ui.editor_auto_submit;
                        cx.notify();
                    });
                }),
                on_toggle_passphrase_mask: Rc::new({
                    let weak_pm = cx.weak_entity();
                    move |window, cx| {
                        if was_blind_drag_consumed() {
                            return;
                        }
                        let _ = weak_pm.update(cx, |p, cx| {
                            p.vault_ui.toggle_passphrase_mask(window, cx);
                            cx.notify();
                        });
                    }
                }),
                on_toggle_editor_pass_mask: Rc::new({
                    let weak_em = cx.weak_entity();
                    move |window, cx| {
                        if was_blind_drag_consumed() {
                            return;
                        }
                        let _ = weak_em.update(cx, |p, cx| {
                            p.vault_ui.toggle_editor_pass_mask(window, cx);
                            cx.notify();
                        });
                    }
                }),
                on_generate_password: Rc::new({
                    let weak_gen = cx.weak_entity();
                    move |window, cx| {
                        if was_blind_drag_consumed() {
                            return;
                        }
                        let _ = weak_gen.update(cx, |p, cx| {
                            p.vault_ui.fill_generated_password(window, cx);
                            cx.notify();
                        });
                    }
                }),
            };

            let editor_password_snapshot = self.vault_ui.pass_input.read(cx).value().to_string();
            return render_vault_right_pane(
                VaultPaneProps {
                    vault_unlocked,
                    vault_initialized: self.vault_initialized,
                    has_passphrase: self.vault_has_passphrase,
                    policy: cfg.vault_unlock_policy,
                    selected_entry: self.selected_vault.as_ref(),
                    editor_password_value: &editor_password_snapshot,
                },
                &self.vault_ui,
                palette,
                &callbacks,
            );
        }

        let runtime_copy = Rc::clone(&self.runtime);
        let on_req_copy = Rc::clone(&self.on_request);
        let runtime_snippet = Rc::clone(&self.runtime);
        let snippet_item_id = self.selected_item.as_ref().map(|item| item.summary.id);
        let runtime_ocr = Rc::clone(&self.runtime);
        let runtime_pin = Rc::clone(&self.runtime);
        let runtime_del = Rc::clone(&self.runtime);
        let weak_snippet = cx.weak_entity();
        let weak_save_img = cx.weak_entity();
        let weak_alias = cx.weak_entity();
        let weak_group = cx.weak_entity();
        let weak_scale = cx.weak_entity();

        let group_name = self.selected_item.as_ref().and_then(|item| {
            item.summary.group_id.and_then(|gid| {
                self.groups
                    .iter()
                    .find(|g| g.id == gid)
                    .map(|g| g.name.as_str())
            })
        });

        let callbacks = PreviewCallbacks {
            on_copy: Rc::new(move |id, plain| {
                if was_blind_drag_consumed() {
                    return;
                }
                if let Err(err) = runtime_copy.execute_paste(id, plain, false) {
                    tracing::warn!(error = %err, "preview paste action failed");
                }
                (on_req_copy)(PanelRequest::AfterPaste);
            }),
            on_copy_snippet: Rc::new(move |key, text, cx| {
                if was_blind_drag_consumed() {
                    return;
                }
                let Some(id) = snippet_item_id else {
                    return;
                };
                let payload = ClipboardPayload::Text { plain: text };
                if let Err(err) = runtime_snippet.execute_paste_payload(id, payload, true) {
                    tracing::warn!(error = %err, "preview snippet copy failed");
                    return;
                }
                let _ = weak_snippet.update(cx, |panel, cx| {
                    panel.record_copied_feedback(key.to_string(), cx);
                });
            }),
            on_open_url: Rc::new(|url| {
                if was_blind_drag_consumed() {
                    return;
                }
                if let Err(err) = open_external_url(&url) {
                    tracing::warn!(error = %err, "open external URL failed");
                }
            }),
            on_reveal_file: Rc::new(|path| {
                if was_blind_drag_consumed() {
                    return;
                }
                if let Err(err) = reveal_file_in_os(&path) {
                    tracing::warn!(error = %err, "reveal file in OS failed");
                }
            }),
            on_save_image: Rc::new(move |id, cx| {
                if was_blind_drag_consumed() {
                    return;
                }
                let _ = weak_save_img.update(cx, |panel, cx| {
                    panel.save_image_to_disk(id, cx);
                });
            }),
            on_toggle_image_scale: Rc::new(move |cx| {
                if was_blind_drag_consumed() {
                    return;
                }
                let _ = weak_scale.update(cx, |p, cx| {
                    p.image_actual_size = !p.image_actual_size;
                    cx.notify();
                });
            }),
            on_run_ocr: Rc::new(move |id| {
                if was_blind_drag_consumed() {
                    return;
                }
                runtime_ocr.trigger_ocr_now(id);
            }),
            on_toggle_pin: Rc::new(move |id| {
                if was_blind_drag_consumed() {
                    return;
                }
                let _ = runtime_pin.service.toggle_pin(id);
                runtime_pin.notify_ui(crate::state::UiEvent::HistoryUpdated);
            }),
            on_pin_to_screen: Rc::new({
                let on_req_pin_screen = Rc::clone(&self.on_request);
                move |id| {
                    if was_blind_drag_consumed() {
                        return;
                    }
                    (on_req_pin_screen)(PanelRequest::PinToScreen(id));
                }
            }),
            on_edit_alias: Rc::new(move |window, cx| {
                if was_blind_drag_consumed() {
                    return;
                }
                let _ = weak_alias.update(cx, |p, cx| {
                    p.begin_alias_edit(window, cx);
                });
            }),
            on_edit_group: Rc::new(move |window, cx| {
                if was_blind_drag_consumed() {
                    return;
                }
                let _ = weak_group.update(cx, |p, cx| {
                    p.begin_group_edit(window, cx);
                });
            }),
            on_edit_content: Rc::new({
                let weak_content = cx.weak_entity();
                move |window, cx| {
                    if was_blind_drag_consumed() {
                        return;
                    }
                    let _ = weak_content.update(cx, |p, cx| {
                        p.begin_content_edit(window, cx);
                    });
                }
            }),
            on_delete: Rc::new(move |id| {
                if was_blind_drag_consumed() {
                    return;
                }
                let _ = runtime_del.service.delete_item(id);
                runtime_del.notify_ui(crate::state::UiEvent::HistoryUpdated);
            }),
            on_toggle_reveal_sensitive: Rc::new({
                let weak_rev = cx.weak_entity();
                move |cx| {
                    if was_blind_drag_consumed() {
                        return;
                    }
                    let _ = weak_rev.update(cx, |panel, cx| {
                        if let Some(id) = panel.selected_item.as_ref().map(|it| it.summary.id) {
                            if panel.revealed_sensitive_id == Some(id) {
                                panel.revealed_sensitive_id = None;
                            } else {
                                panel.revealed_sensitive_id = Some(id);
                            }
                            cx.notify();
                        }
                    });
                }
            }),
        };

        let active_ocr_tag = self.runtime.active_ocr_short_name();
        let ocr_running = self
            .selected_item
            .as_ref()
            .is_some_and(|it| self.runtime.is_ocr_running(it.summary.id));

        let selected_snippet = selected_textarea_snippet(&self.preview_textarea, cx);
        let reveal_sensitive = self
            .selected_item
            .as_ref()
            .is_some_and(|it| self.revealed_sensitive_id == Some(it.summary.id));
        render_preview_card(
            PreviewRenderProps {
                item: self.selected_item.as_ref(),
                prepared: self.prepared_preview.as_ref(),
                has_items: !self.rows.is_empty(),
                image_preview: cached_image,
                image_actual_size: self.image_actual_size,
                group_name,
                copied_badge,
                native_ocr_tag: &active_ocr_tag,
                ocr_running,
                search_query: &self.search_query,
                ui_scale: cfg.ui_scale_factor(),
                selectable_textarea: Some(&self.preview_textarea),
                selected_snippet,
                mask_sensitive: cfg.mask_sensitive_preview,
                reveal_sensitive,
            },
            palette,
            &callbacks,
        )
    }

    /// Renders the unified note (alias) and group management card in the right pane.
    fn render_note_and_group_card(
        &self,
        target_item_id: ClipItemId,
        palette: &ThemePalette,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let current_gid = self
            .selected_item
            .as_ref()
            .and_then(|it| it.summary.group_id);
        let (ctx_tag, ctx_bg, ctx_fg, ctx_preview) = self
            .selected_item
            .as_ref()
            .map(|it| {
                let (tag, bg, fg) = match it.summary.kind {
                    ClipKind::Image => ("IMG", palette.accent_purple_soft, palette.accent_purple),
                    ClipKind::Files => ("FILE", palette.bg_elevated, palette.text_secondary),
                    ClipKind::Text | ClipKind::RichText => match it.summary.subtype {
                        SmartSubtype::Json => {
                            ("JSON", palette.accent_green_soft, palette.accent_green)
                        }
                        SmartSubtype::Code => {
                            ("CODE", palette.accent_purple_soft, palette.accent_purple)
                        }
                        SmartSubtype::Url => ("URL", palette.accent_blue_soft, palette.accent_blue),
                        SmartSubtype::Jwt => {
                            ("JWT", palette.accent_amber_soft, palette.accent_amber)
                        }
                        SmartSubtype::Color => {
                            ("CLR", palette.accent_blue_soft, palette.accent_blue)
                        }
                        _ => ("TXT", palette.bg_elevated, palette.text_secondary),
                    },
                };
                (tag, bg, fg, it.summary.preview_text.clone())
            })
            .unwrap_or((
                "TXT",
                palette.bg_elevated,
                palette.text_secondary,
                String::new(),
            ));

        let alias_len = self.alias_input.read(cx).value().chars().count();
        let group_count = self.groups.len();

        let mut group_chips = div().w_full().flex().flex_wrap().gap(px(6.0)).child({
            let active = current_gid.is_none();
            div()
                .id("group-chip-none")
                .cursor_pointer()
                .px(px(10.0))
                .py(px(4.0))
                .rounded(px(7.0))
                .bg(if active {
                    palette.accent_blue_soft
                } else {
                    palette.bg_elevated
                })
                .hover(|s| if active { s } else { s.bg(palette.bg_hover) })
                .text_size(px(11.0))
                .line_height(px(14.0))
                .font_weight(if active {
                    FontWeight::MEDIUM
                } else {
                    FontWeight::NORMAL
                })
                .text_color(if active {
                    palette.accent_blue
                } else {
                    palette.text_secondary
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    if !was_blind_drag_consumed() {
                        this.assign_item_group(target_item_id, None, cx);
                    }
                }))
                .child(t!("groups.ungrouped").to_string())
        });

        for g in &self.groups {
            let gid = g.id;
            let active = current_gid == Some(gid);
            group_chips = group_chips.child(
                div()
                    .id(SharedString::from(format!("group-chip-{}", gid.0)))
                    .cursor_pointer()
                    .px(px(10.0))
                    .py(px(4.0))
                    .rounded(px(7.0))
                    .bg(if active {
                        palette.accent_blue_soft
                    } else {
                        palette.bg_elevated
                    })
                    .hover(|s| if active { s } else { s.bg(palette.bg_hover) })
                    .flex()
                    .items_center()
                    .gap(px(5.0))
                    .text_size(px(11.0))
                    .line_height(px(14.0))
                    .font_weight(if active {
                        FontWeight::MEDIUM
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(if active {
                        palette.accent_blue
                    } else {
                        palette.text_primary
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !was_blind_drag_consumed() {
                            this.assign_item_group(target_item_id, Some(gid), cx);
                        }
                    }))
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.delete_custom_group(gid, cx);
                        }),
                    )
                    .when(active, |el| {
                        el.child(
                            div()
                                .size(px(6.0))
                                .rounded(px(999.0))
                                .bg(palette.accent_blue),
                        )
                    })
                    .child(g.name.clone()),
            );
        }

        div()
            .size_full()
            .rounded(px(12.0))
            .bg(palette.bg_surface)
            .pt(px(14.0))
            .px(px(16.0))
            .pb(px(12.0))
            .flex()
            .flex_col()
            .gap(px(9.0))
            .overflow_hidden()
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .size(px(7.0))
                                    .rounded(px(999.0))
                                    .bg(palette.accent_blue),
                            )
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .line_height(px(17.0))
                                    .font_weight(ui_weight_bold())
                                    .text_color(palette.text_primary)
                                    .child("备注与分组"),
                            ),
                    )
                    .child(
                        div()
                            .id("note-group-esc-btn")
                            .cursor_pointer()
                            .text_size(px(10.0))
                            .line_height(px(13.0))
                            .text_color(palette.text_muted)
                            .hover(|s| s.text_color(palette.text_primary))
                            .on_click(cx.listener(|this, _, win, cx| {
                                if !was_blind_drag_consumed() {
                                    this.close_note_and_group_editor(win, cx);
                                }
                            }))
                            .child("Esc 返回预览"),
                    ),
            )
            // Target clip context preview strip
            .child(
                div()
                    .w_full()
                    .rounded(px(8.0))
                    .bg(palette.bg_code)
                    .px(px(10.0))
                    .py(px(6.0))
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex_shrink_0()
                            .px(px(6.0))
                            .py(px(2.0))
                            .rounded(px(4.0))
                            .bg(ctx_bg)
                            .font_family(crate::theme::mono_font_family())
                            .text_size(px(9.0))
                            .line_height(px(12.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(ctx_fg)
                            .child(ctx_tag),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(10.0))
                            .line_height(px(14.0))
                            .text_color(palette.text_secondary)
                            .truncate()
                            .child(ctx_preview),
                    ),
            )
            // Section 1: Alias input
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(5.0))
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(10.0))
                                    .line_height(px(13.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.text_secondary)
                                    .child("自定义备注 / 别名（优先显示于列表首行）"),
                            )
                            .child(
                                div()
                                    .id("alias-clear-btn")
                                    .cursor_pointer()
                                    .text_size(px(10.0))
                                    .line_height(px(13.0))
                                    .text_color(palette.text_muted)
                                    .hover(|s| s.text_color(palette.text_primary))
                                    .on_click(cx.listener(|this, _, win, cx| {
                                        this.alias_input
                                            .update(cx, |s, cx| s.set_value("", win, cx));
                                        cx.notify();
                                    }))
                                    .child("清空"),
                            ),
                    )
                    .child(
                        div()
                            .w_full()
                            .h(px(32.0))
                            .rounded(px(8.0))
                            .bg(palette.bg_code)
                            .px(px(10.0))
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                div().flex_1().min_w_0().child(input_shield(
                                    "alias-input-shield",
                                    Input::new(&self.alias_input)
                                        .appearance(false)
                                        .bordered(false)
                                        .focus_bordered(false)
                                        .into_any_element(),
                                )),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .font_family(crate::theme::mono_font_family())
                                    .text_size(px(9.0))
                                    .text_color(palette.text_muted)
                                    .child(format!("{alias_len}/40")),
                            ),
                    ),
            )
            // Section 2: Group chips + inline create
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .overflow_hidden()
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(10.0))
                                    .line_height(px(13.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.text_secondary)
                                    .child("所属分组（单击切换，右键删除）"),
                            )
                            .child(
                                div()
                                    .text_size(px(10.0))
                                    .line_height(px(13.0))
                                    .text_color(palette.text_muted)
                                    .child(format!("{group_count} 个分组")),
                            ),
                    )
                    .child(
                        div()
                            .id("group-chips-scroll")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .child(group_chips),
                    )
                    .child(
                        div()
                            .w_full()
                            .h(px(30.0))
                            .rounded(px(8.0))
                            .bg(palette.bg_code)
                            .pl(px(10.0))
                            .pr(px(5.0))
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                div().flex_1().min_w_0().child(input_shield(
                                    "group-input-shield",
                                    Input::new(&self.group_input)
                                        .appearance(false)
                                        .bordered(false)
                                        .focus_bordered(false)
                                        .into_any_element(),
                                )),
                            )
                            .child(
                                div()
                                    .id("group-create-btn")
                                    .cursor_pointer()
                                    .flex_shrink_0()
                                    .px(px(8.0))
                                    .py(px(3.0))
                                    .rounded(px(5.0))
                                    .bg(palette.bg_elevated)
                                    .hover(|s| s.bg(palette.bg_hover))
                                    .text_size(px(10.0))
                                    .line_height(px(13.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.text_secondary)
                                    .on_click(cx.listener(|this, _, win, cx| {
                                        if !was_blind_drag_consumed() {
                                            this.commit_group_create(win, cx);
                                        }
                                    }))
                                    .child("+ 新建"),
                            ),
                    ),
            )
            // Footer actions
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(10.0))
                            .line_height(px(13.0))
                            .text_color(palette.text_muted)
                            .child("右键分组标签可删除分组"),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .id("alias-cancel-btn")
                                    .cursor_pointer()
                                    .px(px(11.0))
                                    .py(px(5.0))
                                    .rounded(px(7.0))
                                    .bg(palette.bg_elevated)
                                    .hover(|s| s.bg(palette.bg_hover))
                                    .text_size(px(11.0))
                                    .line_height(px(15.0))
                                    .text_color(palette.text_secondary)
                                    .on_click(cx.listener(|this, _, win, cx| {
                                        if !was_blind_drag_consumed() {
                                            this.close_note_and_group_editor(win, cx);
                                        }
                                    }))
                                    .child(t!("vault.cancel_btn").to_string()),
                            )
                            .child(
                                div()
                                    .id("alias-save-btn")
                                    .cursor_pointer()
                                    .px(px(13.0))
                                    .py(px(5.0))
                                    .rounded(px(7.0))
                                    .bg(palette.accent_blue)
                                    .text_size(px(11.0))
                                    .line_height(px(15.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.accent_on_primary)
                                    .on_click(cx.listener(|this, _, win, cx| {
                                        if !was_blind_drag_consumed() {
                                            this.commit_alias_edit(win, cx);
                                        }
                                    }))
                                    .child("保存更改"),
                            ),
                    ),
            )
            .into_any_element()
    }

    /// Renders the inline multi-line text/code content editor in the right pane.
    fn render_content_editor_card(
        &self,
        palette: &ThemePalette,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let current_val = self.content_input.read(cx).value();
        let line_count = current_val.lines().count().max(1);
        let char_count = current_val.chars().count();
        let (kind_badge, badge_bg, badge_fg) = self
            .selected_item
            .as_ref()
            .map(|it| match it.summary.subtype {
                SmartSubtype::Json => ("JSON", palette.accent_green_soft, palette.accent_green),
                SmartSubtype::Code => ("CODE", palette.accent_purple_soft, palette.accent_purple),
                SmartSubtype::Url => ("URL", palette.accent_blue_soft, palette.accent_blue),
                _ => ("TEXT", palette.bg_elevated, palette.text_secondary),
            })
            .unwrap_or(("TEXT", palette.bg_elevated, palette.text_secondary));

        div()
            .size_full()
            .rounded(px(12.0))
            .bg(palette.bg_surface)
            .pt(px(14.0))
            .px(px(16.0))
            .pb(px(12.0))
            .flex()
            .flex_col()
            .gap(px(9.0))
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
                            .child(
                                div()
                                    .size(px(7.0))
                                    .rounded(px(999.0))
                                    .bg(palette.accent_green),
                            )
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .line_height(px(17.0))
                                    .font_weight(ui_weight_bold())
                                    .text_color(palette.text_primary)
                                    .child(t!("editor.title").to_string()),
                            )
                            .child(
                                div()
                                    .px(px(6.0))
                                    .py(px(2.0))
                                    .rounded(px(4.0))
                                    .bg(badge_bg)
                                    .font_family(crate::theme::mono_font_family())
                                    .text_size(px(9.0))
                                    .line_height(px(12.0))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(badge_fg)
                                    .child(kind_badge),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(5.0))
                            .child(
                                div()
                                    .id("content-edit-format-btn")
                                    .cursor_pointer()
                                    .px(px(7.0))
                                    .py(px(2.0))
                                    .rounded(px(5.0))
                                    .bg(palette.bg_elevated)
                                    .hover(|s| s.bg(palette.bg_hover))
                                    .text_size(px(9.0))
                                    .line_height(px(12.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.text_secondary)
                                    .on_click(cx.listener(|this, _, win, cx| {
                                        if !was_blind_drag_consumed() {
                                            this.format_content_editor(win, cx);
                                        }
                                    }))
                                    .child(t!("editor.format").to_string()),
                            )
                            .child(
                                div()
                                    .id("content-edit-trim-btn")
                                    .cursor_pointer()
                                    .px(px(7.0))
                                    .py(px(2.0))
                                    .rounded(px(5.0))
                                    .bg(palette.bg_elevated)
                                    .hover(|s| s.bg(palette.bg_hover))
                                    .text_size(px(9.0))
                                    .line_height(px(12.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.text_secondary)
                                    .on_click(cx.listener(|this, _, win, cx| {
                                        if !was_blind_drag_consumed() {
                                            this.trim_content_editor(win, cx);
                                        }
                                    }))
                                    .child(t!("editor.trim").to_string()),
                            ),
                    ),
            )
            // Sunken multi-line editor well with top accent focus strip
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .rounded(px(10.0))
                    .bg(palette.bg_code)
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .child(div().w_full().h(px(2.0)).bg(palette.accent_blue))
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .px(px(10.0))
                            .py(px(8.0))
                            .font_family(crate::theme::mono_font_family())
                            .text_size(px(11.0))
                            .child(input_shield(
                                "content-editor-shield",
                                Textarea::new(&self.content_input)
                                    .appearance(false)
                                    .bordered(false)
                                    .h_full()
                                    .into_any_element(),
                            )),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .px(px(2.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(10.0))
                            .line_height(px(13.0))
                            .text_color(palette.accent_blue)
                            .child(
                                t!("editor.status", lines = line_count, chars = char_count)
                                    .to_string(),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(10.0))
                            .line_height(px(13.0))
                            .text_color(palette.text_muted)
                            .child(t!("editor.shortcut_hint").to_string()),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(5.0))
                            .child(
                                div()
                                    .id("content-edit-cancel")
                                    .cursor_pointer()
                                    .px(px(10.0))
                                    .py(px(5.0))
                                    .rounded(px(7.0))
                                    .bg(palette.bg_elevated)
                                    .hover(|s| s.bg(palette.bg_hover))
                                    .text_size(px(11.0))
                                    .line_height(px(15.0))
                                    .text_color(palette.text_secondary)
                                    .on_click(cx.listener(|this, _, win, cx| {
                                        if !was_blind_drag_consumed() {
                                            this.close_content_editor(win, cx);
                                        }
                                    }))
                                    .child(t!("vault.cancel_btn").to_string()),
                            )
                            .child(
                                div()
                                    .id("content-edit-save-new")
                                    .cursor_pointer()
                                    .px(px(10.0))
                                    .py(px(5.0))
                                    .rounded(px(7.0))
                                    .bg(palette.bg_elevated)
                                    .hover(|s| s.bg(palette.bg_hover))
                                    .text_size(px(11.0))
                                    .line_height(px(15.0))
                                    .text_color(palette.text_secondary)
                                    .on_click(cx.listener(|this, _, win, cx| {
                                        if !was_blind_drag_consumed() {
                                            this.save_content_edit(true, false, win, cx);
                                        }
                                    }))
                                    .child(t!("preview.save_as_new").to_string()),
                            ),
                    )
                    .child(
                        div()
                            .id("content-edit-save-paste")
                            .cursor_pointer()
                            .px(px(13.0))
                            .py(px(5.0))
                            .rounded(px(7.0))
                            .bg(palette.accent_blue)
                            .text_size(px(11.0))
                            .line_height(px(15.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette.accent_on_primary)
                            .on_click(cx.listener(|this, _, win, cx| {
                                if !was_blind_drag_consumed() {
                                    this.save_content_edit(false, true, win, cx);
                                }
                            }))
                            .child(t!("preview.save_and_paste").to_string()),
                    ),
            )
            .into_any_element()
    }
}

type ClipItemCb = Rc<dyn Fn(ClipItemId, &mut App)>;
type RowIconDragStartCb = Rc<dyn Fn(usize, ClipItemId, bool, Point<Pixels>, &mut App)>;

fn should_activate_pressed_clip(pressed: Option<ClipItemId>, released: ClipItemId) -> bool {
    pressed == Some(released)
}

fn display_preview_for_summary(summary: &ClipSummary, mask_sensitive: bool) -> String {
    let alias_trimmed = summary.alias.trim();
    if !alias_trimmed.is_empty() {
        return alias_trimmed.to_owned();
    }
    if mask_sensitive && !summary.meta_json.is_empty() {
        let meta: serde_json::Value = serde_json::from_str(&summary.meta_json).unwrap_or_default();
        if meta["is_sensitive"].as_bool() == Some(true)
            && let Some(masked) = meta["masked_preview"].as_str()
            && !masked.is_empty()
        {
            return masked.to_owned();
        }
    }
    summary.preview_text.clone()
}

struct ClipRowActions {
    on_press: ClipItemCb,
    on_activate: ClipItemCb,
    on_hover: RowHoverCb,
    on_context_menu: RowContextMenuCb,
    on_icon_drag_start: RowIconDragStartCb,
}

/// Renders a `44px` history list row:
/// aligned `22x22` left slot (color dot / micro-thumb / monochrome hairline icon) that also acts
/// as the drag handle for pinned-order sorting & native OS drag-out,
/// unified single `bg_hover` highlight resting on the last hovered row,
/// crisp title + subtle source line, and quiet right-aligned timestamp (or `Paste` in slim mode).
struct ClipRowProps<'a> {
    ix: usize,
    summary: &'a ClipSummary,
    thumb: Option<Arc<Image>>,
    group_label: Option<&'a str>,
    search_query: &'a str,
    mask_sensitive: bool,
    is_active: bool,
    is_pointer_hovered: bool,
    is_drag_source: bool,
    is_pin_drop_target: bool,
    slim_visual: bool,
    ui_scale: f32,
}

/// Renders a single clipboard history row inside the virtualized list.
fn render_clip_row(
    props: ClipRowProps<'_>,
    palette: &ThemePalette,
    actions: ClipRowActions,
) -> AnyElement {
    let ClipRowProps {
        ix,
        summary,
        thumb,
        group_label,
        search_query,
        mask_sensitive,
        is_active,
        is_pointer_hovered,
        is_drag_source,
        is_pin_drop_target,
        slim_visual,
        ui_scale,
    } = props;
    let row_stride =
        (LayoutSpec::LIST_ROW_HEIGHT * ui_scale).round() + (4.0 * ui_scale).round().max(3.0);
    let row_bg = if is_active {
        palette.bg_selected
    } else if is_pointer_hovered {
        palette.bg_hover
    } else {
        gpui_kit::transparent_black()
    };

    let alias_trimmed = summary.alias.trim();
    let has_alias = !alias_trimmed.is_empty();
    let is_color = summary.subtype == SmartSubtype::Color;
    let is_mono_title = !has_alias
        && (is_color
            || matches!(
                summary.subtype,
                SmartSubtype::Code | SmartSubtype::Json | SmartSubtype::Jwt
            ));
    let source = summary.source_app_name.as_deref().unwrap_or("System");
    let rel_time = format_relative_time(summary.updated_at_ms);

    let subtitle = if let Some(snippet) = summary.match_snippet.as_deref() {
        format!("{source} · {snippet}")
    } else if let Some(gname) = group_label {
        format!("{source} · {gname}")
    } else if !summary.ocr_text.trim().is_empty() {
        format!("{source} · {}", t!("preview.ocr_done_tag"))
    } else {
        source.to_owned()
    };
    let display_title = display_preview_for_summary(summary, mask_sensitive);
    let title_highlights = build_query_highlights(&display_title, search_query, palette);
    let subtitle_highlights = if summary.match_snippet.is_some() {
        build_query_highlights(&subtitle, search_query, palette)
    } else {
        Vec::new()
    };

    let show_paste_action = is_active && slim_visual;
    let right_tag = if show_paste_action {
        t!("footer.paste").to_string()
    } else {
        rel_time
    };

    let left_icon_inner: AnyElement = if is_color {
        let swatch = extract_color_swatch_hsla(&summary.preview_text, &summary.meta_json)
            .unwrap_or(palette.accent_blue);
        div()
            .size(px(22.0))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .child(div().size(px(16.0)).rounded(px(5.0)).bg(swatch))
            .into_any_element()
    } else if summary.kind == ClipKind::Image {
        div()
            .size(px(22.0))
            .rounded(px(5.0))
            .bg(palette.bg_elevated)
            .overflow_hidden()
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .child(if let Some(decoded) = thumb {
                img(ImageSource::Image(decoded))
                    .size_full()
                    .object_fit(ObjectFit::Cover)
                    .into_any_element()
            } else {
                kit_icon(IconName::Image, 12.0, palette.text_muted)
            })
            .into_any_element()
    } else {
        let ic = match summary.kind {
            ClipKind::Files => AppIcon::File,
            _ => match summary.subtype {
                SmartSubtype::Code | SmartSubtype::Json | SmartSubtype::Jwt => AppIcon::Code,
                SmartSubtype::Url => AppIcon::Link,
                _ => AppIcon::Text,
            },
        };
        let fg = if is_active {
            palette.text_primary
        } else {
            palette.text_muted
        };
        div()
            .size(px(22.0))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .child(app_icon(ic, 14.0, fg))
            .into_any_element()
    };

    let id = summary.id;
    let is_pinned = summary.is_pinned;
    let is_top_pinned = summary.is_top_pinned();
    let on_icon_drag = Rc::clone(&actions.on_icon_drag_start);
    let left_visual: AnyElement = if is_top_pinned && (is_pointer_hovered || is_drag_source) {
        let dot_color = palette.accent_blue;
        let grip_bg = if is_drag_source {
            palette.accent_blue_soft
        } else {
            palette.bg_elevated
        };
        let dot = move || div().size(px(2.4)).rounded(px(999.0)).bg(dot_color);
        div()
            .size(px(22.0))
            .rounded(px(6.0))
            .bg(grip_bg)
            .flex_shrink_0()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(2.2))
            .child(div().flex().gap(px(2.6)).child(dot()).child(dot()))
            .child(div().flex().gap(px(2.6)).child(dot()).child(dot()))
            .child(div().flex().gap(px(2.6)).child(dot()).child(dot()))
            .into_any_element()
    } else {
        left_icon_inner
    };
    let left_slot = div()
        .id(SharedString::from(format!("clip-row-drag-{}", id.0)))
        .size(px(22.0))
        .rounded(px(6.0))
        .hover(|s| s.bg(palette.bg_hover))
        .flex_shrink_0()
        .cursor_grab()
        .on_mouse_down(MouseButton::Left, move |ev, _, cx| {
            cx.stop_propagation();
            on_icon_drag(ix, id, is_top_pinned, ev.position, cx);
        })
        .child(left_visual);

    let title_div = div()
        .flex_1()
        .min_w_0()
        .when(is_mono_title, |el| {
            el.font_family(crate::theme::mono_font_family())
        })
        .text_size(px(spx(ui_scale, 12.0)))
        .line_height(px(spx(ui_scale, 15.5)))
        .font_weight(if is_active {
            FontWeight::MEDIUM
        } else {
            FontWeight::NORMAL
        })
        .text_color(palette.text_primary)
        .truncate()
        .child(if title_highlights.is_empty() {
            StyledText::new(display_title).into_any_element()
        } else {
            StyledText::new(display_title)
                .with_highlights(title_highlights)
                .into_any_element()
        });

    let subtitle_div = div()
        .text_size(px(spx(ui_scale, 10.0)))
        .line_height(px(spx(ui_scale, 13.0)))
        .text_color(palette.text_muted)
        .truncate()
        .child(if subtitle_highlights.is_empty() {
            StyledText::new(subtitle).into_any_element()
        } else {
            StyledText::new(subtitle)
                .with_highlights(subtitle_highlights)
                .into_any_element()
        });

    let on_press = Rc::clone(&actions.on_press);
    let on_activate = Rc::clone(&actions.on_activate);
    let on_hover = Rc::clone(&actions.on_hover);
    let on_ctx = Rc::clone(&actions.on_context_menu);

    div()
        .id(SharedString::from(format!("clip-row-{}", id.0)))
        .w_full()
        .h(px(row_stride))
        .pb(px(2.0))
        .on_hover(move |hovered, _, cx| {
            if !is_blind_dragging() {
                on_hover(ix, *hovered, cx);
            }
        })
        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
            reset_blind_drag_click_guard();
            on_press(id, cx);
        })
        .on_mouse_up(MouseButton::Left, move |_, _, cx| {
            if !is_blind_dragging() && !was_blind_drag_consumed() {
                on_activate(id, cx);
            }
        })
        .on_mouse_down(MouseButton::Right, move |ev, _, cx| {
            cx.stop_propagation();
            on_ctx(ix, ev.position, cx);
        })
        .child(
            div()
                .relative()
                .size_full()
                .rounded(px(9.0))
                .bg(row_bg)
                .when(is_drag_source, |el| el.opacity(0.55))
                .px(px(10.0))
                .py(px(6.0))
                .cursor_pointer()
                .flex()
                .items_center()
                .gap(px(10.0))
                .when(is_pin_drop_target, |el| {
                    el.child(
                        div()
                            .absolute()
                            .top(px(0.0))
                            .left(px(8.0))
                            .right(px(8.0))
                            .h(px(2.0))
                            .rounded(px(99.0))
                            .bg(palette.accent_blue),
                    )
                })
                .child(left_slot)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .justify_center()
                        .gap(px(2.0))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(4.0))
                                .min_w_0()
                                .when(is_top_pinned, |el| {
                                    el.child(kit_icon(IconName::Pin, 9.5, palette.accent_blue))
                                })
                                .when(is_pinned, |el| {
                                    el.child(kit_icon(
                                        IconName::StarFill,
                                        9.5,
                                        palette.accent_amber,
                                    ))
                                })
                                .child(title_div),
                        )
                        .child(subtitle_div),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .gap(px(5.0))
                        .child(
                            div()
                                .text_size(px(10.0))
                                .line_height(px(13.0))
                                .font_weight(if show_paste_action {
                                    FontWeight::MEDIUM
                                } else {
                                    FontWeight::NORMAL
                                })
                                .text_color(if show_paste_action {
                                    palette.accent_blue
                                } else {
                                    palette.text_muted
                                })
                                .child(right_tag),
                        )
                        .when(!show_paste_action && ix < 9, |el| {
                            el.child(
                                div()
                                    .px(px(3.5))
                                    .py(px(1.0))
                                    .rounded(px(4.0))
                                    .bg(palette.bg_elevated)
                                    .font_family(mono_font_family())
                                    .text_size(px(8.5))
                                    .line_height(px(11.0))
                                    .text_color(palette.text_muted)
                                    .child(format!("^{}", ix + 1)),
                            )
                        }),
                ),
        )
        .into_any_element()
}

fn pin_window_topbar_btn(
    id: &'static str,
    pinned: bool,
    palette: &ThemePalette,
    drawer_open: f32,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let box_sz = lerp_f32(24.0, 26.0, drawer_open);
    let ic_sz = lerp_f32(12.0, 13.0, drawer_open);
    let fg = if pinned {
        palette.accent_blue
    } else {
        palette.text_secondary
    };
    let bg = if pinned {
        palette.accent_blue_soft
    } else {
        gpui_kit::transparent_black()
    };
    div()
        .id(id)
        .cursor_pointer()
        .size(px(box_sz))
        .flex_shrink_0()
        .rounded(px(7.0))
        .bg(bg)
        .hover(|s| s.bg(palette.bg_hover))
        .flex()
        .items_center()
        .justify_center()
        .on_mouse_down(MouseButton::Left, |_, _, _| {
            reset_blind_drag_click_guard();
        })
        .on_click(move |ev, win, cx| {
            if !was_blind_drag_consumed() {
                on_click(ev, win, cx);
            }
        })
        .child(kit_icon(IconName::Pin, ic_sz, fg))
        .into_any_element()
}

fn settings_topbar_icon_btn(
    id: &'static str,
    show_update_dot: bool,
    palette: &ThemePalette,
    drawer_open: f32,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let box_sz = lerp_f32(24.0, 26.0, drawer_open);
    let ic_sz = lerp_f32(12.0, 13.0, drawer_open);
    div()
        .id(id)
        .relative()
        .cursor_pointer()
        .size(px(box_sz))
        .flex_shrink_0()
        .rounded(px(7.0))
        .hover(|s| s.bg(palette.bg_hover))
        .flex()
        .items_center()
        .justify_center()
        .on_mouse_down(MouseButton::Left, |_, _, _| {
            reset_blind_drag_click_guard();
        })
        .on_click(move |ev, win, cx| {
            if !was_blind_drag_consumed() {
                on_click(ev, win, cx);
            }
        })
        .child(app_icon(AppIcon::Settings, ic_sz, palette.text_secondary))
        .when(show_update_dot, |el| {
            el.child(
                div()
                    .absolute()
                    .top(px(3.0))
                    .right(px(3.0))
                    .size(px(6.0))
                    .rounded(px(999.0))
                    .bg(palette.accent_green),
            )
        })
        .into_any_element()
}

fn clean_topbar_icon_btn(
    id: &'static str,
    icon: AppIcon,
    fg: gpui_kit::Hsla,
    bg_opt: Option<gpui_kit::Hsla>,
    palette: &ThemePalette,
    drawer_open: f32,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let box_sz = lerp_f32(24.0, 26.0, drawer_open);
    let ic_sz = lerp_f32(12.0, 13.0, drawer_open);
    div()
        .id(id)
        .cursor_pointer()
        .size(px(box_sz))
        .flex_shrink_0()
        .rounded(px(7.0))
        .bg(bg_opt.unwrap_or_else(gpui_kit::transparent_black))
        .hover(|s| s.bg(palette.bg_hover))
        .flex()
        .items_center()
        .justify_center()
        .on_mouse_down(MouseButton::Left, |_, _, _| {
            reset_blind_drag_click_guard();
        })
        .on_click(move |ev, win, cx| {
            if !was_blind_drag_consumed() {
                on_click(ev, win, cx);
            }
        })
        .child(app_icon(icon, ic_sz, fg))
        .into_any_element()
}

const CONTEXT_MENU_WIDTH: f32 = 168.0;
const CONTEXT_MENU_MARGIN: f32 = 8.0;
const CONTEXT_MENU_PAD_Y: f32 = 4.0;
const CONTEXT_MENU_ITEM_H: f32 = 24.0;
const CONTEXT_MENU_ITEM_GAP: f32 = 2.0;

fn build_context_menu_items(row: &RowEntry) -> Vec<ContextMenuItem> {
    match row {
        RowEntry::Clip(summary) => {
            let id = summary.id;
            let ocr_text = summary.ocr_text.trim();
            let mut items = vec![
                ContextMenuItem {
                    id: "ctx-paste",
                    icon: IconName::CornerDownLeft,
                    label: t!("context_menu.paste").to_string(),
                    tone: ContextMenuTone::Primary,
                    action: ContextMenuAction::ClipPaste { id, plain: false },
                },
                ContextMenuItem {
                    id: "ctx-paste-plain",
                    icon: IconName::FileText,
                    label: t!("context_menu.paste_plain").to_string(),
                    tone: ContextMenuTone::Primary,
                    action: ContextMenuAction::ClipPaste { id, plain: true },
                },
                ContextMenuItem {
                    id: "ctx-copy-only",
                    icon: IconName::Copy,
                    label: t!("context_menu.copy_only").to_string(),
                    tone: ContextMenuTone::Primary,
                    action: ContextMenuAction::ClipCopyOnly(id),
                },
                ContextMenuItem {
                    id: "ctx-pin-screen",
                    icon: IconName::Pin,
                    label: t!("context_menu.pin_to_screen").to_string(),
                    tone: ContextMenuTone::AccentBlue,
                    action: ContextMenuAction::ClipPinToScreen(id),
                },
            ];
            if !ocr_text.is_empty() {
                items.push(ContextMenuItem {
                    id: "ctx-copy-ocr",
                    icon: IconName::ScanText,
                    label: t!("context_menu.copy_ocr").to_string(),
                    tone: ContextMenuTone::AccentPurple,
                    action: ContextMenuAction::ClipCopyOcr {
                        id,
                        text: ocr_text.to_owned(),
                    },
                });
            }
            items.push(ContextMenuItem {
                id: "ctx-top-pin",
                icon: IconName::Pin,
                label: if summary.is_top_pinned() {
                    t!("context_menu.unpin_top").to_string()
                } else {
                    t!("context_menu.pin_top").to_string()
                },
                tone: ContextMenuTone::AccentBlue,
                action: ContextMenuAction::ClipToggleTopPin {
                    id,
                    is_top_pinned: summary.is_top_pinned(),
                },
            });
            if summary.is_top_pinned() {
                items.push(ContextMenuItem {
                    id: "ctx-pin-up",
                    icon: IconName::ArrowUp,
                    label: t!("context_menu.move_pin_up").to_string(),
                    tone: ContextMenuTone::Primary,
                    action: ContextMenuAction::ClipMovePinned {
                        id,
                        direction: PinMoveDirection::Up,
                    },
                });
                items.push(ContextMenuItem {
                    id: "ctx-pin-down",
                    icon: IconName::ArrowDown,
                    label: t!("context_menu.move_pin_down").to_string(),
                    tone: ContextMenuTone::Primary,
                    action: ContextMenuAction::ClipMovePinned {
                        id,
                        direction: PinMoveDirection::Down,
                    },
                });
                items.push(ContextMenuItem {
                    id: "ctx-pin-first",
                    icon: IconName::ChevronsUp,
                    label: t!("context_menu.move_pin_top").to_string(),
                    tone: ContextMenuTone::Primary,
                    action: ContextMenuAction::ClipMovePinned {
                        id,
                        direction: PinMoveDirection::Top,
                    },
                });
            }
            items.push(ContextMenuItem {
                id: "ctx-favorite",
                icon: if summary.is_pinned {
                    IconName::StarOff
                } else {
                    IconName::Star
                },
                label: if summary.is_pinned {
                    t!("context_menu.unfavorite").to_string()
                } else {
                    t!("context_menu.favorite").to_string()
                },
                tone: ContextMenuTone::Primary,
                action: ContextMenuAction::ClipToggleFavorite(id),
            });
            items.push(ContextMenuItem {
                id: "ctx-alias",
                icon: IconName::Pencil,
                label: t!("context_menu.edit_alias").to_string(),
                tone: ContextMenuTone::Primary,
                action: ContextMenuAction::ClipEditAlias,
            });
            items.push(ContextMenuItem {
                id: "ctx-group",
                icon: IconName::Folder,
                label: t!("context_menu.assign_group").to_string(),
                tone: ContextMenuTone::Primary,
                action: ContextMenuAction::ClipAssignGroup,
            });
            if matches!(summary.kind, ClipKind::Text | ClipKind::RichText) {
                items.push(ContextMenuItem {
                    id: "ctx-edit-content",
                    icon: IconName::FileCode,
                    label: t!("context_menu.edit_content").to_string(),
                    tone: ContextMenuTone::Primary,
                    action: ContextMenuAction::ClipEditContent,
                });
            }
            items.push(ContextMenuItem {
                id: "ctx-del",
                icon: IconName::Trash,
                label: t!("context_menu.delete").to_string(),
                tone: ContextMenuTone::Danger,
                action: ContextMenuAction::ClipDelete(id),
            });
            items
        }
        RowEntry::Vault(entry) => vec![
            ContextMenuItem {
                id: "ctx-v-autofill",
                icon: IconName::Zap,
                label: t!("context_menu.autofill").to_string(),
                tone: ContextMenuTone::AccentBlue,
                action: ContextMenuAction::VaultAutofill {
                    entry: entry.clone(),
                    action: AutofillAction::FullSequence,
                },
            },
            ContextMenuItem {
                id: "ctx-v-user",
                icon: IconName::User,
                label: t!("context_menu.paste_user").to_string(),
                tone: ContextMenuTone::Primary,
                action: ContextMenuAction::VaultAutofill {
                    entry: entry.clone(),
                    action: AutofillAction::UsernameOnly,
                },
            },
            ContextMenuItem {
                id: "ctx-v-pass",
                icon: IconName::KeyRound,
                label: t!("context_menu.paste_pass").to_string(),
                tone: ContextMenuTone::Primary,
                action: ContextMenuAction::VaultAutofill {
                    entry: entry.clone(),
                    action: AutofillAction::PasswordOnly,
                },
            },
            ContextMenuItem {
                id: "ctx-v-edit",
                icon: IconName::Pencil,
                label: t!("context_menu.edit_vault").to_string(),
                tone: ContextMenuTone::Primary,
                action: ContextMenuAction::VaultEdit(entry.clone()),
            },
            ContextMenuItem {
                id: "ctx-v-del",
                icon: IconName::Trash,
                label: t!("context_menu.delete").to_string(),
                tone: ContextMenuTone::Danger,
                action: ContextMenuAction::VaultDelete(entry.id),
            },
        ],
    }
}

fn compute_context_menu_height(items: &[ContextMenuItem]) -> f32 {
    if items.is_empty() {
        return CONTEXT_MENU_PAD_Y * 2.0;
    }
    CONTEXT_MENU_PAD_Y * 2.0
        + items.len() as f32 * CONTEXT_MENU_ITEM_H
        + items.len().saturating_sub(1) as f32 * CONTEXT_MENU_ITEM_GAP
}

fn compute_context_menu_layout(
    items: &[ContextMenuItem],
    raw_x: f32,
    raw_y: f32,
    win_w: f32,
    win_h: f32,
) -> ContextMenuLayout {
    let width = CONTEXT_MENU_WIDTH;
    let height = compute_context_menu_height(items);
    let max_left = (win_w - width - CONTEXT_MENU_MARGIN).max(CONTEXT_MENU_MARGIN);
    let max_top = (win_h - height - CONTEXT_MENU_MARGIN).max(CONTEXT_MENU_MARGIN);
    let left = raw_x.clamp(CONTEXT_MENU_MARGIN, max_left);
    let flipped_upward = raw_y + height + CONTEXT_MENU_MARGIN > win_h;
    let preferred_top = if flipped_upward {
        raw_y - height
    } else {
        raw_y
    };
    let top = preferred_top.clamp(CONTEXT_MENU_MARGIN, max_top);
    ContextMenuLayout {
        left,
        top,
        width,
        height,
        flipped_upward,
    }
}

fn ctx_menu_item(
    id: &'static str,
    icon: IconName,
    label: &str,
    fg: gpui_kit::Hsla,
    palette: &ThemePalette,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    div()
        .id(id)
        .cursor_pointer()
        .w_full()
        .h(px(CONTEXT_MENU_ITEM_H))
        .px(px(8.0))
        .rounded(px(6.0))
        .hover(|s| s.bg(palette.bg_hover))
        .flex()
        .items_center()
        .gap(px(7.0))
        .text_size(px(11.0))
        .line_height(px(14.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(fg)
        .on_click(on_click)
        .child(kit_icon(icon, 11.0, fg))
        .child(label.to_owned())
        .into_any_element()
}

fn render_slim_empty_state(is_accounts: bool, palette: &ThemePalette) -> AnyElement {
    let (badge, badge_bg, badge_fg, title, hint) = if is_accounts {
        (
            "KEY",
            palette.accent_amber_soft,
            palette.accent_amber,
            t!("vault.empty_title").to_string(),
            t!("vault.empty_hint").to_string(),
        )
    } else {
        (
            "CX",
            palette.bg_elevated,
            palette.accent_blue,
            t!("search.empty_title").to_string(),
            t!("search.empty_hint").to_string(),
        )
    };

    div()
        .size_full()
        .rounded(px(10.0))
        .bg(palette.bg_surface)
        .px(px(20.0))
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(6.0))
        .child(
            div()
                .size(px(34.0))
                .rounded(px(10.0))
                .bg(badge_bg)
                .flex()
                .items_center()
                .justify_center()
                .font_family(mono_font_family())
                .text_size(px(11.0))
                .font_weight(FontWeight::BOLD)
                .text_color(badge_fg)
                .child(badge),
        )
        .child(
            div()
                .text_size(px(12.5))
                .font_weight(ui_weight_bold())
                .text_color(palette.text_primary)
                .child(title),
        )
        .child(
            div()
                .text_size(px(10.5))
                .line_height(px(15.0))
                .text_color(palette.text_muted)
                .text_center()
                .child(hint),
        )
        .into_any_element()
}

pub(crate) fn load_data_uri_image(raw: &str) -> Option<Arc<Image>> {
    let (mime_sub, b64) = parse_data_image_uri(raw)?;
    let bytes = decode_base64_bytes(b64)?;
    let fmt = match mime_sub {
        "png" => ImageFormat::Png,
        "jpeg" | "jpg" => ImageFormat::Jpeg,
        "webp" => ImageFormat::Webp,
        "gif" => ImageFormat::Gif,
        _ => return None,
    };
    Some(Arc::new(Image::from_bytes(fmt, bytes)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hover_state_stays_pinned_on_last_hovered_row_when_pointer_leaves() {
        // Initially idle
        let (active, ptr) = (None, None);
        // Enter row 2
        let (active, ptr) = next_hover_state(active, ptr, 2, true);
        assert_eq!((active, ptr), (Some(2), Some(2)));
        // Leave row 2 (e.g. moving pointer to right preview pane): active stays on 2, pointer clears
        let (active, ptr) = next_hover_state(active, ptr, 2, false);
        assert_eq!((active, ptr), (Some(2), None));
        // Enter row 4
        let (active, ptr) = next_hover_state(active, ptr, 4, true);
        assert_eq!((active, ptr), (Some(4), Some(4)));
        // Out-of-order stale leave from row 2 must NOT disturb row 4
        let (active, ptr) = next_hover_state(active, ptr, 2, false);
        assert_eq!((active, ptr), (Some(4), Some(4)));
        // Leave row 4: active remains pinned on 4
        let (active, ptr) = next_hover_state(active, ptr, 4, false);
        assert_eq!((active, ptr), (Some(4), None));
    }

    fn sample_clip_summary(kind: ClipKind, ocr_text: &str) -> ClipSummary {
        ClipSummary {
            id: ClipItemId(1),
            content_hash: "abc".to_owned(),
            kind,
            subtype: SmartSubtype::Plain,
            detected_lang: None,
            preview_text: "hello".to_owned(),
            alias: String::new(),
            ocr_text: ocr_text.to_owned(),
            thumb_ref: None,
            source_app_name: Some("App".to_owned()),
            is_pinned: false,
            pin_order: None,
            group_id: None,
            use_count: 1,
            byte_size: 5,
            meta_json: String::new(),
            created_at_ms: 1_700_000_000_000,
            updated_at_ms: 1_700_000_000_000,
            sort_at_ms: 1_700_000_000_000,
            match_snippet: None,
        }
    }

    fn sample_vault_entry() -> VaultEntry {
        VaultEntry {
            id: VaultEntryId(7),
            title: "GitHub".to_owned(),
            username: "alice".to_owned(),
            password: "secret".to_owned(),
            note: String::new(),
            auto_submit: true,
            pinyin_index: String::new(),
            updated_at_ms: 1_700_000_000_000,
        }
    }

    #[test]
    fn context_menu_items_and_heights_derive_from_single_model() {
        // Image without OCR (unpinned): 9 items (includes pin_to_screen + pin_top, ends with delete) => 8 + 9*24 + 8*2 = 240px.
        let img_items =
            build_context_menu_items(&RowEntry::Clip(sample_clip_summary(ClipKind::Image, "")));
        assert_eq!(img_items.len(), 9);
        assert!(img_items.iter().any(|it| it.id == "ctx-pin-screen"));
        assert!(img_items.iter().any(|it| it.id == "ctx-top-pin"));
        assert_eq!(img_items.last().map(|it| it.id), Some("ctx-del"));
        assert_eq!(compute_context_menu_height(&img_items), 240.0);

        // Image with OCR (unpinned): 10 items => 8 + 10*24 + 9*2 = 266px.
        let img_ocr_items = build_context_menu_items(&RowEntry::Clip(sample_clip_summary(
            ClipKind::Image,
            "detected text",
        )));
        assert_eq!(img_ocr_items.len(), 10);
        assert!(img_ocr_items.iter().any(|it| it.id == "ctx-copy-ocr"));
        assert_eq!(compute_context_menu_height(&img_ocr_items), 266.0);

        // Text with OCR (unpinned): 11 items => 8 + 11*24 + 10*2 = 292px.
        let text_ocr_items = build_context_menu_items(&RowEntry::Clip(sample_clip_summary(
            ClipKind::Text,
            "ocr snippet",
        )));
        assert_eq!(text_ocr_items.len(), 11);
        assert!(text_ocr_items.iter().any(|it| it.id == "ctx-edit-content"));
        assert_eq!(text_ocr_items.last().map(|it| it.id), Some("ctx-del"));
        assert_eq!(compute_context_menu_height(&text_ocr_items), 292.0);

        // Top-pinned text item adds up/down/first pin movement items (3 extra items).
        let mut pinned_text = sample_clip_summary(ClipKind::Text, "");
        pinned_text.pin_order = Some(100);
        let pinned_items = build_context_menu_items(&RowEntry::Clip(pinned_text));
        assert_eq!(pinned_items.len(), 13);
        assert!(pinned_items.iter().any(|it| it.id == "ctx-pin-up"));
        assert!(pinned_items.iter().any(|it| it.id == "ctx-pin-down"));
        assert!(pinned_items.iter().any(|it| it.id == "ctx-pin-first"));

        // Vault entry: 5 items => 8 + 5*24 + 4*2 = 136px.
        let vault_items = build_context_menu_items(&RowEntry::Vault(sample_vault_entry()));
        assert_eq!(vault_items.len(), 5);
        assert_eq!(vault_items.last().map(|it| it.id), Some("ctx-v-del"));
        assert_eq!(compute_context_menu_height(&vault_items), 136.0);
    }

    #[test]
    fn context_menu_bottom_click_flips_upward_without_clipping_delete_item() {
        // Unpinned text+OCR menu (11 items, 292px tall) in slim 328x420 panel.
        let items = build_context_menu_items(&RowEntry::Clip(sample_clip_summary(
            ClipKind::Text,
            "ocr text",
        )));
        let layout = compute_context_menu_layout(
            &items,
            260.0,
            380.0,
            LayoutSpec::WINDOW_SLIM_WIDTH,
            LayoutSpec::WINDOW_HEIGHT,
        );
        assert!(layout.flipped_upward);
        assert_eq!(layout.height, 292.0);
        assert!(
            layout.left >= CONTEXT_MENU_MARGIN
                && layout.left + layout.width
                    <= LayoutSpec::WINDOW_SLIM_WIDTH - CONTEXT_MENU_MARGIN
        );
        assert!(
            layout.top >= CONTEXT_MENU_MARGIN
                && layout.top + layout.height <= LayoutSpec::WINDOW_HEIGHT - CONTEXT_MENU_MARGIN
        );
        assert_eq!(layout.top, 380.0 - 292.0);

        // Clicking near the top opens downward without flipping.
        let upper = compute_context_menu_layout(
            &items,
            80.0,
            90.0,
            LayoutSpec::WINDOW_DUAL_WIDTH,
            LayoutSpec::WINDOW_HEIGHT,
        );
        assert!(!upper.flipped_upward);
        assert_eq!(upper.top, 90.0);
        assert_eq!(upper.left, 80.0);

        // Clicking near bottom in a cramped viewport still clamps safely within margins.
        let cramped = compute_context_menu_layout(&items, 40.0, 200.0, 260.0, 280.0);
        assert!(cramped.flipped_upward);
        assert_eq!(cramped.top, CONTEXT_MENU_MARGIN);
    }

    #[test]
    fn clip_row_activation_requires_matching_pressed_and_released_item_id() {
        let a = ClipItemId(10);
        let b = ClipItemId(11);
        assert!(should_activate_pressed_clip(Some(a), a));
        assert!(!should_activate_pressed_clip(Some(a), b));
        assert!(!should_activate_pressed_clip(None, a));
    }

    #[test]
    fn fluid_drawer_layout_matches_exact_slim_and_dual_endpoints_without_overflow() {
        let left_list_w = 246.0;
        let slim_w = 328.0;
        let dual_w = 680.0;

        // `open = 0.0` must match static slim panel pixel-for-pixel.
        let at_slim = compute_drawer_layout(
            DrawerTransitionVisual {
                open: 0.0,
                current_w: slim_w,
                slim_w,
                dual_w,
            },
            left_list_w,
        );
        assert!(!at_slim.show_right_drawer);
        assert_eq!(at_slim.body_px, 8.0);
        assert_eq!(at_slim.body_gap, 0.0);
        assert_eq!(at_slim.left_w, slim_w - 16.0);
        assert_eq!(at_slim.right_viewport_w, 0.0);
        assert_eq!(at_slim.extra_chrome_opacity, 0.0);

        // Midpoint reveals the preview drawer cleanly inside `current_w` without overflow.
        let mid_w = 504.0;
        let at_mid = compute_drawer_layout(
            DrawerTransitionVisual {
                open: 0.5,
                current_w: mid_w,
                slim_w,
                dual_w,
            },
            left_list_w,
        );
        assert!(at_mid.show_right_drawer);
        assert!(at_mid.right_opacity > 0.0 && at_mid.right_opacity < 1.0);
        let used = at_mid.body_px * 2.0 + at_mid.left_w + at_mid.body_gap + at_mid.right_viewport_w;
        assert!((used - mid_w).abs() < 0.01);

        // `open = 1.0` must match static dual panel pixel-for-pixel.
        let at_dual = compute_drawer_layout(
            DrawerTransitionVisual {
                open: 1.0,
                current_w: dual_w,
                slim_w,
                dual_w,
            },
            left_list_w,
        );
        assert!(at_dual.show_right_drawer);
        assert_eq!(at_dual.body_px, 10.0);
        assert_eq!(at_dual.body_gap, 10.0);
        assert_eq!(at_dual.left_w, left_list_w);
        assert_eq!(at_dual.right_viewport_w, at_dual.target_right_w);
        assert_eq!(at_dual.right_opacity, 1.0);
        assert_eq!(at_dual.right_slide_x, 0.0);
        assert_eq!(at_dual.extra_chrome_opacity, 1.0);

        // Edge case: user manually widened slim past dual (600 > 560) must never overflow.
        let wide_slim = compute_drawer_layout(
            DrawerTransitionVisual {
                open: 0.5,
                current_w: 580.0,
                slim_w: 600.0,
                dual_w: 560.0,
            },
            left_list_w,
        );
        let wide_used = wide_slim.body_px * 2.0
            + wide_slim.left_w
            + wide_slim.body_gap
            + wide_slim.right_viewport_w;
        assert!(wide_used <= 580.01);
    }

    #[test]
    fn native_drag_flight_guard_blocks_reentrant_drag_and_releases_on_drop() {
        let flag = Arc::new(AtomicBool::new(false));
        let first = NativeDragFlightGuard::try_acquire(&flag);
        assert!(first.is_some());
        assert!(flag.load(Ordering::Acquire));
        assert!(NativeDragFlightGuard::try_acquire(&flag).is_none());
        drop(first);
        assert!(!flag.load(Ordering::Acquire));
        assert!(NativeDragFlightGuard::try_acquire(&flag).is_some());
    }
}
