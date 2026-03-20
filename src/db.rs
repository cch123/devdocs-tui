use anyhow::Result;
use rusqlite::{params, Connection};
use serde::Serialize;

pub fn init_db(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS installed_docs (
            slug TEXT PRIMARY KEY,
            name TEXT NOT NULL,
            version TEXT,
            release TEXT,
            mtime INTEGER
        );

        CREATE TABLE IF NOT EXISTS entries (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            doc_slug TEXT NOT NULL,
            name TEXT NOT NULL,
            path TEXT NOT NULL,
            entry_type TEXT,
            FOREIGN KEY (doc_slug) REFERENCES installed_docs(slug)
        );

        CREATE INDEX IF NOT EXISTS idx_entries_doc ON entries(doc_slug);
        CREATE INDEX IF NOT EXISTS idx_entries_name ON entries(name);

        CREATE VIRTUAL TABLE IF NOT EXISTS entries_fts USING fts5(
            name, doc_slug, entry_type,
            content=entries,
            content_rowid=id,
            tokenize='unicode61 remove_diacritics 2'
        );

        CREATE TRIGGER IF NOT EXISTS entries_ai AFTER INSERT ON entries BEGIN
            INSERT INTO entries_fts(rowid, name, doc_slug, entry_type)
            VALUES (new.id, new.name, new.doc_slug, new.entry_type);
        END;

        CREATE TRIGGER IF NOT EXISTS entries_ad AFTER DELETE ON entries BEGIN
            INSERT INTO entries_fts(entries_fts, rowid, name, doc_slug, entry_type)
            VALUES ('delete', old.id, old.name, old.doc_slug, old.entry_type);
        END;
        ",
    )?;
    Ok(())
}

#[derive(Serialize)]
pub struct InstalledDoc {
    pub slug: String,
    pub name: String,
    pub version: Option<String>,
}

pub fn get_installed_docs(conn: &Connection) -> Result<Vec<InstalledDoc>> {
    let mut stmt = conn.prepare("SELECT slug, name, version FROM installed_docs ORDER BY name")?;
    let rows = stmt.query_map([], |row| {
        Ok(InstalledDoc {
            slug: row.get(0)?,
            name: row.get(1)?,
            version: row.get(2)?,
        })
    })?;
    Ok(rows.filter_map(|r| r.ok()).collect())
}

pub fn insert_doc(conn: &Connection, slug: &str, name: &str, version: Option<&str>) -> Result<()> {
    conn.execute(
        "INSERT OR REPLACE INTO installed_docs (slug, name, version, mtime) VALUES (?1, ?2, ?3, strftime('%s','now'))",
        params![slug, name, version],
    )?;
    Ok(())
}

pub fn insert_entries(
    conn: &Connection,
    doc_slug: &str,
    entries: &[(String, String, String)],
) -> Result<()> {
    // Clear existing
    conn.execute("DELETE FROM entries WHERE doc_slug = ?1", params![doc_slug])?;

    let mut stmt = conn.prepare(
        "INSERT INTO entries (doc_slug, name, path, entry_type) VALUES (?1, ?2, ?3, ?4)",
    )?;
    for (name, path, entry_type) in entries {
        stmt.execute(params![doc_slug, name, path, entry_type])?;
    }
    Ok(())
}

#[allow(dead_code)]
pub fn uninstall_doc(conn: &Connection, slug: &str) -> Result<()> {
    conn.execute("DELETE FROM entries WHERE doc_slug = ?1", params![slug])?;
    conn.execute(
        "DELETE FROM installed_docs WHERE slug = ?1",
        params![slug],
    )?;
    Ok(())
}

#[derive(Serialize, Clone)]
pub struct DocEntry {
    pub name: String,
    pub path: String,
    pub doc_slug: String,
    pub entry_type: String,
}

pub fn get_doc_entries(conn: &Connection, slug: &str) -> Result<Vec<DocEntry>> {
    let mut stmt = conn.prepare(
        "SELECT name, path, doc_slug, COALESCE(entry_type, '') FROM entries WHERE doc_slug = ?1 ORDER BY name",
    )?;
    let rows = stmt.query_map(params![slug], |row| {
        Ok(DocEntry {
            name: row.get(0)?,
            path: row.get(1)?,
            doc_slug: row.get(2)?,
            entry_type: row.get(3)?,
        })
    })?;
    Ok(rows.filter_map(|r| r.ok()).collect())
}

pub fn search_entries(conn: &Connection, query: &str, scope: Option<&str>) -> Result<Vec<DocEntry>> {
    // Use FTS for search
    let fts_query = query
        .split_whitespace()
        .map(|w| format!("\"{}\"*", w.replace('"', "")))
        .collect::<Vec<_>>()
        .join(" ");

    let sql = if scope.is_some() {
        "SELECT e.name, e.path, e.doc_slug, COALESCE(e.entry_type, '')
         FROM entries_fts f
         JOIN entries e ON e.id = f.rowid
         WHERE entries_fts MATCH ?1 AND e.doc_slug = ?2
         ORDER BY rank
         LIMIT 80"
    } else {
        "SELECT e.name, e.path, e.doc_slug, COALESCE(e.entry_type, '')
         FROM entries_fts f
         JOIN entries e ON e.id = f.rowid
         WHERE entries_fts MATCH ?1
         ORDER BY rank
         LIMIT 80"
    };

    let mut stmt = conn.prepare(sql)?;
    let map_row = |row: &rusqlite::Row| -> rusqlite::Result<DocEntry> {
        Ok(DocEntry {
            name: row.get(0)?,
            path: row.get(1)?,
            doc_slug: row.get(2)?,
            entry_type: row.get(3)?,
        })
    };

    let results: Vec<DocEntry> = if let Some(s) = scope {
        stmt.query_map(params![fts_query, s], map_row)?
            .filter_map(|r| r.ok())
            .collect()
    } else {
        stmt.query_map(params![fts_query], map_row)?
            .filter_map(|r| r.ok())
            .collect()
    };

    Ok(results)
}
