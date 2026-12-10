//! CloneCraft database layer.
//!
//! `sqlite` is a clean-room SQLite 3 reader written from the public on-disk
//! format documentation, in the same spirit as the craft-anything formats
//! crate: nothing is executed, nothing is written, every read is
//! bounds-checked, and b-tree walks are bounded by depth and page caps.
//! `snapshot` produces a verified file copy (with sidecar journals), and
//! `diff_counts` turns two snapshots into table-level deltas for the drift
//! log. Row-level CDC streaming is a documented follow-on, not faked here.

pub mod sqlite;

pub use sqlite::{open_file, DbInfo, SchemaTable, SqlValue, SqliteError};

use clonecraft_core::util::fnv1a64;
use serde::Serialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Row counts per table, the unit of database drift in v1.
pub type TableCounts = BTreeMap<String, u64>;

#[derive(Debug, Clone, Serialize)]
pub struct Snapshot {
    pub path: PathBuf,
    pub page_size: u32,
    pub page_count: u32,
    pub tables: TableCounts,
    pub hash: u64,
    /// Tables whose rows overflowed pages and were counted but not decoded.
    pub partial_decode: Vec<String>,
}

/// One table's row-count delta between two snapshots.
#[derive(Debug, Clone, Serialize)]
pub struct TableDelta {
    pub table: String,
    pub prev_rows: Option<u64>,
    pub cur_rows: u64,
}

/// Copy a SQLite database (plus its WAL/journal sidecars when present) to a
/// timestamped clone, then verify the clone by reading it clean-room.
/// For hot WAL databases, checkpoint the source first if you need a
/// transactionally exact copy; for a drifting clone, periodic copies are the
/// intended use.
pub fn snapshot(src: &Path, out_dir: &Path) -> Result<Snapshot, String> {
    if !src.is_file() {
        return Err(format!("not a file: {}", src.display()));
    }
    std::fs::create_dir_all(out_dir).map_err(|e| e.to_string())?;
    let stem = src
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("database")
        .to_string();
    // One timestamp for the clone and all of its sidecars, and a numeric
    // suffix when that second is already taken: two snapshots of the same
    // database within one second (or two same-named sources) never overwrite
    // each other, and `-wal`/`-journal` always land beside their own clone.
    let ts = clonecraft_core::util::now_ts();
    let mut out = out_dir.join(format!("{stem}-{ts}.db.clone"));
    let mut n = 2;
    while out.exists() {
        out = out_dir.join(format!("{stem}-{ts}-{n}.db.clone"));
        n += 1;
    }
    std::fs::copy(src, &out).map_err(|e| format!("copy failed: {e}"))?;
    for ext in ["-wal", "-shm", "-journal"] {
        let side = PathBuf::from(format!("{}{ext}", src.display()));
        if side.exists() {
            let side_out = out_dir.join(format!("{}{ext}", out.file_name().unwrap_or_default().to_string_lossy()));
            let _ = std::fs::copy(&side, &side_out);
        }
    }

    let info = open_file(&out).map_err(|e| e.to_string())?;
    if info.tables.is_empty() {
        // An empty-but-valid SQLite file (no user tables yet) is fine; anything
        // else means the copy is not a database we can read.
        let raw = std::fs::read(&out).map_err(|e| e.to_string())?;
        if raw.len() < 100 || &raw[..16] != sqlite::MAGIC {
            let _ = std::fs::remove_file(&out);
            return Err("copied file is not a readable SQLite database".to_string());
        }
    }
    let hash = fnv1a64(&std::fs::read(&out).map_err(|e| e.to_string())?);
    let partial_decode: Vec<String> = info
        .tables
        .iter()
        .filter(|t| t.truncated_decode)
        .map(|t| t.name.clone())
        .collect();
    Ok(Snapshot {
        path: out,
        page_size: info.page_size,
        page_count: info.page_count,
        tables: info
            .tables
            .iter()
            .map(|t| (t.name.clone(), t.row_count))
            .collect(),
        hash,
        partial_decode,
    })
}

