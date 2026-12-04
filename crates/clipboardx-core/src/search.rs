use std::collections::HashMap;
use std::ops::Range;
use std::time::{SystemTime, UNIX_EPOCH};

use clipboardx_model::{ClipKind, ClipSummary, FilterTab, SmartSubtype};
use clipboardx_storage::SearchCandidate;
use nucleo_matcher::pattern::{AtomKind, CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher, Utf32Str};
use regex::Regex;

/// Runtime ranking context for hybrid frecency + foreground-app contextual search fusion.
#[derive(Debug, Clone, Copy, Default)]
pub struct SearchContext<'a> {
    pub active_app: Option<&'a str>,
    pub now_ms: i64,
}

/// Structured search query extracted from raw user search bar input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedQuery {
    pub type_filter: Option<FilterTab>,
    pub app_filter: Option<String>,
    pub regex_pattern: Option<String>,
    pub free_text: String,
}

impl ParsedQuery {
    /// Returns whether the user entered any active search keyword, regex, or filter prefix.
    pub fn has_filters(&self) -> bool {
        self.type_filter.is_some()
            || self.app_filter.is_some()
            || self.regex_pattern.is_some()
            || !self.free_text.is_empty()
    }
}

/// Parses optional search prefixes (`type:image`, `app:editor`, `/regex/`) out of `raw`.
pub fn parse_query(raw: &str) -> ParsedQuery {
    let trimmed = raw.trim();
    if trimmed.len() >= 2 && trimmed.starts_with('/') && trimmed.ends_with('/') {
        return ParsedQuery {
            type_filter: None,
            app_filter: None,
            regex_pattern: Some(trimmed[1..trimmed.len() - 1].to_owned()),
            free_text: String::new(),
        };
    }

    let mut type_filter = None;
    let mut app_filter = None;
    let mut free_tokens = Vec::new();

    for token in trimmed.split_whitespace() {
        if let Some(val) = token.strip_prefix("type:") {
            match val.to_ascii_lowercase().as_str() {
                "text" => type_filter = Some(FilterTab::Text),
                "image" | "img" => type_filter = Some(FilterTab::Image),
                "code" | "json" | "jwt" => type_filter = Some(FilterTab::Code),
                "color" | "hex" => type_filter = Some(FilterTab::Color),
                "files" | "file" | "dir" => type_filter = Some(FilterTab::Files),
                "favorites" | "favorite" | "fav" | "star" | "starred" => {
                    type_filter = Some(FilterTab::Favorites)
                }
                "account" | "accounts" | "vault" => type_filter = Some(FilterTab::Accounts),
                _ => free_tokens.push(token),
            }
        } else if let Some(val) = token.strip_prefix("app:")
            && !val.is_empty()
        {
            app_filter = Some(val.to_lowercase());
        } else {
            free_tokens.push(token);
        }
    }

    ParsedQuery {
        type_filter,
        app_filter,
        regex_pattern: None,
        free_text: free_tokens.join(" "),
    }
}

/// Evaluates full search candidates (including complete `search_text` and `pinyin_index`),
/// ranking exact/alias/title/body/pinyin/OCR/fuzzy hits with frecency decay and keeping
/// independently top-pinned items pinned at the top.
pub fn filter_and_rank_candidates(
    candidates: Vec<SearchCandidate>,
    parsed: &ParsedQuery,
) -> Vec<ClipSummary> {
    let sys_now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    let max_cand_ts = candidates
        .iter()
        .map(|c| {
            c.last_pasted_at_ms
                .unwrap_or(c.summary.updated_at_ms)
                .max(c.summary.updated_at_ms)
        })
        .max()
        .unwrap_or(sys_now_ms);
    let now_ms = sys_now_ms.max(max_cand_ts);
    filter_and_rank_candidates_with_context(
        candidates,
        parsed,
        SearchContext {
            active_app: None,
            now_ms,
        },
    )
}

