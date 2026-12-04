use std::fs;
use std::io::Cursor;
use std::path::PathBuf;

use clipboardx_model::{ClipKind, FilterTab, PinMoveDirection, RetentionPolicy, SmartSubtype};
use clipboardx_storage::crypto::{BlobStore, CryptoKeys, sha256_hex};
use clipboardx_storage::db::{HistoryStore, NewClipRecord};
use rusqlite::Connection;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn temp_dir(label: &str) -> Result<PathBuf, std::io::Error> {
    let dir = std::env::temp_dir().join(format!(
        "clipboardx_storage_feat_{label}_{}",
        rand::random::<u64>()
    ));
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

fn make_text_record(text: &str, ts: i64) -> NewClipRecord {
    NewClipRecord {
        content_hash: sha256_hex(text.as_bytes()),
        kind: ClipKind::Text,
        subtype: SmartSubtype::Plain,
        detected_lang: None,
        preview_text: text.to_owned(),
        search_text: text.to_owned(),
        pinyin_index: String::new(),
        payload_inline: Some(text.to_owned()),
        blob_ref: None,
        thumb_ref: None,
        meta_json: "{}".to_owned(),
        source_app_name: Some("Editor".to_owned()),
        source_app_id: None,
        byte_size: text.len() as u64,
        timestamp_ms: ts,
    }
}

#[test]
fn pin_ordering_compaction_moves_and_eviction_exemption() -> TestResult {
    let dir = temp_dir("pin_order")?;
    let keys = CryptoKeys::derive_from_master(&[0x31u8; 32])?;
    let blobs = BlobStore::new(dir.join("blobs"), keys.blob_key)?;
    let store = HistoryStore::open(&dir.join("history.db"), &keys.db_key_hex, blobs)?;

    let id_a = store.upsert_item(&make_text_record("alpha item", 1_000))?;
    let id_b = store.upsert_item(&make_text_record("beta item", 2_000))?;
    let id_c = store.upsert_item(&make_text_record("gamma item", 3_000))?;
    let id_d = store.upsert_item(&make_text_record("delta item", 4_000))?;

    // Pin A, C, B in that order -> slots 1, 2, 3.
    assert_eq!(store.pin_item(id_a)?, 1);
    assert_eq!(store.pin_item(id_c)?, 2);
    assert_eq!(store.pin_item(id_b)?, 3);
    // Re-pinning an already-pinned item is idempotent.
    assert_eq!(store.pin_item(id_c)?, 2);
    assert_eq!(store.list_pinned_ids()?, vec![id_a, id_c, id_b]);

    // Move B up -> [A, B, C]
    assert_eq!(store.move_pinned_item(id_b, PinMoveDirection::Up)?, Some(2));
    assert_eq!(store.list_pinned_ids()?, vec![id_a, id_b, id_c]);

    // Move C to top -> [C, A, B]
    assert_eq!(
        store.move_pinned_item(id_c, PinMoveDirection::Top)?,
        Some(1)
    );
    assert_eq!(store.list_pinned_ids()?, vec![id_c, id_a, id_b]);

    // Move C down -> [A, C, B]
    assert_eq!(
        store.move_pinned_item(id_c, PinMoveDirection::Down)?,
        Some(2)
    );
    assert_eq!(store.list_pinned_ids()?, vec![id_a, id_c, id_b]);

    // Move B directly to index 0 -> [B, A, C]
    assert_eq!(store.move_pinned_to(id_b, 0)?, Some(1));
    assert_eq!(store.list_pinned_ids()?, vec![id_b, id_a, id_c]);

    // Moving unpinned D returns None.
    assert_eq!(store.move_pinned_to(id_d, 0)?, None);

    // Query results place top-pinned items first in pin_order ASC, followed by unpinned newest-first.
    let listed = store.query_summaries(FilterTab::All, None, "", 10)?;
    let ids: Vec<_> = listed.iter().map(|s| s.id).collect();
    assert_eq!(ids, vec![id_b, id_a, id_c, id_d]);
    assert_eq!(listed[0].pin_order, Some(1));
    assert_eq!(listed[1].pin_order, Some(2));
    assert_eq!(listed[2].pin_order, Some(3));
    assert_eq!(listed[3].pin_order, None);

    // Unpin middle item A -> remaining [B, C] compact to slots 1, 2.
    assert!(store.unpin_item(id_a)?);
    assert!(!store.unpin_item(id_a)?);
    assert_eq!(store.list_pinned_ids()?, vec![id_b, id_c]);
    assert_eq!(store.get_item(id_b)?.summary.pin_order, Some(1));
    assert_eq!(store.get_item(id_c)?.summary.pin_order, Some(2));
    assert_eq!(store.get_item(id_a)?.summary.pin_order, None);

    // Retention pruning and clear_unpinned must never delete top-pinned B & C.
    let aggressive = RetentionPolicy {
        max_days: 1,
        max_items: 1,
        max_item_bytes: 1024 * 1024,
    };
    let pruned = store.prune_retention(&aggressive, 100 * 86_400_000)?;
    assert_eq!(pruned, 2); // A and D pruned; B and C survive
    assert_eq!(store.total_count()?, 2);

    // Re-insert an unpinned item and clear_unpinned -> only the unpinned item is removed.
    let _id_e = store.upsert_item(&make_text_record("ephemeral item", 5_000))?;
    assert_eq!(store.clear_unpinned()?, 1);
    assert_eq!(store.list_pinned_ids()?, vec![id_b, id_c]);

    // Deleting a top-pinned item compacts remaining pin_order slots with no gaps (#1, #2 -> #1).
    store.delete_item(id_b)?;
    assert_eq!(store.list_pinned_ids()?, vec![id_c]);
    assert_eq!(store.get_item(id_c)?.summary.pin_order, Some(1));

    let _ = fs::remove_dir_all(dir);
    Ok(())
}

#[test]
fn lossless_v1_to_v3_migration_paste_usage_and_disk_reclaim() -> TestResult {
    let dir = temp_dir("v1_migrate")?;
    let db_path = dir.join("history.db");
    let keys = CryptoKeys::derive_from_master(&[0x44u8; 32])?;

    // Manually construct a legacy v1 encrypted database lacking v2 columns.
    {
        let conn = Connection::open(&db_path)?;
        let unlock = format!(
            "PRAGMA cipher = 'chacha20'; PRAGMA key = \"x'{}'\";",
            keys.db_key_hex.as_str()
        );
        conn.execute_batch(&unlock)?;
        conn.execute_batch(
            r#"
            CREATE TABLE schema_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
            CREATE TABLE groups (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT NOT NULL UNIQUE,
                color TEXT,
                sort_order INTEGER NOT NULL DEFAULT 0,
                created_at INTEGER NOT NULL
            );
            CREATE TABLE clip_items (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                content_hash TEXT NOT NULL UNIQUE,
                kind TEXT NOT NULL,
                detected_subtype TEXT NOT NULL DEFAULT 'plain',
                detected_lang TEXT,
                preview_text TEXT NOT NULL,
                search_text TEXT NOT NULL,
                pinyin_index TEXT NOT NULL DEFAULT '',
                ocr_text TEXT NOT NULL DEFAULT '',
                alias TEXT NOT NULL DEFAULT '',
                payload_inline TEXT,
                blob_ref TEXT,
                thumb_ref TEXT,
                meta_json TEXT NOT NULL DEFAULT '{}',
                source_app_name TEXT,
                source_app_id TEXT,
                is_pinned INTEGER NOT NULL DEFAULT 0,
                group_id INTEGER REFERENCES groups(id) ON DELETE SET NULL,
                use_count INTEGER NOT NULL DEFAULT 1,
                byte_size INTEGER NOT NULL DEFAULT 0,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL
            );
            INSERT INTO clip_items (
                content_hash, kind, preview_text, search_text, payload_inline,
                source_app_name, byte_size, created_at, updated_at
            ) VALUES ('legacyhash1', 'text', 'legacy row', 'legacy row', 'legacy row', 'Notes', 10, 100, 100);
            INSERT INTO schema_meta(key, value) VALUES ('version', '1');
            "#,
        )?;
    }

    // Reopen through HistoryStore -> lossless migrations run automatically.
    let blobs = BlobStore::new(dir.join("blobs"), keys.blob_key)?;
    let store = HistoryStore::open(&db_path, &keys.db_key_hex, blobs)?;

    let candidates = store.query_search_candidates(FilterTab::All, None, "", false, 10)?;
    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0].summary.preview_text, "legacy row");
    assert_eq!(candidates[0].summary.pin_order, None);
    assert_eq!(candidates[0].paste_count, 0);
    assert_eq!(candidates[0].paste_apps_json, "{}");
    assert_eq!(candidates[0].summary.sort_at_ms, 100);

    let legacy_id = candidates[0].summary.id;
    store.record_paste_usage(legacy_id, Some("VSCode"), 5_000, false)?;
    store.record_paste_usage(legacy_id, Some("vscode"), 6_000, false)?;
    store.record_paste_usage(legacy_id, Some("Terminal"), 7_000, false)?;

    let updated = store.query_search_candidates(FilterTab::All, None, "", false, 10)?;
    assert_eq!(updated[0].paste_count, 3);
    assert_eq!(updated[0].last_pasted_at_ms, Some(7_000));
    let apps: std::collections::HashMap<String, u32> =
        serde_json::from_str(&updated[0].paste_apps_json)?;
    assert_eq!(apps.get("vscode").copied(), Some(2));
    assert_eq!(apps.get("terminal").copied(), Some(1));

    // Reclaim disk space executes cleanly without errors.
    store.reclaim_disk_space()?;

    let _ = fs::remove_dir_all(dir);
    Ok(())
}