/// Diff two table-count maps. Tables present only in `cur` are added with
/// `prev_rows: None`; tables present only in `prev` report `cur_rows: 0`.
pub fn diff_counts(prev: &TableCounts, cur: &TableCounts) -> Vec<TableDelta> {
    let mut deltas = Vec::new();
    for (name, cur_rows) in cur {
        match prev.get(name) {
            Some(p) if p == cur_rows => {}
            Some(p) => deltas.push(TableDelta {
                table: name.clone(),
                prev_rows: Some(*p),
                cur_rows: *cur_rows,
            }),
            None => deltas.push(TableDelta {
                table: name.clone(),
                prev_rows: None,
                cur_rows: *cur_rows,
            }),
        }
    }
    for (name, prev_rows) in prev {
        if !cur.contains_key(name) {
            deltas.push(TableDelta {
                table: name.clone(),
                prev_rows: Some(*prev_rows),
                cur_rows: 0,
            });
        }
    }
    deltas.sort_by(|a, b| a.table.cmp(&b.table));
    deltas
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn fixture() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/shop.db")
    }

    #[test]
    fn reads_fixture_schema_and_counts() {
        let info = open_file(&fixture()).unwrap();
        assert_eq!(info.page_size, 4096);
        let names: Vec<&str> = info.tables.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, vec!["cart_items", "products"]);
        assert_eq!(info.tables.iter().find(|t| t.name == "products").unwrap().row_count, 3);
        assert_eq!(info.tables.iter().find(|t| t.name == "cart_items").unwrap().row_count, 2);
    }

    #[test]
    fn reads_without_rowid_tables() {
        // WITHOUT ROWID tables root at index b-trees (0x02/0x0a pages). They
        // used to abort the whole read; now they count like any other table.
        let info = open_file(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/store.db")).unwrap();
        let kv = info.tables.iter().find(|t| t.name == "kv").expect("kv table found");
        let plain = info.tables.iter().find(|t| t.name == "plain").expect("plain table found");
        assert_eq!(kv.row_count, 7);
        assert_eq!(plain.row_count, 3);
    }

    #[test]
    fn snapshots_in_the_same_second_do_not_collide() {
        let dir = std::env::temp_dir().join("clonecraft-db-collide");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let a = snapshot(&fixture(), &dir).unwrap();
        let b = snapshot(&fixture(), &dir).unwrap();
        assert_ne!(a.path, b.path, "second snapshot must not overwrite the first");
        assert!(a.path.is_file() && b.path.is_file());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn snapshot_copies_and_verifies() {
        let dir = std::env::temp_dir().join("clonecraft-db-test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let snap = snapshot(&fixture(), &dir).unwrap();
        assert!(snap.path.is_file());
        assert_eq!(snap.tables.get("products"), Some(&3));
        assert!(snap.hash != 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_non_sqlite_files() {
        let dir = std::env::temp_dir().join("clonecraft-db-bad");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let junk = dir.join("junk.db");
        std::fs::write(&junk, b"not a database at all ........").unwrap();
        assert!(snapshot(&junk, &dir).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn count_diff_reports_add_change_remove() {
        let mut prev: TableCounts = BTreeMap::new();
        prev.insert("products".into(), 3);
        prev.insert("old".into(), 9);
        let mut cur: TableCounts = BTreeMap::new();
        cur.insert("products".into(), 4);
        cur.insert("fresh".into(), 1);
        let deltas = diff_counts(&prev, &cur);
        let find = |t: &str| deltas.iter().find(|d| d.table == t).unwrap();
        assert_eq!(find("products").prev_rows, Some(3));
        assert_eq!(find("products").cur_rows, 4);
        assert_eq!(find("fresh").prev_rows, None);
        assert_eq!(find("old").prev_rows, Some(9));
        assert_eq!(find("old").cur_rows, 0);
    }
}
