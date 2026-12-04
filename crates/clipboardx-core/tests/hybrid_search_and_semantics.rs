use std::fs;
use std::path::PathBuf;

use clipboardx_core::search::{
    SearchContext, filter_and_rank_candidates_with_context, parse_query,
};
use clipboardx_core::{CbxArchive, ClipboardService};
use clipboardx_model::{
    AppConfig, CapturedClipboardEvent, ClipItemId, ClipKind, ClipSummary, ClipboardPayload,
    FilterTab, SmartSubtype,
};
use clipboardx_storage::{BlobStore, HistoryStore, SearchCandidate};
use zeroize::Zeroizing;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn make_service(name: &str) -> Result<(PathBuf, ClipboardService), Box<dyn std::error::Error>> {
    let dir = std::env::temp_dir().join(format!(
        "clipboardx_core_feat_{name}_{}",
        std::process::id()
    ));
    if dir.exists() {
        fs::remove_dir_all(&dir)?;
    }
    fs::create_dir_all(&dir)?;
    let key_hex = "0102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f20";
    let blobs = BlobStore::new(dir.join("blobs"), Zeroizing::new([0x29; 32]))?;
    let store = HistoryStore::open(&dir.join("history.db"), key_hex, blobs)?;
    Ok((dir, ClipboardService::new(store)))
}

fn candidate(
    id: i64,
    alias: &str,
    preview: &str,
    full: &str,
    ocr: &str,
    source_app: &str,
) -> SearchCandidate {
    SearchCandidate {
        summary: ClipSummary {
            id: ClipItemId(id),
            content_hash: format!("hash_{id}"),
            kind: ClipKind::Text,
            subtype: SmartSubtype::Plain,
            detected_lang: None,
            preview_text: preview.to_owned(),
            alias: alias.to_owned(),
            ocr_text: ocr.to_owned(),
            thumb_ref: None,
            source_app_name: Some(source_app.to_owned()),
            is_pinned: false,
            pin_order: None,
            group_id: None,
            use_count: 1,
            byte_size: full.len() as u64,
            meta_json: "{}".to_owned(),
            created_at_ms: 10_000,
            updated_at_ms: 10_000,
            sort_at_ms: 10_000,
            match_snippet: None,
        },
        search_text: full.to_owned(),
        pinyin_index: String::new(),
        paste_count: 0,
        last_pasted_at_ms: None,
        paste_apps_json: "{}".to_owned(),
    }
}

#[test]
fn hybrid_ranking_respects_pin_priority_field_weights_frecency_and_active_app() {
    let now_ms = 1_000_000_000i64;

    // 1. Field priority: Alias > Title > Body > OCR (all equal timestamps/frecency)
    let c_ocr = candidate(1, "", "screenshot", "screenshot", "deploy pipeline", "App");
    let c_body = candidate(
        2,
        "",
        "intro line and deploy token",
        "intro line\nsecond line with deploy token",
        "",
        "App",
    );
    let c_title = candidate(
        3,
        "",
        "deploy checklist",
        "deploy checklist\nbody",
        "",
        "App",
    );
    let c_alias = candidate(4, "deploy", "random snippet", "random snippet", "", "App");
    let mut c_pinned = candidate(5, "", "deploy pinned", "deploy pinned", "", "App");
    c_pinned.summary.pin_order = Some(1);

    let ranked = filter_and_rank_candidates_with_context(
        vec![c_ocr, c_body, c_title, c_alias, c_pinned],
        &parse_query("deploy"),
        SearchContext {
            active_app: None,
            now_ms,
        },
    );
    let ids: Vec<i64> = ranked.iter().map(|s| s.id.0).collect();
    assert_eq!(ids, vec![5, 4, 3, 2, 1]);

    // 2. Frecency: frequently & recently pasted item outranks stale unused item with same match quality
    let mut c_stale = candidate(10, "", "cargo build", "cargo build", "", "Terminal");
    c_stale.paste_count = 1;
    c_stale.last_pasted_at_ms = Some(now_ms - 14 * 86_400_000);

    let mut c_hot = candidate(
        11,
        "",
        "cargo build --release",
        "cargo build --release",
        "",
        "Terminal",
    );
    c_hot.paste_count = 15;
    c_hot.last_pasted_at_ms = Some(now_ms - 60_000);

    let ranked_frec = filter_and_rank_candidates_with_context(
        vec![c_stale, c_hot],
        &parse_query("cargo"),
        SearchContext {
            active_app: None,
            now_ms,
        },
    );
    assert_eq!(ranked_frec[0].id, ClipItemId(11));

    // 3. Active app context gently promotes items previously pasted into that foreground app
    let mut c_vscode = candidate(
        20,
        "",
        "docker compose up",
        "docker compose up",
        "",
        "Notes",
    );
    c_vscode.paste_count = 2;
    c_vscode.last_pasted_at_ms = Some(now_ms - 1_000);
    c_vscode.paste_apps_json = r#"{"vscode":5}"#.to_owned();

    let mut c_other = candidate(
        21,
        "",
        "docker compose down",
        "docker compose down",
        "",
        "Notes",
    );
    c_other.paste_count = 2;
    c_other.last_pasted_at_ms = Some(now_ms - 1_000);
    c_other.paste_apps_json = r#"{"slack":5}"#.to_owned();

    let ranked_ctx = filter_and_rank_candidates_with_context(
        vec![c_other, c_vscode],
        &parse_query("docker"),
        SearchContext {
            active_app: Some("VSCode"),
            now_ms,
        },
    );
    assert_eq!(ranked_ctx[0].id, ClipItemId(20));
}

