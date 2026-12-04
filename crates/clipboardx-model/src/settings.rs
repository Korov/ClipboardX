use serde::{Deserialize, Serialize};

use crate::{LayoutSpec, ThemeId, ThemeMode};

/// Supported UI locales.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Locale {
    #[default]
    #[serde(rename = "zh-CN")]
    ZhCn,
    #[serde(rename = "en-US")]
    EnUs,
}

impl Locale {
    pub const fn code(self) -> &'static str {
        match self {
            Self::ZhCn => "zh-CN",
            Self::EnUs => "en-US",
        }
    }
}

/// Global hotkey activation mode (Toggle / Hold-to-Peek / Smart Hybrid).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum HotkeyTriggerMode {
    /// Press < 260ms toggles persistent visibility; hold >= 260ms hides on key release.
    #[default]
    SmartHybrid,
    /// Stays visible only while holding the hotkey modifier, hides immediately on release.
    HoldToPeek,
    /// Press once to show, press again (or Esc) to hide.
    Toggle,
}

/// Default action when pressing Enter on a selected item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PasteActionMode {
    #[default]
    AutoPaste,
    CopyOnly,
}

/// Behavior when the floating panel loses focus to another desktop window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum WindowBlurBehavior {
    /// Collapse into the compact right-edge floating mini capsule (38x58) on blur.
    #[default]
    DockRightCapsule,
    /// Hide completely to the system tray whenever focus is lost.
    AutoHide,
}

/// Positioning strategy when the main floating panel is invoked via hotkey or tray.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum WindowPopupPosition {
    /// Dock cleanly near the monitor's right edge without obstructing the central workspace.
    #[default]
    AutoEdge,
    /// Open near the active mouse cursor position, clamped safely inside the cursor monitor.
    FollowCursor,
    /// Open near the foreground text caret when available, falling back smoothly to the pointer.
    FollowCaret,
    /// Restore the last manually dragged window coordinates across invocations (Ditto-style).
    RememberLast,
}

impl WindowPopupPosition {
    pub const ALL: &'static [Self] = &[
        Self::AutoEdge,
        Self::FollowCursor,
        Self::FollowCaret,
        Self::RememberLast,
    ];

    pub const fn i18n_key(self) -> &'static str {
        match self {
            Self::AutoEdge => "settings.general.popup_pos_edge",
            Self::FollowCursor => "settings.general.popup_pos_cursor",
            Self::FollowCaret => "settings.general.popup_pos_caret",
            Self::RememberLast => "settings.general.popup_pos_remember",
        }
    }

    pub const fn desc_i18n_key(self) -> &'static str {
        match self {
            Self::AutoEdge => "settings.general.popup_pos_edge_sub",
            Self::FollowCursor => "settings.general.popup_pos_cursor_sub",
            Self::FollowCaret => "settings.general.popup_pos_caret_sub",
            Self::RememberLast => "settings.general.popup_pos_remember_sub",
        }
    }
}

/// Gesture that expands the docked `38x58` mini-capsule into the full floating panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CapsuleExpandTrigger {
    /// Automatically expands when hovering the pointer over the mini-capsule (`default`).
    #[default]
    Hover,
    /// Plays a subtle liquid-glass spring highlight on hover and expands only on left-click.
    Click,
}

/// Unlock policy for the separate encrypted account vault.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum VaultUnlockPolicy {
    /// Store the vault DEK in the OS keyring for passwordless local access.
    TrustedDeviceNoPrompt,
    /// Require master password or OS biometrics, cached for `vault_timeout_minutes`.
    #[default]
    PromptWithTimeout,
    /// Prompt once per application session.
    OncePerSession,
}

/// Release channel for background auto-update checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum UpdateChannel {
    #[default]
    Stable,
    Beta,
}

/// Borderless settings window navigation sections (SSOT).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SettingsTab {
    #[default]
    General,
    Appearance,
    VaultPrivacy,
    StorageBackup,
    OcrPlugins,
    AboutUpdates,
}