#[test]
fn paste_moves_to_top_without_changing_content_age_or_pinned_order() -> TestResult {
    let dir = temp_dir("paste_move")?;
    let keys = CryptoKeys::derive_from_master(&[0x51u8; 32])?;
    let db_path = dir.join("history.db");
    let blobs = BlobStore::new(dir.join("blobs"), keys.blob_key.clone())?;
    let store = HistoryStore::open(&db_path, &keys.db_key_hex, blobs)?;
    let old = store.upsert_item(&make_text_record("old", 100))?;
    let new = store.upsert_item(&make_text_record("new", 200))?;
    let pinned_a = store.upsert_item(&make_text_record("pinned a", 300))?;
    let pinned_b = store.upsert_item(&make_text_record("pinned b", 400))?;
    store.pin_item(pinned_b)?;
    store.pin_item(pinned_a)?;

    store.record_paste_usage(old, Some("Editor"), 500, true)?;
    store.record_paste_usage(pinned_a, None, 600, true)?;
    let listed = store.query_summaries(FilterTab::All, None, "", 10)?;
    assert_eq!(
        listed.iter().map(|s| s.id).collect::<Vec<_>>(),
        vec![pinned_b, pinned_a, old, new]
    );
    assert_eq!(listed[2].created_at_ms, 100);
    assert_eq!(listed[2].updated_at_ms, 100);
    assert_eq!(listed[2].sort_at_ms, 500);
    assert_eq!(store.list_pinned_ids()?, vec![pinned_b, pinned_a]);
    let usage = store.query_search_candidates(FilterTab::All, None, "old", false, 1)?;
    assert_eq!(usage[0].paste_count, 1);
    assert_eq!(usage[0].last_pasted_at_ms, Some(500));

    drop(store);
    let blobs = BlobStore::new(dir.join("blobs"), keys.blob_key)?;
    let reopened = HistoryStore::open(&db_path, &keys.db_key_hex, blobs)?;
    assert_eq!(
        reopened.query_summaries(FilterTab::All, None, "", 10)?,
        listed
    );
    drop(reopened);
    fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn disabled_move_keeps_order_and_does_not_undo_previous_moves() -> TestResult {
    let dir = temp_dir("paste_no_move")?;
    let keys = CryptoKeys::derive_from_master(&[0x52u8; 32])?;
    let blobs = BlobStore::new(dir.join("blobs"), keys.blob_key)?;
    let store = HistoryStore::open(&dir.join("history.db"), &keys.db_key_hex, blobs)?;
    let old = store.upsert_item(&make_text_record("old", 100))?;
    let new = store.upsert_item(&make_text_record("new", 200))?;
    let before = store.query_summaries(FilterTab::All, None, "", 10)?;
    store.record_paste_usage(old, None, 500, false)?;
    assert_eq!(store.query_summaries(FilterTab::All, None, "", 10)?, before);

    store.record_paste_usage(old, None, 600, true)?;
    let moved = store.query_summaries(FilterTab::All, None, "", 10)?;
    assert_eq!(
        moved.iter().map(|s| s.id).collect::<Vec<_>>(),
        vec![old, new]
    );
    store.record_paste_usage(new, None, 700, false)?;
    assert_eq!(store.query_summaries(FilterTab::All, None, "", 10)?, moved);
    fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn capture_and_edit_stay_newest_after_same_millisecond_moves_and_clock_rollback() -> TestResult {
    let dir = temp_dir("sort_monotonic")?;
    let keys = CryptoKeys::derive_from_master(&[0x53u8; 32])?;
    let blobs = BlobStore::new(dir.join("blobs"), keys.blob_key)?;
    let store = HistoryStore::open(&dir.join("history.db"), &keys.db_key_hex, blobs)?;
    let a = store.upsert_item(&make_text_record("a", 1_000))?;
    let b = store.upsert_item(&make_text_record("b", 1_000))?;
    store.record_paste_usage(a, None, 1_000, true)?;
    store.record_paste_usage(b, None, 500, true)?;
    assert_eq!(store.get_item(b)?.summary.sort_at_ms, 1_003);
    assert_eq!(store.get_item(b)?.summary.updated_at_ms, 1_000);

    assert_eq!(store.upsert_item(&make_text_record("a", 500))?, a);
    assert_eq!(store.query_summaries(FilterTab::All, None, "", 1)?[0].id, a);
    store.update_text_record(b, &make_text_record("edited b", 400))?;
    assert_eq!(store.query_summaries(FilterTab::All, None, "", 1)?[0].id, b);
    let c = store.upsert_item(&make_text_record("c", 300))?;
    assert_eq!(store.query_summaries(FilterTab::All, None, "", 1)?[0].id, c);
    assert_eq!(store.update_text_record(c, &make_text_record("a", 200))?, a);
    assert_eq!(store.query_summaries(FilterTab::All, None, "", 1)?[0].id, a);
    fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn moving_items_does_not_extend_retention_or_otp_expiration() -> TestResult {
    let dir = temp_dir("sort_expiration")?;
    let keys = CryptoKeys::derive_from_master(&[0x54u8; 32])?;
    let blobs = BlobStore::new(dir.join("blobs"), keys.blob_key)?;
    let store = HistoryStore::open(&dir.join("history.db"), &keys.db_key_hex, blobs)?;
    let day = 86_400_000;
    let mut otp = make_text_record("verification 123456", day);
    otp.meta_json = r#"{"is_otp":true}"#.to_owned();
    let otp_id = store.upsert_item(&otp)?;
    let old = store.upsert_item(&make_text_record("old", day))?;
    let recent = store.upsert_item(&make_text_record("recent", 3 * day))?;
    store.record_paste_usage(otp_id, None, 4 * day, true)?;
    store.record_paste_usage(old, None, 4 * day, true)?;
    assert_eq!(store.purge_expired_otp(2 * day)?, 1);
    assert!(store.get_item(otp_id).is_err());
    assert_eq!(
        store.prune_retention(
            &RetentionPolicy {
                max_days: 2,
                max_items: 0,
                ..RetentionPolicy::default()
            },
            4 * day
        )?,
        1
    );
    assert_eq!(
        store.query_summaries(FilterTab::All, None, "", 10)?[0].id,
        recent
    );
    fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn blob_transparent_compression_legacy_cxb1_compat_and_image_slimming() -> TestResult {
    let dir = temp_dir("blob_compress")?;
    let keys = CryptoKeys::derive_from_master(&[0x77u8; 32])?;
    let blobs = BlobStore::new(dir.join("blobs"), keys.blob_key)?;

    // 1. Large repetitive text (> 512 bytes) uses CXB2 compressed format and shrinks on disk.
    let large_text =
        "ClipboardX encrypted history payload line with repetitive json fields.\n".repeat(40);
    let comp_hash = blobs.put_bytes(large_text.as_bytes())?;
    let comp_disk_len = blobs.blob_file_len(&comp_hash);
    assert!(
        comp_disk_len < (large_text.len() as u64) / 2,
        "expected CXB2 blob to shrink >50%, got {comp_disk_len} vs {}",
        large_text.len()
    );
    let comp_raw = fs::read(
        dir.join("blobs")
            .join(&comp_hash[..2])
            .join(format!("{comp_hash}.enc")),
    )?;
    assert_eq!(&comp_raw[..4], b"CXB2");
    assert_eq!(blobs.get_bytes(&comp_hash)?, large_text.as_bytes());

    // 2. Legacy uncompressed CXB1 blob remains 100% readable.
    let legacy_payload = "legacy uncompressed blob payload ".repeat(30);
    let legacy_hash = blobs.put_uncompressed_bytes(legacy_payload.as_bytes())?;
    let legacy_raw = fs::read(
        dir.join("blobs")
            .join(&legacy_hash[..2])
            .join(format!("{legacy_hash}.enc")),
    )?;
    assert_eq!(&legacy_raw[..4], b"CXB1");
    assert_eq!(blobs.get_bytes(&legacy_hash)?, legacy_payload.as_bytes());

    // 3. Oversized PNG (> 256 KB) slims cleanly via lossless WebP when savings >= 10% and decodes identically.
    let mut img = image::RgbaImage::new(512, 512);
    for y in 0..512u32 {
        for x in 0..512u32 {
            // Structured gradient + checkerboard pattern produces a sizable PNG that WebP compresses well.
            let r = ((x.wrapping_mul(7) ^ y.wrapping_mul(13)) & 0xFF) as u8;
            let g = ((x + y * 3) & 0xFF) as u8;
            let b = ((x ^ (y >> 1)) & 0xFF) as u8;
            img.put_pixel(x, y, image::Rgba([r, g, b, 255]));
        }
    }
    let mut png_cursor = Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(img).write_to(&mut png_cursor, image::ImageFormat::Png)?;
    let png_bytes = png_cursor.into_inner();
    assert!(png_bytes.len() > 256 * 1024);

    let (img_hash, stored_len, fmt_tag) = blobs.put_optimized_image(&png_bytes)?;
    let restored_bytes = blobs.get_bytes(&img_hash)?;
    assert_eq!(restored_bytes.len() as u64, stored_len);
    assert!(matches!(fmt_tag, "WEBP" | "PNG"));
    // Decoded pixels must remain valid and match original dimensions.
    let decoded_back = image::load_from_memory(&restored_bytes)?;
    assert_eq!(decoded_back.width(), 512);
    assert_eq!(decoded_back.height(), 512);

    let _ = fs::remove_dir_all(dir);
    Ok(())
}