/// Evaluates full search candidates with hybrid ranking fusion:
/// - Independent top-pinned items (`pin_order.is_some()`) always remain pinned at the top
///   in ascending `pin_order`.
/// - Field priority: alias (备注) > title/first-line (标题) > body (正文) > pinyin > OCR.
/// - Exact and prefix match boosts on alias/title/body/pinyin.
/// - Frecency boost (`ln(paste_count + 1) * 0.5^(age_hours / 72)`).
/// - Gentle contextual boost when `ctx.active_app` matches source app or prior paste destinations.
pub fn filter_and_rank_candidates_with_context(
    candidates: Vec<SearchCandidate>,
    parsed: &ParsedQuery,
    ctx: SearchContext<'_>,
) -> Vec<ClipSummary> {
    let regex = parsed
        .regex_pattern
        .as_deref()
        .and_then(|pat| Regex::new(pat).ok());
    if parsed.regex_pattern.is_some() && regex.is_none() {
        return Vec::new();
    }

    let mut filtered: Vec<SearchCandidate> = candidates
        .into_iter()
        .filter_map(|mut cand| {
            if let Some(tab) = parsed.type_filter
                && !matches_filter_tab(&cand.summary, tab)
            {
                return None;
            }
            if let Some(app_sub) = &parsed.app_filter {
                let matches_app = cand
                    .summary
                    .source_app_name
                    .as_deref()
                    .is_some_and(|name| name.to_lowercase().contains(app_sub));
                if !matches_app {
                    return None;
                }
            }
            if let Some(re) = &regex {
                let in_alias = re.is_match(&cand.summary.alias);
                let in_preview = re.is_match(&cand.summary.preview_text);
                let in_ocr = re.is_match(&cand.summary.ocr_text);
                if in_alias || in_preview || in_ocr {
                    return Some(cand);
                }
                if let Some(mat) = re.find(&cand.search_text) {
                    cand.summary.match_snippet = Some(extract_byte_window_snippet(
                        &cand.search_text,
                        mat.start(),
                        mat.end(),
                    ));
                    return Some(cand);
                }
                return None;
            }
            Some(cand)
        })
        .collect();

    if parsed.free_text.is_empty() {
        filtered.sort_by(|a, b| {
            compare_pin_order(&a.summary, &b.summary)
                .then_with(|| b.summary.sort_at_ms.cmp(&a.summary.sort_at_ms))
                .then_with(|| b.summary.id.0.cmp(&a.summary.id.0))
        });
        return filtered.into_iter().map(|c| c.summary).collect();
    }

    let query_lower = parsed.free_text.trim().to_lowercase();
    let tokens_lower: Vec<String> = query_lower
        .split_whitespace()
        .filter(|t| !t.is_empty())
        .map(str::to_owned)
        .collect();
    let active_app_lower = ctx
        .active_app
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase);

    let mut matcher = Matcher::new(Config::DEFAULT);
    let pattern = Pattern::new(
        &parsed.free_text,
        CaseMatching::Ignore,
        Normalization::Smart,
        AtomKind::Fuzzy,
    );
    let min_fuzzy_only_score = (parsed.free_text.chars().count() as i64 * 18).max(32);

    let mut buf = Vec::new();
    let mut scored: Vec<(i64, ClipSummary)> = filtered
        .drain(..)
        .filter_map(|mut cand| {
            let alias_l = cand.summary.alias.trim().to_lowercase();
            let title_l =
                extract_title_line(&cand.search_text, &cand.summary.preview_text).to_lowercase();
            let preview_l = cand.summary.preview_text.to_lowercase();
            let full_l = cand.search_text.to_lowercase();
            let pinyin_l = cand.pinyin_index.to_lowercase();
            let ocr_l = cand.summary.ocr_text.to_lowercase();
            let app_l = cand
                .summary
                .source_app_name
                .as_deref()
                .unwrap_or("")
                .to_lowercase();

            let mut all_tokens_direct = true;
            let mut any_alias = false;
            let mut any_title = false;
            let mut any_preview = false;
            let mut any_deep = false;
            let mut any_pinyin = false;
            let mut any_ocr = false;
            let mut any_app = false;
            let mut deep_token: Option<&str> = None;

            for tok in &tokens_lower {
                let hit_alias = !alias_l.is_empty() && alias_l.contains(tok);
                let hit_title = !title_l.is_empty() && title_l.contains(tok);
                let hit_preview = preview_l.contains(tok);
                let hit_full = full_l.contains(tok);
                let hit_pinyin = !pinyin_l.is_empty() && pinyin_l.contains(tok);
                let hit_ocr = !ocr_l.is_empty() && ocr_l.contains(tok);
                let hit_app = !app_l.is_empty() && app_l.contains(tok);

                if !(hit_alias
                    || hit_title
                    || hit_preview
                    || hit_full
                    || hit_pinyin
                    || hit_ocr
                    || hit_app)
                {
                    all_tokens_direct = false;
                    break;
                }
                any_alias |= hit_alias;
                any_title |= hit_title;
                any_preview |= hit_preview;
                if hit_full && !hit_preview {
                    any_deep = true;
                    if deep_token.is_none() {
                        deep_token = Some(tok.as_str());
                    }
                }
                any_pinyin |= hit_pinyin;
                any_ocr |= hit_ocr;
                any_app |= hit_app;
            }

            let haystack = format!(
                "{} {} {} {} {}",
                cand.summary.alias,
                cand.summary.preview_text,
                cand.pinyin_index,
                cand.summary.ocr_text,
                cand.summary.source_app_name.as_deref().unwrap_or("")
            );
            let fuzzy_score = pattern
                .score(Utf32Str::new(&haystack, &mut buf), &mut matcher)
                .map(i64::from);

            let base_score = if all_tokens_direct {
                let mut s = fuzzy_score.unwrap_or(80);
                // Field priority: alias (备注) > title (标题) > body (正文) > pinyin > OCR
                if any_alias {
                    s += 2_800;
                    s += exact_or_prefix_bonus(&alias_l, &query_lower, 900, 500);
                }
                if any_title {
                    s += 1_500;
                    s += exact_or_prefix_bonus(&title_l, &query_lower, 500, 320);
                }
                if any_preview {
                    s += 900;
                    s += exact_or_prefix_bonus(&preview_l, &query_lower, 260, 180);
                } else if any_deep {
                    s += 720;
                    if let Some(tok) = deep_token {
                        cand.summary.match_snippet =
                            find_case_insensitive_snippet(&cand.search_text, tok);
                    }
                }
                if any_pinyin {
                    s += 680;
                    s += exact_or_prefix_bonus(&pinyin_l, &query_lower, 200, 140);
                }
                if any_ocr {
                    s += 520;
                    s += exact_or_prefix_bonus(&ocr_l, &query_lower, 160, 100);
                    if !any_preview && cand.summary.match_snippet.is_none() {
                        cand.summary.match_snippet =
                            find_case_insensitive_snippet(&cand.summary.ocr_text, &tokens_lower[0]);
                    }
                }
                if any_app {
                    s += 360;
                }
                s
            } else {
                let fs = fuzzy_score?;
                if fs < min_fuzzy_only_score {
                    return None;
                }
                fs
            };

            let frecency_boost = compute_frecency_boost(
                cand.paste_count,
                cand.summary.use_count,
                cand.last_pasted_at_ms.unwrap_or(cand.summary.updated_at_ms),
                ctx.now_ms,
            );
            let app_context_boost = compute_active_app_boost(
                active_app_lower.as_deref(),
                &app_l,
                &cand.paste_apps_json,
            );

            Some((
                base_score + frecency_boost + app_context_boost,
                cand.summary,
            ))
        })
        .collect();

    scored.sort_by(|a, b| {
        compare_pin_order(&a.1, &b.1)
            .then_with(|| b.0.cmp(&a.0))
            .then_with(|| b.1.sort_at_ms.cmp(&a.1.sort_at_ms))
            .then_with(|| b.1.id.0.cmp(&a.1.id.0))
    });
    scored.into_iter().map(|(_, item)| item).collect()
}