impl SettingsTab {
    pub const ALL: &'static [Self] = &[
        Self::General,
        Self::Appearance,
        Self::VaultPrivacy,
        Self::StorageBackup,
        Self::OcrPlugins,
        Self::AboutUpdates,
    ];

    pub const fn i18n_key(self) -> &'static str {
        match self {
            Self::General => "settings.nav.general",
            Self::Appearance => "settings.nav.appearance",
            Self::VaultPrivacy => "settings.nav.vault_privacy",
            Self::StorageBackup => "settings.nav.storage_backup",
            Self::OcrPlugins => "settings.nav.ocr_plugins",
            Self::AboutUpdates => "settings.nav.about_updates",
        }
    }
}

/// Retention and size bounds for clipboard history pruning.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RetentionPolicy {
    pub max_days: u32,
    pub max_items: u32,
    pub max_item_bytes: u64,
}

impl Default for RetentionPolicy {
    fn default() -> Self {
        Self {
            max_days: 30,
            max_items: 2000,
            max_item_bytes: 20 * 1024 * 1024, // 20 MB
        }
    }
}

fn default_true() -> bool {
    true
}

fn default_ui_scale_percent() -> u16 {
    AppConfig::UI_SCALE_DEFAULT
}

fn default_pin_opacity_percent() -> u8 {
    100
}

/// Three-tier UI typography & row-density scale preset (SSOT).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum UiFontScale {
    /// Original compact geek density (`1.0x`, 40px list rows).
    #[default]
    Compact,
    /// Slightly larger balanced readability (`1.12x`, 44px list rows).
    Standard,
    /// Comfortable larger typography for HiDPI/low-scaling screens (`1.25x`, 48px list rows).
    Comfortable,
}

impl UiFontScale {
    pub const ALL: &'static [Self] = &[Self::Compact, Self::Standard, Self::Comfortable];

    /// Multiplier applied to body, title, and code text sizes.
    pub const fn factor(self) -> f32 {
        match self {
            Self::Compact => 1.0,
            Self::Standard => 1.12,
            Self::Comfortable => 1.25,
        }
    }

    /// Logical height of a single history/vault list row.
    pub const fn list_row_height(self) -> f32 {
        match self {
            Self::Compact => 40.0,
            Self::Standard => 44.0,
            Self::Comfortable => 48.0,
        }
    }

    /// Uniform list stride (row height + vertical gap).
    pub const fn list_row_stride(self) -> f32 {
        self.list_row_height() + 4.0
    }

    /// Scales a base font size in logical pixels, rounded to 0.5px increments for crisp rendering.
    pub fn px(self, base: f32) -> f32 {
        ((base * self.factor()) * 2.0).round() / 2.0
    }

    pub const fn i18n_key(self) -> &'static str {
        match self {
            Self::Compact => "settings.appearance.font_compact",
            Self::Standard => "settings.appearance.font_standard",
            Self::Comfortable => "settings.appearance.font_comfortable",
        }
    }
}