#[test]
fn moved_history_survives_candidate_limit_and_business_ranking() -> TestResult {
    let (dir, svc) = make_service("move_to_top")?;
    let cfg = AppConfig::default();
    let mut ids = Vec::new();
    for timestamp in 1..=6 {
        let id = svc
            .ingest_event(
                CapturedClipboardEvent {
                    payload: ClipboardPayload::Text {
                        plain: format!("history item {timestamp}"),
                    },
                    source_app_name: Some("Editor".to_owned()),
                    source_app_id: None,
                    captured_at_ms: timestamp * 1_000,
                },
                &cfg,
            )?
            .ok_or("expected history item")?;
        ids.push(id);
    }
    svc.record_paste_usage(ids[0], Some("Editor"), true)?;
    let listed = svc.query_summaries(FilterTab::All, None, "", false, 1)?;
    assert_eq!(listed[0].id, ids[0]);
    assert_eq!(listed[0].updated_at_ms, 1_000);
    svc.record_paste_usage(ids[1], None, false)?;
    assert_eq!(
        svc.query_summaries(FilterTab::All, None, "", false, 1)?,
        listed
    );
    fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn ingestion_enriches_semantics_masks_secrets_and_auto_expires_otps() -> TestResult {
    let (dir, svc) = make_service("semantics_otp")?;
    let cfg = AppConfig {
        auto_expire_otp_seconds: 300,
        mask_sensitive_preview: true,
        ..Default::default()
    };

    // 1. Sensitive token gets masked in preview_text while preserving full_text & metadata.
    let secret_token = "ghp_AbCdEfGhIjKlMnOpQrStUvWxYz1234567890";
    let Some(secret_id) = svc.ingest_event(
        CapturedClipboardEvent {
            payload: ClipboardPayload::Text {
                plain: secret_token.to_owned(),
            },
            source_app_name: Some("Browser".to_owned()),
            source_app_id: None,
            captured_at_ms: 10_000,
        },
        &cfg,
    )?
    else {
        return Err("expected secret item".into());
    };
    let secret_item = svc.get_item(secret_id)?;
    assert!(secret_item.summary.preview_text.contains("••••"));
    assert!(!secret_item.summary.preview_text.contains("IjKlMn"));
    assert_eq!(secret_item.full_text, secret_token);
    let secret_meta: serde_json::Value = serde_json::from_str(&secret_item.summary.meta_json)?;
    assert_eq!(secret_meta["is_sensitive"].as_bool(), Some(true));

    // 2. Cron + Tracking URL store structured insights in meta_json.
    let Some(cron_id) = svc.ingest_event(
        CapturedClipboardEvent {
            payload: ClipboardPayload::Text {
                plain: "0 9 * * 1-5".to_owned(),
            },
            source_app_name: Some("Terminal".to_owned()),
            source_app_id: None,
            captured_at_ms: 11_000,
        },
        &cfg,
    )?
    else {
        return Err("expected cron item".into());
    };
    let cron_meta: serde_json::Value =
        serde_json::from_str(&svc.get_item(cron_id)?.summary.meta_json)?;
    assert!(
        cron_meta["cron_zh"]
            .as_str()
            .is_some_and(|s| s.contains("09:00"))
    );

    let Some(url_id) = svc.ingest_event(
        CapturedClipboardEvent {
            payload: ClipboardPayload::Text {
                plain: "https://example.com/p?id=7&utm_source=x&igsh=abc".to_owned(),
            },
            source_app_name: Some("Browser".to_owned()),
            source_app_id: None,
            captured_at_ms: 12_000,
        },
        &cfg,
    )?
    else {
        return Err("expected url item".into());
    };
    let url_meta: serde_json::Value =
        serde_json::from_str(&svc.get_item(url_id)?.summary.meta_json)?;
    assert_eq!(
        url_meta["cleaned_url"].as_str(),
        Some("https://example.com/p?id=7")
    );

    // 3. OTP auto-burn deletes expired OTPs while sparing fresh or pinned OTPs.
    let Some(old_otp_id) = svc.ingest_event(
        CapturedClipboardEvent {
            payload: ClipboardPayload::Text {
                plain: "验证码 482910".to_owned(),
            },
            source_app_name: Some("Messages".to_owned()),
            source_app_id: None,
            captured_at_ms: 100_000,
        },
        &cfg,
    )?
    else {
        return Err("expected old otp".into());
    };
    let Some(pinned_otp_id) = svc.ingest_event(
        CapturedClipboardEvent {
            payload: ClipboardPayload::Text {
                plain: "739204".to_owned(),
            },
            source_app_name: Some("Messages".to_owned()),
            source_app_id: None,
            captured_at_ms: 100_000,
        },
        &cfg,
    )?
    else {
        return Err("expected pinned otp".into());
    };
    svc.pin_item(pinned_otp_id)?;

    let Some(fresh_otp_id) = svc.ingest_event(
        CapturedClipboardEvent {
            payload: ClipboardPayload::Text {
                plain: "619042".to_owned(),
            },
            source_app_name: Some("Messages".to_owned()),
            source_app_id: None,
            captured_at_ms: 500_000,
        },
        &cfg,
    )?
    else {
        return Err("expected fresh otp".into());
    };

    // At t = 600_000 with TTL = 300s (cutoff = 300_000): only old_otp_id expires.
    assert_eq!(
        svc.purge_expired_otp_at(cfg.auto_expire_otp_seconds, 600_000)?,
        1
    );
    assert!(svc.get_item(old_otp_id).is_err());
    assert!(svc.get_item(pinned_otp_id).is_ok());
    assert!(svc.get_item(fresh_otp_id).is_ok());

    let _ = fs::remove_dir_all(dir);
    Ok(())
}

#[test]
fn cbx_archive_preserves_pin_order_and_deserializes_legacy_summary_without_pin_order() -> TestResult
{
    let (src_dir, src_svc) = make_service("cbx_pin_src")?;
    let (dst_dir, dst_svc) = make_service("cbx_pin_dst")?;
    let cbx_path = src_dir.join("pinned_order.cbx");
    let cfg = AppConfig::default();

    let Some(id1) = src_svc.ingest_event(
        CapturedClipboardEvent {
            payload: ClipboardPayload::Text {
                plain: "pinned-first".to_owned(),
            },
            source_app_name: None,
            source_app_id: None,
            captured_at_ms: 1_000,
        },
        &cfg,
    )?
    else {
        return Err("expected id1".into());
    };
    let Some(id2) = src_svc.ingest_event(
        CapturedClipboardEvent {
            payload: ClipboardPayload::Text {
                plain: "pinned-second".to_owned(),
            },
            source_app_name: None,
            source_app_id: None,
            captured_at_ms: 2_000,
        },
        &cfg,
    )?
    else {
        return Err("expected id2".into());
    };
    src_svc.pin_item(id2)?;
    src_svc.pin_item(id1)?;

    CbxArchive::export_to_path(&cbx_path, src_svc.store(), None, None)?;
    CbxArchive::import_from_path(&cbx_path, dst_svc.store(), None, None)?;

    let restored = dst_svc.query_summaries(FilterTab::All, None, "", false, 10)?;
    assert_eq!(restored.len(), 2);
    assert_eq!(restored[0].preview_text, "pinned-second");
    assert_eq!(restored[0].pin_order, Some(1));
    assert_eq!(restored[1].preview_text, "pinned-first");
    assert_eq!(restored[1].pin_order, Some(2));

    // Legacy ClipSummary JSON without `pin_order` deserializes cleanly to `None`.
    let legacy_json = r#"{
        "id": 9,
        "content_hash": "abc",
        "kind": "text",
        "subtype": "plain",
        "detected_lang": null,
        "preview_text": "old",
        "alias": "",
        "ocr_text": "",
        "thumb_ref": null,
        "source_app_name": null,
        "is_pinned": false,
        "group_id": null,
        "use_count": 1,
        "byte_size": 3,
        "meta_json": "{}",
        "created_at_ms": 1,
        "updated_at_ms": 1
    }"#;
    let parsed_legacy: ClipSummary = serde_json::from_str(legacy_json)?;
    assert_eq!(parsed_legacy.pin_order, None);

    let _ = fs::remove_dir_all(src_dir);
    let _ = fs::remove_dir_all(dst_dir);
    Ok(())
}