fn compare_pin_order(a: &ClipSummary, b: &ClipSummary) -> std::cmp::Ordering {
    a.pin_order
        .is_none()
        .cmp(&b.pin_order.is_none())
        .then_with(|| a.pin_order.cmp(&b.pin_order))
}

fn extract_title_line<'a>(search_text: &'a str, preview_text: &'a str) -> &'a str {
    search_text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_else(|| preview_text.trim())
}

fn exact_or_prefix_bonus(
    field_lower: &str,
    query_lower: &str,
    exact_bonus: i64,
    prefix_bonus: i64,
) -> i64 {
    if field_lower.is_empty() || query_lower.is_empty() {
        return 0;
    }
    if field_lower == query_lower {
        exact_bonus
    } else if field_lower.starts_with(query_lower) {
        prefix_bonus
    } else if field_lower
        .split_whitespace()
        .any(|word| word.starts_with(query_lower))
    {
        prefix_bonus / 2
    } else {
        0
    }
}

/// Computes `ln(paste_count + 1) * exp_decay(age_hours)` scaled to a gentle tie-breaking boost.
fn compute_frecency_boost(
    paste_count: u32,
    use_count: u32,
    reference_ts_ms: i64,
    now_ms: i64,
) -> i64 {
    const HALF_LIFE_HOURS: f64 = 72.0;
    let age_hours = (now_ms.saturating_sub(reference_ts_ms).max(0) as f64) / 3_600_000.0;
    let decay = 0.5_f64.powf(age_hours / HALF_LIFE_HOURS);
    if paste_count > 0 {
        let freq = (f64::from(paste_count) + 1.0).ln();
        (freq * decay * 180.0).round() as i64
    } else if use_count > 1 {
        let freq = (f64::from(use_count)).ln();
        (freq * decay * 35.0).round().min(45.0) as i64
    } else {
        0
    }
}