/// Persistent application configuration schema (SSOT).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub locale: Locale,
    pub toggle_hotkey: String,
    pub compact_hotkey: String,
    pub pause_hotkey: String,
    pub hotkey_trigger_mode: HotkeyTriggerMode,
    pub hold_threshold_ms: u64,
    pub paste_mode: PasteActionMode,
    #[serde(default = "default_true")]
    pub move_to_top_on_paste: bool,
    #[serde(default)]
    pub blur_behavior: WindowBlurBehavior,
    #[serde(default)]
    pub popup_position: WindowPopupPosition,
    #[serde(default)]
    pub remembered_window_origin: Option<(i32, i32)>,
    #[serde(default)]
    pub remembered_window_height: Option<f32>,
    #[serde(default)]
    pub remembered_slim_width: Option<f32>,
    #[serde(default)]
    pub remembered_dual_width: Option<f32>,
    #[serde(default)]
    pub hover_preview_height: Option<f32>,
    #[serde(default = "default_true")]
    pub pin_double_click_close: bool,
    #[serde(default = "default_true")]
    pub pin_hide_panel_after_pin: bool,
    #[serde(default = "default_pin_opacity_percent")]
    pub pin_default_opacity_percent: u8,
    #[serde(default)]
    pub capsule_expand_trigger: CapsuleExpandTrigger,
    #[serde(default = "default_true")]
    pub auto_edge_snap: bool,
    pub launch_at_startup: bool,
    pub remember_compact_mode: bool,
    pub is_compact_mode: bool,
    pub smooth_collapse_animation: bool,
    #[serde(default = "default_true")]
    pub hide_favorites_in_all: bool,
    pub theme_mode: ThemeMode,
    pub dark_theme: ThemeId,
    pub light_theme: ThemeId,
    #[serde(default)]
    pub custom_surface_hex: Option<String>,
    #[serde(default)]
    pub custom_accent_hex: Option<String>,
    #[serde(default)]
    pub ui_font_scale: UiFontScale,
    #[serde(default = "default_ui_scale_percent")]
    pub ui_scale_percent: u16,
    pub window_vibrancy: bool,
    pub vault_unlock_policy: VaultUnlockPolicy,
    pub vault_timeout_minutes: u32,
    pub ignore_confidential_clipboard: bool,
    pub restore_clipboard_after_autofill: bool,
    /// Optional auto-burn TTL (seconds) for detected OTP/verification codes (`0` = disabled).
    #[serde(default)]
    pub auto_expire_otp_seconds: u32,
    /// Masks high-entropy API keys / private keys in list preview rows (`true` by default).
    #[serde(default = "default_true")]
    pub mask_sensitive_preview: bool,
    pub app_blacklist: Vec<String>,
    pub retention: RetentionPolicy,
    pub auto_ocr_native: bool,
    pub active_ocr_plugin: Option<String>,
    pub background_auto_update: bool,
    pub update_channel: UpdateChannel,
    #[serde(default)]
    pub ignored_update_version: Option<String>,
}

impl Default for AppConfig {
    fn default() -> Self {
        let toggle_hotkey = if cfg!(target_os = "macos") {
            "Cmd+Shift+V".to_owned()
        } else {
            "Alt+V".to_owned()
        };

        Self {
            locale: Locale::ZhCn,
            toggle_hotkey,
            compact_hotkey: "Ctrl+\\".to_owned(),
            pause_hotkey: "Ctrl+Alt+P".to_owned(),
            hotkey_trigger_mode: HotkeyTriggerMode::SmartHybrid,
            hold_threshold_ms: 260,
            paste_mode: PasteActionMode::AutoPaste,
            move_to_top_on_paste: true,
            blur_behavior: WindowBlurBehavior::DockRightCapsule,
            popup_position: WindowPopupPosition::AutoEdge,
            remembered_window_origin: None,
            remembered_window_height: None,
            remembered_slim_width: None,
            remembered_dual_width: None,
            hover_preview_height: None,
            pin_double_click_close: true,
            pin_hide_panel_after_pin: true,
            pin_default_opacity_percent: 100,
            capsule_expand_trigger: CapsuleExpandTrigger::Hover,
            auto_edge_snap: true,
            launch_at_startup: false,
            remember_compact_mode: true,
            is_compact_mode: false,
            smooth_collapse_animation: true,
            hide_favorites_in_all: true,
            theme_mode: ThemeMode::System,
            dark_theme: ThemeId::ZedOneDark,
            light_theme: ThemeId::MinimalLight,
            custom_surface_hex: None,
            custom_accent_hex: None,
            ui_font_scale: UiFontScale::Compact,
            ui_scale_percent: Self::UI_SCALE_DEFAULT,
            window_vibrancy: false,
            vault_unlock_policy: VaultUnlockPolicy::PromptWithTimeout,
            vault_timeout_minutes: 10,
            ignore_confidential_clipboard: true,
            restore_clipboard_after_autofill: true,
            auto_expire_otp_seconds: 0,
            mask_sensitive_preview: true,
            app_blacklist: vec![
                "1Password".to_owned(),
                "Bitwarden".to_owned(),
                "KeePassXC".to_owned(),
                "Enpass".to_owned(),
                "Keychain Access".to_owned(),
            ],
            retention: RetentionPolicy::default(),
            auto_ocr_native: true,
            active_ocr_plugin: None,
            background_auto_update: true,
            update_channel: UpdateChannel::Stable,
            ignored_update_version: None,
        }
    }
}