#[test]
fn oversized_png_slims_to_webp_at_rest_but_load_payload_returns_lossless_png() -> TestResult {
    let (dir, svc) = make_service("png_webp_roundtrip")?;
    let cfg = AppConfig::default();

    // Build a >256KB PNG with structured gradient + pattern that compresses well into lossless WebP.
    let mut img = image::RgbaImage::new(512, 512);
    for y in 0..512u32 {
        for x in 0..512u32 {
            let r = ((x.wrapping_mul(7) ^ y.wrapping_mul(13)) & 0xFF) as u8;
            let g = ((x + y * 3) & 0xFF) as u8;
            let b = ((x ^ (y >> 1)) & 0xFF) as u8;
            img.put_pixel(x, y, image::Rgba([r, g, b, 255]));
        }
    }
    let original_rgba = img.clone().into_raw();
    let mut png_cursor = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(img).write_to(&mut png_cursor, image::ImageFormat::Png)?;
    let png_bytes = png_cursor.into_inner();
    assert!(png_bytes.len() > 256 * 1024);

    let Some(img_id) = svc.ingest_event(
        CapturedClipboardEvent {
            payload: ClipboardPayload::Image {
                png_bytes,
                width: 512,
                height: 512,
            },
            source_app_name: Some("SnippingTool".to_owned()),
            source_app_id: None,
            captured_at_ms: 42_000,
        },
        &cfg,
    )?
    else {
        return Err("expected image item to be inserted".into());
    };

    let stored_item = svc.get_item(img_id)?;
    let meta: serde_json::Value = serde_json::from_str(&stored_item.summary.meta_json)?;
    assert_eq!(meta["format"].as_str(), Some("WEBP"));

    // Downstream paste/OCR/drag contract: load_payload_for_paste MUST return valid PNG bytes with identical pixels.
    let loaded = svc.load_payload_for_paste(img_id, false)?;
    match loaded {
        ClipboardPayload::Image {
            png_bytes: out_png,
            width,
            height,
        } => {
            assert_eq!(width, 512);
            assert_eq!(height, 512);
            assert!(
                out_png.starts_with(b"\x89PNG\r\n\x1A\n"),
                "expected valid PNG magic header from load_payload_for_paste"
            );
            let decoded_rgba = image::load_from_memory(&out_png)?.to_rgba8().into_raw();
            assert_eq!(decoded_rgba, original_rgba);
        }
        other => return Err(format!("expected Image payload, got {other:?}").into()),
    }

    let _ = fs::remove_dir_all(dir);
    Ok(())
}