/// Computes a gentle contextual relevance boost when the foreground app matches either
/// the source application or past paste targets recorded in `paste_apps_json`.
fn compute_active_app_boost(
    active_app_lower: Option<&str>,
    source_app_lower: &str,
    paste_apps_json: &str,
) -> i64 {
    let Some(active) = active_app_lower else {
        return 0;
    };
    let mut boost = 0i64;
    if !source_app_lower.is_empty()
        && (source_app_lower == active
            || source_app_lower.contains(active)
            || active.contains(source_app_lower))
    {
        boost += 55;
    }
    if paste_apps_json.len() > 2
        && let Ok(map) = serde_json::from_str::<HashMap<String, u32>>(paste_apps_json)
    {
        let mut matched_count = 0u32;
        for (app_key, count) in map {
            if app_key == active || app_key.contains(active) || active.contains(&app_key) {
                matched_count = matched_count.saturating_add(count);
            }
        }
        if matched_count > 0 {
            let app_boost = ((f64::from(matched_count) + 1.0).ln() * 90.0)
                .round()
                .min(180.0) as i64;
            boost += app_boost;
        }
    }
    boost
}

/// Computes strictly ordered, non-overlapping UTF-8 byte ranges in `text` matching `raw_query`
/// (supports `/regex/` and multi-token case-insensitive free text) for UI highlight spans.
pub fn highlight_match_ranges(text: &str, raw_query: &str) -> Vec<Range<usize>> {
    if text.is_empty() || raw_query.trim().is_empty() {
        return Vec::new();
    }
    let parsed = parse_query(raw_query);
    let mut raw_ranges = Vec::new();

    if let Some(pat) = &parsed.regex_pattern {
        if let Ok(re) = Regex::new(pat) {
            for mat in re.find_iter(text) {
                if mat.start() < mat.end() {
                    raw_ranges.push(mat.start()..mat.end());
                }
            }
        }
        return merge_ranges(raw_ranges);
    }

    let tokens: Vec<&str> = parsed
        .free_text
        .split_whitespace()
        .filter(|t| !t.is_empty())
        .collect();
    if tokens.is_empty() {
        return Vec::new();
    }

    let char_offsets: Vec<(usize, char)> = text.char_indices().collect();
    let lower_chars: Vec<char> = char_offsets
        .iter()
        .map(|(_, c)| c.to_lowercase().next().unwrap_or(*c))
        .collect();

    for tok in tokens {
        let needle: Vec<char> = tok
            .chars()
            .map(|c| c.to_lowercase().next().unwrap_or(c))
            .collect();
        let n_len = needle.len();
        if n_len == 0 || n_len > lower_chars.len() {
            continue;
        }
        let mut idx = 0;
        while idx + n_len <= lower_chars.len() {
            if lower_chars[idx..idx + n_len] == needle[..] {
                let byte_start = char_offsets[idx].0;
                let byte_end = if idx + n_len < char_offsets.len() {
                    char_offsets[idx + n_len].0
                } else {
                    text.len()
                };
                if byte_start < byte_end {
                    raw_ranges.push(byte_start..byte_end);
                }
                idx += n_len;
            } else {
                idx += 1;
            }
        }
    }

    merge_ranges(raw_ranges)
}