impl AppConfig {
    /// Minimum customizable global UI scale percentage (`90%`).
    pub const UI_SCALE_MIN: u16 = 90;
    /// Default global UI scale percentage (`100%`).
    pub const UI_SCALE_DEFAULT: u16 = 100;
    /// Maximum customizable global UI scale percentage (`150%`).
    pub const UI_SCALE_MAX: u16 = 150;
    /// Fine step increment for `-` / `+` buttons (`5%`).
    pub const UI_SCALE_STEP: u16 = 5;
    /// Minimum user-resizable logical main panel height (`320px`).
    pub const WINDOW_HEIGHT_MIN: f32 = 320.0;
    /// Maximum user-resizable logical main panel height (`1400px`).
    pub const WINDOW_HEIGHT_MAX: f32 = 1400.0;
    /// Minimum user-resizable logical slim single-column panel width (`280px`).
    pub const SLIM_WIDTH_MIN: f32 = 280.0;
    /// Maximum user-resizable logical slim single-column panel width (`640px`).
    pub const SLIM_WIDTH_MAX: f32 = 640.0;
    /// Minimum user-resizable logical dual-pane panel width (`560px`).
    pub const DUAL_WIDTH_MIN: f32 = 560.0;
    /// Maximum user-resizable logical dual-pane panel width (`1280px`).
    pub const DUAL_WIDTH_MAX: f32 = 1280.0;
    /// Minimum user-resizable logical hover preview card height (`160px`).
    pub const HOVER_PREVIEW_HEIGHT_MIN: f32 = 160.0;
    /// Maximum user-resizable logical hover preview card height (`560px`).
    pub const HOVER_PREVIEW_HEIGHT_MAX: f32 = 560.0;

    /// Returns the active global UI scale percentage clamped to `[90, 150]`.
    pub const fn normalized_ui_scale_percent(&self) -> u16 {
        if self.ui_scale_percent < Self::UI_SCALE_MIN {
            Self::UI_SCALE_MIN
        } else if self.ui_scale_percent > Self::UI_SCALE_MAX {
            Self::UI_SCALE_MAX
        } else {
            self.ui_scale_percent
        }
    }

    /// Global proportional UI scale multiplier (`0.90` ..= `1.50`).
    pub fn ui_scale_factor(&self) -> f32 {
        f32::from(self.normalized_ui_scale_percent()) / 100.0
    }

    /// Scales a base logical pixel value proportionally with `ui_scale_factor`, rounded to `0.5px`.
    pub fn scale_px(&self, base: f32) -> f32 {
        ((base * self.ui_scale_factor()) * 2.0).round() / 2.0
    }

    /// Scaled dual-pane logical window width (e.g. `680px` at 100%, `850px` at 125%).
    pub fn scaled_dual_width(&self) -> f32 {
        (LayoutSpec::WINDOW_DUAL_WIDTH * self.ui_scale_factor()).round()
    }

    /// Scaled slim single-column logical window width (e.g. `328px` at 100%, `410px` at 125%).
    pub fn scaled_slim_width(&self) -> f32 {
        (LayoutSpec::WINDOW_SLIM_WIDTH * self.ui_scale_factor()).round()
    }

    /// Scaled default logical window height (e.g. `420px` at 100%, `525px` at 125%).
    pub fn scaled_window_height(&self) -> f32 {
        (LayoutSpec::WINDOW_HEIGHT * self.ui_scale_factor()).round()
    }

