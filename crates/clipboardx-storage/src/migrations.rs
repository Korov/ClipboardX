use clipboardx_model::StorageError;
use rusqlite::Connection;

const HISTORY_SCHEMA_V1: &str = r#"
CREATE TABLE IF NOT EXISTS schema_meta (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS groups (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    name        TEXT NOT NULL UNIQUE,
    color       TEXT,
    sort_order  INTEGER NOT NULL DEFAULT 0,
    created_at  INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS clip_items (
    id               INTEGER PRIMARY KEY AUTOINCREMENT,
    content_hash     TEXT NOT NULL UNIQUE,
    kind             TEXT NOT NULL,
    detected_subtype TEXT NOT NULL DEFAULT 'plain',
    detected_lang    TEXT,
    preview_text     TEXT NOT NULL,
    search_text      TEXT NOT NULL,
    pinyin_index     TEXT NOT NULL DEFAULT '',
    ocr_text         TEXT NOT NULL DEFAULT '',
    alias            TEXT NOT NULL DEFAULT '',
    payload_inline   TEXT,
    blob_ref         TEXT,
    thumb_ref        TEXT,
    meta_json        TEXT NOT NULL DEFAULT '{}',
    source_app_name  TEXT,
    source_app_id    TEXT,
    is_pinned        INTEGER NOT NULL DEFAULT 0,
    group_id         INTEGER REFERENCES groups(id) ON DELETE SET NULL,
    use_count        INTEGER NOT NULL DEFAULT 1,
    byte_size        INTEGER NOT NULL DEFAULT 0,
    created_at       INTEGER NOT NULL,
    updated_at       INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_items_pinned_updated ON clip_items(is_pinned DESC, updated_at DESC);
CREATE INDEX IF NOT EXISTS idx_items_group_updated  ON clip_items(group_id, updated_at DESC);
CREATE INDEX IF NOT EXISTS idx_items_kind           ON clip_items(kind, updated_at DESC);
CREATE INDEX IF NOT EXISTS idx_items_source         ON clip_items(source_app_id);

CREATE VIRTUAL TABLE IF NOT EXISTS clip_items_fts USING fts5(
    search_text,
    alias,
    pinyin_index,
    ocr_text,
    source_app_name,
    content='clip_items',
    content_rowid='id',
    tokenize='unicode61 remove_diacritics 2'
);

CREATE TRIGGER IF NOT EXISTS clip_items_ai AFTER INSERT ON clip_items BEGIN
    INSERT INTO clip_items_fts(rowid, search_text, alias, pinyin_index, ocr_text, source_app_name)
    VALUES (new.id, new.search_text, new.alias, new.pinyin_index, new.ocr_text, COALESCE(new.source_app_name, ''));
END;

CREATE TRIGGER IF NOT EXISTS clip_items_ad AFTER DELETE ON clip_items BEGIN
    INSERT INTO clip_items_fts(clip_items_fts, rowid, search_text, alias, pinyin_index, ocr_text, source_app_name)
    VALUES ('delete', old.id, old.search_text, old.alias, old.pinyin_index, old.ocr_text, COALESCE(old.source_app_name, ''));
END;

CREATE TRIGGER IF NOT EXISTS clip_items_au
AFTER UPDATE OF search_text, alias, pinyin_index, ocr_text, source_app_name ON clip_items BEGIN
    INSERT INTO clip_items_fts(clip_items_fts, rowid, search_text, alias, pinyin_index, ocr_text, source_app_name)
    VALUES ('delete', old.id, old.search_text, old.alias, old.pinyin_index, old.ocr_text, COALESCE(old.source_app_name, ''));
    INSERT INTO clip_items_fts(rowid, search_text, alias, pinyin_index, ocr_text, source_app_name)
    VALUES (new.id, new.search_text, new.alias, new.pinyin_index, new.ocr_text, COALESCE(new.source_app_name, ''));
END;

INSERT OR REPLACE INTO schema_meta(key, value) VALUES ('version', '1');
"#;

const VAULT_SCHEMA_V1: &str = r#"
CREATE TABLE IF NOT EXISTS vault_meta (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS vault_entries (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    title        TEXT NOT NULL,
    username     TEXT NOT NULL,
    password     TEXT NOT NULL,
    note         TEXT NOT NULL DEFAULT '',
    auto_submit  INTEGER NOT NULL DEFAULT 1,
    pinyin_index TEXT NOT NULL DEFAULT '',
    updated_at   INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_vault_updated ON vault_entries(updated_at DESC);

INSERT OR REPLACE INTO vault_meta(key, value) VALUES ('version', '1');
"#;

/// Applies idempotent schema migrations for `history.db` (v1 -> v3).
pub fn migrate_history_db(conn: &Connection) -> Result<(), StorageError> {
    conn.execute_batch(HISTORY_SCHEMA_V1)
        .map_err(|err| StorageError::Database(format!("history migration v1 failed: {err}")))?;
    migrate_history_v2(conn)?;
    migrate_history_v3(conn)
}

/// Lossless v2 migration adding independent top-pin ordering and paste frecency telemetry columns.
fn migrate_history_v2(conn: &Connection) -> Result<(), StorageError> {
    let mut existing_cols = std::collections::BTreeSet::new();
    {
        let mut stmt = conn
            .prepare("PRAGMA table_info(clip_items)")
            .map_err(|err| StorageError::Database(format!("inspect clip_items schema: {err}")))?;
        let rows = stmt
            .query_map([], |row| row.get::<_, String>(1))
            .map_err(|err| StorageError::Database(format!("read clip_items columns: {err}")))?;
        for col in rows {
            existing_cols.insert(col.map_err(|err| StorageError::Database(err.to_string()))?);
        }
    }

    let additions = [
        (
            "pin_order",
            "ALTER TABLE clip_items ADD COLUMN pin_order INTEGER",
        ),
        (
            "paste_count",
            "ALTER TABLE clip_items ADD COLUMN paste_count INTEGER NOT NULL DEFAULT 0",
        ),
        (
            "last_pasted_at",
            "ALTER TABLE clip_items ADD COLUMN last_pasted_at INTEGER",
        ),
        (
            "paste_apps_json",
            "ALTER TABLE clip_items ADD COLUMN paste_apps_json TEXT NOT NULL DEFAULT '{}'",
        ),
    ];

    for (col_name, ddl) in additions {
        if !existing_cols.contains(col_name) {
            conn.execute_batch(ddl).map_err(|err| {
                StorageError::Database(format!("history migration v2 add {col_name} failed: {err}"))
            })?;
        }
    }

    conn.execute_batch(
        r#"
        CREATE INDEX IF NOT EXISTS idx_items_pin_order
            ON clip_items(pin_order ASC)
            WHERE pin_order IS NOT NULL;
        CREATE INDEX IF NOT EXISTS idx_items_last_pasted
            ON clip_items(last_pasted_at DESC);
        DROP TRIGGER IF EXISTS clip_items_au;
        CREATE TRIGGER clip_items_au
        AFTER UPDATE OF search_text, alias, pinyin_index, ocr_text, source_app_name ON clip_items BEGIN
            INSERT INTO clip_items_fts(clip_items_fts, rowid, search_text, alias, pinyin_index, ocr_text, source_app_name)
            VALUES ('delete', old.id, old.search_text, old.alias, old.pinyin_index, old.ocr_text, COALESCE(old.source_app_name, ''));
            INSERT INTO clip_items_fts(rowid, search_text, alias, pinyin_index, ocr_text, source_app_name)
            VALUES (new.id, new.search_text, new.alias, new.pinyin_index, new.ocr_text, COALESCE(new.source_app_name, ''));
        END;
        INSERT OR REPLACE INTO schema_meta(key, value) VALUES ('version', '2');
        "#,
    )
    .map_err(|err| StorageError::Database(format!("history migration v2 indexes failed: {err}")))?;

    Ok(())
}

/// Separates persistent list ordering from content timestamps and expiration.
fn migrate_history_v3(conn: &Connection) -> Result<(), StorageError> {
    let tx = conn
        .unchecked_transaction()
        .map_err(|err| StorageError::Database(format!("history migration v3 begin: {err}")))?;
    let has_sort_at: bool = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('clip_items') WHERE name = 'sort_at')",
            [],
            |row| row.get(0),
        )
        .map_err(|err| StorageError::Database(format!("inspect sort_at column: {err}")))?;
    if !has_sort_at {
        tx.execute_batch(
            "ALTER TABLE clip_items ADD COLUMN sort_at INTEGER NOT NULL DEFAULT 0;
             UPDATE clip_items SET sort_at = updated_at;",
        )
        .map_err(|err| StorageError::Database(format!("history migration v3 backfill: {err}")))?;
    }
    tx.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_items_sort_at ON clip_items(sort_at DESC);
         CREATE INDEX IF NOT EXISTS idx_items_list_order
             ON clip_items((pin_order IS NULL), pin_order, sort_at DESC, id DESC);
         INSERT OR REPLACE INTO schema_meta(key, value) VALUES ('version', '3');",
    )
    .map_err(|err| StorageError::Database(format!("history migration v3 indexes: {err}")))?;
    tx.commit()
        .map_err(|err| StorageError::Database(format!("history migration v3 commit: {err}")))
}

/// Applies initial schema migrations for `vault.db`.
pub fn migrate_vault_db(conn: &Connection) -> Result<(), StorageError> {
    conn.execute_batch(VAULT_SCHEMA_V1)
        .map_err(|err| StorageError::Database(format!("vault migration failed: {err}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v3_backfills_v2_order_and_preserves_later_moves_on_reopen()
    -> Result<(), Box<dyn std::error::Error>> {
        let conn = Connection::open_in_memory()?;
        conn.execute_batch(HISTORY_SCHEMA_V1)?;
        migrate_history_v2(&conn)?;
        conn.execute_batch(
            "INSERT INTO clip_items (content_hash, kind, preview_text, search_text, created_at, updated_at)
             VALUES ('old', 'text', 'old', 'old', 100, 100),
                    ('new', 'text', 'new', 'new', 200, 200);
             UPDATE clip_items SET pin_order = 1 WHERE content_hash = 'new';",
        )?;
        migrate_history_db(&conn)?;
        let rows: Vec<(i64, i64, Option<i64>)> = conn
            .prepare("SELECT updated_at, sort_at, pin_order FROM clip_items ORDER BY id")?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
            .collect::<Result<_, _>>()?;
        assert_eq!(rows, vec![(100, 100, None), (200, 200, Some(1))]);

        conn.execute(
            "UPDATE clip_items SET sort_at = 300 WHERE content_hash = 'old'",
            [],
        )?;
        migrate_history_db(&conn)?;
        let moved: i64 = conn.query_row(
            "SELECT sort_at FROM clip_items WHERE content_hash = 'old'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(moved, 300);
        let version: String = conn.query_row(
            "SELECT value FROM schema_meta WHERE key = 'version'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(version, "3");
        Ok(())
    }
}