fn merge_ranges(mut ranges: Vec<Range<usize>>) -> Vec<Range<usize>> {
    if ranges.is_empty() {
        return ranges;
    }
    ranges.sort_by(|a, b| a.start.cmp(&b.start).then_with(|| a.end.cmp(&b.end)));
    let mut merged: Vec<Range<usize>> = Vec::with_capacity(ranges.len());
    for r in ranges {
        if let Some(last) = merged.last_mut()
            && r.start <= last.end
        {
            last.end = last.end.max(r.end);
        } else {
            merged.push(r);
        }
    }
    merged
}

fn find_case_insensitive_snippet(haystack: &str, needle_lower: &str) -> Option<String> {
    let ranges = highlight_match_ranges(haystack, needle_lower);
    let first = ranges.first()?;
    Some(extract_byte_window_snippet(
        haystack,
        first.start,
        first.end,
    ))
}

fn extract_byte_window_snippet(text: &str, match_start: usize, match_end: usize) -> String {
    let before = text[..match_start]
        .chars()
        .rev()
        .take(24)
        .collect::<Vec<_>>();
    let prefix_truncated = text[..match_start].chars().count() > 24;
    let prefix: String = before.into_iter().rev().collect();

    let matched = &text[match_start..match_end];
    let after: String = text[match_end..].chars().take(36).collect();
    let suffix_truncated = text[match_end..].chars().count() > 36;

    let mut out = String::new();
    if prefix_truncated {
        out.push('…');
    }
    out.push_str(prefix.trim_start());
    out.push_str(matched);
    out.push_str(after.trim_end());
    if suffix_truncated {
        out.push('…');
    }
    out.replace(['\r', '\n'], " ")
}

fn matches_filter_tab(item: &ClipSummary, tab: FilterTab) -> bool {
    match tab {
        FilterTab::All | FilterTab::Accounts => true,
        FilterTab::Text => matches!(item.kind, ClipKind::Text | ClipKind::RichText),
        FilterTab::Image => item.kind == ClipKind::Image,
        FilterTab::Code => matches!(
            item.subtype,
            SmartSubtype::Code | SmartSubtype::Json | SmartSubtype::Jwt
        ),
        FilterTab::Color => item.subtype == SmartSubtype::Color,
        FilterTab::Files => item.kind == ClipKind::Files,
        FilterTab::Favorites => item.is_pinned,
    }
}

#[cfg(test)]
mod tests {
    use clipboardx_model::ClipItemId;

    use super::*;

    fn sample_candidate(id: i64, preview: &str, full: &str, pinyin: &str) -> SearchCandidate {
        SearchCandidate {
            summary: ClipSummary {
                id: ClipItemId(id),
                content_hash: format!("h{id}"),
                kind: ClipKind::Text,
                subtype: SmartSubtype::Plain,
                detected_lang: None,
                preview_text: preview.to_owned(),
                alias: String::new(),
                ocr_text: String::new(),
                thumb_ref: None,
                source_app_name: Some("Editor".to_owned()),
                is_pinned: false,
                pin_order: None,
                group_id: None,
                use_count: 1,
                byte_size: full.len() as u64,
                meta_json: "{}".to_owned(),
                created_at_ms: id,
                updated_at_ms: id,
                sort_at_ms: id,
                match_snippet: None,
            },
            search_text: full.to_owned(),
            pinyin_index: pinyin.to_owned(),
            paste_count: 0,
            last_pasted_at_ms: None,
            paste_apps_json: "{}".to_owned(),
        }
    }