    /// Clamps a user-specified logical window height to `[WINDOW_HEIGHT_MIN, WINDOW_HEIGHT_MAX]`.
    pub fn clamp_window_height(height: f32) -> f32 {
        if height.is_finite() {
            height
                .round()
                .clamp(Self::WINDOW_HEIGHT_MIN, Self::WINDOW_HEIGHT_MAX)
        } else {
            LayoutSpec::WINDOW_HEIGHT
        }
    }

    /// Clamps a user-specified logical hover preview card height to
    /// `[HOVER_PREVIEW_HEIGHT_MIN, HOVER_PREVIEW_HEIGHT_MAX]`.
    pub fn clamp_hover_preview_height(height: f32) -> f32 {
        if height.is_finite() {
            height.round().clamp(
                Self::HOVER_PREVIEW_HEIGHT_MIN,
                Self::HOVER_PREVIEW_HEIGHT_MAX,
            )
        } else {
            240.0
        }
    }

    /// Clamps a user-specified logical slim panel width to `[SLIM_WIDTH_MIN, SLIM_WIDTH_MAX]`.
    pub fn clamp_slim_width(width: f32) -> f32 {
        if width.is_finite() {
            width
                .round()
                .clamp(Self::SLIM_WIDTH_MIN, Self::SLIM_WIDTH_MAX)
        } else {
            LayoutSpec::WINDOW_SLIM_WIDTH
        }
    }

    /// Clamps a user-specified logical dual panel width to `[DUAL_WIDTH_MIN, DUAL_WIDTH_MAX]`.
    pub fn clamp_dual_width(width: f32) -> f32 {
        if width.is_finite() {
            width
                .round()
                .clamp(Self::DUAL_WIDTH_MIN, Self::DUAL_WIDTH_MAX)
        } else {
            LayoutSpec::WINDOW_DUAL_WIDTH
        }
    }

    /// Effective logical slim single-column panel width: honors the user's persisted custom width
    /// and falls back to `scaled_slim_width()` when unset.
    pub fn effective_slim_width(&self) -> f32 {
        match self.remembered_slim_width {
            Some(w) if w.is_finite() => Self::clamp_slim_width(w),
            _ => self.scaled_slim_width(),
        }
    }

    /// Effective logical dual-pane panel width: honors the user's persisted custom width
    /// and falls back to `scaled_dual_width()` when unset.
    pub fn effective_dual_width(&self) -> f32 {
        match self.remembered_dual_width {
            Some(w) if w.is_finite() => Self::clamp_dual_width(w),
            _ => self.scaled_dual_width(),
        }
    }

    /// Effective logical main panel height: honors the user's persisted custom height
    /// (clamped to `[320, 1400]`) and falls back to `scaled_window_height()` when unset.
    pub fn effective_window_height(&self) -> f32 {
        match self.remembered_window_height {
            Some(h) if h.is_finite() => Self::clamp_window_height(h),
            _ => self.scaled_window_height(),
        }
    }

    /// Scaled left list column width in dual-pane mode.
    pub fn scaled_left_list_width(&self) -> f32 {
        (LayoutSpec::LEFT_LIST_WIDTH * self.ui_scale_factor()).round()
    }

    /// Scaled settings sidebar navigation width.
    pub fn scaled_settings_nav_width(&self) -> f32 {
        (LayoutSpec::SETTINGS_NAV_WIDTH * self.ui_scale_factor()).round()
    }

    /// Effective list row height scaling cleanly with `ui_scale_percent`.
    pub fn scaled_list_row_height(&self) -> f32 {
        (LayoutSpec::LIST_ROW_HEIGHT * self.ui_scale_factor()).round()
    }

    /// Effective list row stride (row height + vertical gap).
    pub fn scaled_list_row_stride(&self) -> f32 {
        self.scaled_list_row_height() + (4.0 * self.ui_scale_factor()).round().max(3.0)
    }

