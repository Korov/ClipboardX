use std::fmt;

use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, ZeroizeOnDrop};

/// Strongly typed clipboard history item ID to prevent raw integer mix-ups.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ClipItemId(pub i64);

/// Strongly typed custom group ID.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct GroupId(pub i64);

/// Strongly typed account vault entry ID.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct VaultEntryId(pub i64);

impl fmt::Display for ClipItemId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "clip:{}", self.0)
    }
}

impl fmt::Display for GroupId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "group:{}", self.0)
    }
}

impl fmt::Display for VaultEntryId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "vault:{}", self.0)
    }
}

/// Primary clipboard payload category.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClipKind {
    Text,
    RichText,
    Image,
    Files,
}

impl ClipKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::RichText => "rich_text",
            Self::Image => "image",
            Self::Files => "files",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "text" => Some(Self::Text),
            "rich_text" => Some(Self::RichText),
            "image" => Some(Self::Image),
            "files" => Some(Self::Files),
            _ => None,
        }
    }
}

/// Geek smart-detected content subtype assigned by `clipboardx-core`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SmartSubtype {
    #[default]
    Plain,
    Color,
    Url,
    Json,
    Code,
    Timestamp,
    Base64,
    Jwt,
}

impl SmartSubtype {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Plain => "plain",
            Self::Color => "color",
            Self::Url => "url",
            Self::Json => "json",
            Self::Code => "code",
            Self::Timestamp => "timestamp",
            Self::Base64 => "base64",
            Self::Jwt => "jwt",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw {
            "color" => Self::Color,
            "url" => Self::Url,
            "json" => Self::Json,
            "code" => Self::Code,
            "timestamp" => Self::Timestamp,
            "base64" => Self::Base64,
            "jwt" => Self::Jwt,
            _ => Self::Plain,
        }
    }

    /// Short badge label rendered inside the 22x22 left icon tile.
    pub const fn badge_glyph(self, kind: ClipKind) -> &'static str {
        match kind {
            ClipKind::Image => "IMG",
            ClipKind::Files => "DIR",
            ClipKind::RichText => "RTF",
            ClipKind::Text => match self {
                Self::Plain => "TXT",
                Self::Color => "CLR",
                Self::Url => "URL",
                Self::Json => "{}",
                Self::Code => "</>",
                Self::Timestamp => "TS",
                Self::Base64 => "B64",
                Self::Jwt => "JWT",
            },
        }
    }
}

/// Top filter strip tabs (SSOT driving dual-pane, slim-pane, and search query prefixes).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum FilterTab {
    #[default]
    All,
    Accounts,
    Text,
    Image,
    Code,
    Color,
    Files,
    Favorites,
}

impl FilterTab {
    /// Full filter tab list for the dual-pane layout.
    pub const ALL_FULL: &'static [Self] = &[
        Self::All,
        Self::Favorites,
        Self::Accounts,
        Self::Text,
        Self::Image,
        Self::Code,
        Self::Color,
        Self::Files,
    ];

    /// Compact filter tab list for the slim and default tab strip.
    pub const ALL_SLIM: &'static [Self] = &[
        Self::All,
        Self::Favorites,
        Self::Accounts,
        Self::Text,
        Self::Image,
        Self::Code,
    ];

    pub const fn i18n_key(self) -> &'static str {
        match self {
            Self::All => "filter.all",
            Self::Accounts => "filter.accounts",
            Self::Text => "filter.text",
            Self::Image => "filter.image",
            Self::Code => "filter.code",
            Self::Color => "filter.color",
            Self::Files => "filter.files",
            Self::Favorites => "filter.favorites",
        }
    }
}

/// Raw payload captured from the OS clipboard.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClipboardPayload {
    Text {
        plain: String,
    },
    RichText {
        plain: String,
        html: Option<String>,
        rtf: Option<String>,
    },
    Image {
        png_bytes: Vec<u8>,
        width: u32,
        height: u32,
    },
    Files {
        paths: Vec<String>,
    },
}

impl ClipboardPayload {
    pub const fn kind(&self) -> ClipKind {
        match self {
            Self::Text { .. } => ClipKind::Text,
            Self::RichText { .. } => ClipKind::RichText,
            Self::Image { .. } => ClipKind::Image,
            Self::Files { .. } => ClipKind::Files,
        }
    }
}

/// Captured clipboard event with source application metadata and timestamp.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapturedClipboardEvent {
    pub payload: ClipboardPayload,
    pub source_app_name: Option<String>,
    pub source_app_id: Option<String>,
    pub captured_at_ms: i64,
}

/// Custom collection group; grouped items are exempt from automatic retention eviction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Group {
    pub id: GroupId,
    pub name: String,
    pub color: Option<String>,
    pub sort_order: i32,
    pub created_at_ms: i64,
}