    #[test]
    fn default_ranking_uses_list_order_independently_of_content_time() {
        let mut old = sample_candidate(1, "old", "old", "");
        old.summary.sort_at_ms = 10;
        let new = sample_candidate(2, "new", "new", "");
        let mut pinned = sample_candidate(3, "pinned", "pinned", "");
        pinned.summary.pin_order = Some(1);
        let ranked = filter_and_rank_candidates(vec![new, old, pinned], &parse_query(""));
        assert_eq!(
            ranked.iter().map(|s| s.id.0).collect::<Vec<_>>(),
            vec![3, 1, 2]
        );
        assert_eq!(ranked[1].updated_at_ms, 1);
    }

    #[test]
    fn parses_type_app_and_regex_queries() {
        let q1 = parse_query("type:image app:browser banner");
        assert_eq!(q1.type_filter, Some(FilterTab::Image));
        assert_eq!(q1.app_filter.as_deref(), Some("browser"));
        assert_eq!(q1.free_text, "banner");

        let q2 = parse_query("/^#[0-9a-fA-F]{6}$/");
        assert_eq!(q2.regex_pattern.as_deref(), Some("^#[0-9a-fA-F]{6}$"));
        assert!(q2.free_text.is_empty());

        for alias in [
            "type:favorites",
            "type:favorite",
            "type:fav",
            "type:star",
            "type:starred",
        ] {
            let q_fav = parse_query(alias);
            assert_eq!(q_fav.type_filter, Some(FilterTab::Favorites));
            assert!(q_fav.has_filters());
        }
        assert!(!parse_query("   ").has_filters());
    }

    #[test]
    fn retains_pinyin_matches_and_deep_full_text_matches_beyond_240_chars() {
        let c_pinyin = sample_candidate(
            1,
            "跨平台离线剪贴板",
            "跨平台离线剪贴板",
            "kptlxjtb kuapingtailixianjiantieban",
        );
        let long_prefix = "a".repeat(320);
        let full_long = format!("{long_prefix} NEEDLE_DEEP_TOKEN_42 trailing context");
        let c_deep = sample_candidate(2, &long_prefix[..240], &full_long, "");
        let c_noise = sample_candidate(
            3,
            "completely unrelated line",
            "completely unrelated line",
            "",
        );

        // 1. Pinyin initials search must retain Chinese entry instead of dropping it
        let res_py = filter_and_rank_candidates(
            vec![c_pinyin.clone(), c_noise.clone()],
            &parse_query("jtb"),
        );
        assert_eq!(res_py.len(), 1);
        assert_eq!(res_py[0].id, ClipItemId(1));

        // 2. Deep full-text search (>240 chars) must match and populate `match_snippet`
        let res_deep = filter_and_rank_candidates(
            vec![c_deep.clone(), c_noise],
            &parse_query("needle_deep_token_42"),
        );
        assert_eq!(res_deep.len(), 1);
        assert_eq!(res_deep[0].id, ClipItemId(2));
        assert!(
            res_deep[0]
                .match_snippet
                .as_deref()
                .is_some_and(|s| s.contains("NEEDLE_DEEP_TOKEN_42"))
        );

        // 3. Regex search scans full `search_text`
        let res_re = filter_and_rank_candidates(vec![c_deep], &parse_query("/DEEP_TOKEN_\\d+/"));
        assert_eq!(res_re.len(), 1);
    }

    #[test]
    fn highlight_ranges_respect_utf8_boundaries_and_merge_overlaps() {
        let text = "中文 Rust 剪贴板 RUST 测试";
        let ranges = highlight_match_ranges(text, "rust 剪贴");
        assert_eq!(ranges.len(), 3);
        for r in &ranges {
            assert!(text.is_char_boundary(r.start));
            assert!(text.is_char_boundary(r.end));
        }
        assert_eq!(&text[ranges[0].clone()], "Rust");
        assert_eq!(&text[ranges[1].clone()], "剪贴");
        assert_eq!(&text[ranges[2].clone()], "RUST");
    }
}