    /// Steps the UI scale percentage safely within `[90, 150]`.
    pub fn step_ui_scale(current: u16, delta: i16) -> u16 {
        let next = i32::from(current) + i32::from(delta);
        next.clamp(i32::from(Self::UI_SCALE_MIN), i32::from(Self::UI_SCALE_MAX)) as u16
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_is_valid_and_safe() {
        let cfg = AppConfig::default();
        assert_eq!(cfg.retention.max_days, 30);
        assert_eq!(cfg.retention.max_items, 2000);
        assert!(cfg.ignore_confidential_clipboard);
        assert!(cfg.restore_clipboard_after_autofill);
        assert!(cfg.move_to_top_on_paste);
        assert_eq!(cfg.auto_expire_otp_seconds, 0);
        assert!(cfg.mask_sensitive_preview);
        assert!(!cfg.window_vibrancy);
        assert_eq!(WindowPopupPosition::ALL.len(), 4);
        assert_eq!(
            WindowPopupPosition::FollowCaret.i18n_key(),
            "settings.general.popup_pos_caret"
        );
        assert_eq!(
            WindowPopupPosition::FollowCaret.desc_i18n_key(),
            "settings.general.popup_pos_caret_sub"
        );
        assert_eq!(cfg.ui_scale_percent, 100);
        assert!(cfg.custom_surface_hex.is_none());
        assert!(cfg.custom_accent_hex.is_none());
        assert!(cfg.remembered_window_height.is_none());
        assert_eq!(cfg.effective_window_height(), LayoutSpec::WINDOW_HEIGHT);
    }

    #[test]
    fn effective_window_height_honors_and_clamps_custom_height() {
        let mut cfg = AppConfig::default();
        assert_eq!(cfg.effective_window_height(), 420.0);

        cfg.remembered_window_height = Some(640.0);
        assert_eq!(cfg.effective_window_height(), 640.0);

        cfg.remembered_window_height = Some(180.0);
        assert_eq!(cfg.effective_window_height(), AppConfig::WINDOW_HEIGHT_MIN);

        cfg.remembered_window_height = Some(2600.0);
        assert_eq!(cfg.effective_window_height(), AppConfig::WINDOW_HEIGHT_MAX);

        cfg.remembered_window_height = Some(f32::NAN);
        assert_eq!(cfg.effective_window_height(), cfg.scaled_window_height());

        cfg.remembered_slim_width = Some(412.6);
        assert_eq!(cfg.effective_slim_width(), 413.0);
        cfg.remembered_slim_width = Some(100.0);
        assert_eq!(cfg.effective_slim_width(), AppConfig::SLIM_WIDTH_MIN);
        cfg.remembered_slim_width = Some(999.0);
        assert_eq!(cfg.effective_slim_width(), AppConfig::SLIM_WIDTH_MAX);

        cfg.remembered_dual_width = Some(820.2);
        assert_eq!(cfg.effective_dual_width(), 820.0);
        cfg.remembered_dual_width = Some(300.0);
        assert_eq!(cfg.effective_dual_width(), AppConfig::DUAL_WIDTH_MIN);
        cfg.remembered_dual_width = Some(2000.0);
        assert_eq!(cfg.effective_dual_width(), AppConfig::DUAL_WIDTH_MAX);
    }

    #[test]
    fn ui_scale_clamps_and_scales_window_geometry_proportionally() {
        let mut cfg = AppConfig {
            ui_scale_percent: 125,
            ..Default::default()
        };
        assert_eq!(cfg.scaled_dual_width(), 850.0);
        assert_eq!(cfg.scaled_slim_width(), 410.0);
        assert_eq!(cfg.scaled_window_height(), 525.0);
        assert_eq!(cfg.scaled_list_row_height(), 50.0);

        cfg.ui_scale_percent = 40;
        assert_eq!(cfg.normalized_ui_scale_percent(), AppConfig::UI_SCALE_MIN);
        cfg.ui_scale_percent = 300;
        assert_eq!(cfg.normalized_ui_scale_percent(), AppConfig::UI_SCALE_MAX);
        assert_eq!(AppConfig::step_ui_scale(100, 5), 105);
        assert_eq!(AppConfig::step_ui_scale(150, 5), 150);
        assert_eq!(AppConfig::step_ui_scale(90, -5), 90);
    }
}