/// Lightweight history item projection used for 40px virtualized list rows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipSummary {
    pub id: ClipItemId,
    pub content_hash: String,
    pub kind: ClipKind,
    pub subtype: SmartSubtype,
    pub detected_lang: Option<String>,
    pub preview_text: String,
    pub alias: String,
    pub ocr_text: String,
    pub thumb_ref: Option<String>,
    pub source_app_name: Option<String>,
    pub is_pinned: bool,
    /// Independent top-pin slot order (`1, 2, 3, ...`) orthogonal to `is_pinned` favorites.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pin_order: Option<i64>,
    pub group_id: Option<GroupId>,
    pub use_count: u32,
    pub byte_size: u64,
    pub meta_json: String,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    /// List ordering only; independent of content timestamps and expiration.
    #[serde(default)]
    pub sort_at_ms: i64,
    /// Optional context snippet around a deep full-text or regex match beyond `preview_text`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub match_snippet: Option<String>,
}

impl ClipSummary {
    /// Returns whether this item is pinned to the top slot list (independent of favorites).
    pub const fn is_top_pinned(&self) -> bool {
        self.pin_order.is_some()
    }
}

/// Relative move action for reordering independently top-pinned clipboard entries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PinMoveDirection {
    Up,
    Down,
    Top,
}

/// Zero-dependency semantic tags detected on plain/rich text payloads by `clipboardx-core`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SemanticKind {
    Cron,
    TrackingUrl,
    IpAddress,
    Cidr,
    Sql,
    Curl,
    Email,
    OtpCode,
    SensitiveCredential,
}

impl SemanticKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Cron => "cron",
            Self::TrackingUrl => "tracking_url",
            Self::IpAddress => "ip_address",
            Self::Cidr => "cidr",
            Self::Sql => "sql",
            Self::Curl => "curl",
            Self::Email => "email",
            Self::OtpCode => "otp_code",
            Self::SensitiveCredential => "sensitive_credential",
        }
    }
}

/// Human-readable bilingual explanation for a validated 5-field Cron expression.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CronDescription {
    pub expression: String,
    pub zh_cn: String,
    pub en_us: String,
}

/// Detected sensitive credential metadata with masked preview and Shannon entropy score.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SensitiveMatch {
    pub label: String,
    pub masked_preview: String,
    pub entropy: f64,
}

/// Lightweight structured semantic enrichment attached to inspected clipboard text.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct SemanticInsights {
    pub tags: Vec<SemanticKind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cron: Option<CronDescription>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cleaned_url: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub stripped_tracking_params: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub otp_code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sensitive: Option<SensitiveMatch>,
}

impl SemanticInsights {
    pub fn is_empty(&self) -> bool {
        self.tags.is_empty()
            && self.cron.is_none()
            && self.cleaned_url.is_none()
            && self.otp_code.is_none()
            && self.sensitive.is_none()
    }

    pub fn is_sensitive(&self) -> bool {
        self.sensitive.is_some()
    }

    pub fn is_otp(&self) -> bool {
        self.otp_code.is_some()
    }
}

/// Full history item loaded on demand for right-pane preview and paste write-back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipItem {
    pub summary: ClipSummary,
    pub full_text: String,
    pub payload_inline: Option<String>,
    pub blob_ref: Option<String>,
}

/// Lightweight account credential card stored in the separate encrypted `vault.db`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
pub struct VaultEntry {
    #[zeroize(skip)]
    pub id: VaultEntryId,
    pub title: String,
    pub username: String,
    pub password: String,
    pub note: String,
    pub auto_submit: bool,
    pub pinyin_index: String,
    #[zeroize(skip)]
    pub updated_at_ms: i64,
}

/// Input draft for creating or updating a vault entry.
#[derive(Debug, Clone, PartialEq, Eq, Zeroize, ZeroizeOnDrop)]
pub struct VaultEntryDraft {
    pub title: String,
    pub username: String,
    pub password: String,
    pub note: String,
    pub auto_submit: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clip_kind_roundtrip() {
        for kind in [
            ClipKind::Text,
            ClipKind::RichText,
            ClipKind::Image,
            ClipKind::Files,
        ] {
            assert_eq!(ClipKind::parse(kind.as_str()), Some(kind));
        }
        assert_eq!(ClipKind::parse("unknown"), None);
    }

    #[test]
    fn filter_tabs_cover_full_and_slim_modes() {
        assert_eq!(FilterTab::ALL_FULL.len(), 8);
        assert_eq!(FilterTab::ALL_SLIM.len(), 6);
        assert_eq!(FilterTab::ALL_FULL[1], FilterTab::Favorites);
        assert_eq!(FilterTab::ALL_SLIM[1], FilterTab::Favorites);
    }
}
