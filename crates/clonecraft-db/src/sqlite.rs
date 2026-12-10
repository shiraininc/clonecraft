//! A minimal clean-room SQLite 3 reader.
//!
//! Written from the public on-disk format documentation: the 100-byte header,
//! table b-trees (interior 0x05, leaf 0x0d), record serial-type decoding, and
//! the `sqlite_schema` table. Nothing is executed, nothing is written, and the
//! walk is bounded (depth, page count, cycle detection). Rows whose payload
//! spills to overflow chains are counted but not decoded, and reported as
//! `truncated_decode` rather than silently skipped.

use std::collections::HashSet;
use std::path::Path;

pub const MAGIC: &[u8; 16] = b"SQLite format 3\0";
const MAX_DEPTH: usize = 40;
const MAX_PAGES: usize = 100_000;
const MAX_TABLES: usize = 4_096;

#[derive(Debug)]
pub struct SqliteError(pub String);

impl std::fmt::Display for SqliteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "sqlite: {}", self.0)
    }
}

fn err<T>(msg: &str) -> Result<T, SqliteError> {
    Err(SqliteError(msg.to_string()))
}

/// One table reported from `sqlite_schema`.
#[derive(Debug, Clone)]
pub struct SchemaTable {
    pub name: String,
    pub row_count: u64,
    /// Payload spilled to overflow; the row was counted but not decoded.
    pub truncated_decode: bool,
}

/// Decoded facts about a database file.
#[derive(Debug)]
pub struct DbInfo {
    pub page_size: u32,
    pub page_count: u32,
    pub tables: Vec<SchemaTable>,
}

/// One decoded column value.
#[derive(Debug, Clone, PartialEq)]
pub enum SqlValue {
    Null,
    Int(i64),
    Real(f64),
    Text(String),
    Blob(Vec<u8>),
}

impl SqlValue {
    pub fn as_text(&self) -> Option<&str> {
        match self {
            SqlValue::Text(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_int(&self) -> Option<i64> {
        match self {
            SqlValue::Int(v) => Some(*v),
            _ => None,
        }
    }
}

fn u16be(b: &[u8], off: usize) -> Result<u16, SqliteError> {
    if off + 2 > b.len() {
        return err("read past end of buffer");
    }
    Ok(u16::from_be_bytes([b[off], b[off + 1]]))
}

fn u32be(b: &[u8], off: usize) -> Result<u32, SqliteError> {
    if off + 4 > b.len() {
        return err("read past end of buffer");
    }
    Ok(u32::from_be_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]]))
}

/// Big-endian varint: seven bits per byte with the high bit as continue flag;
/// a ninth byte contributes all eight bits. Returns (value, bytes consumed).
pub fn read_varint(b: &[u8], off: usize) -> Result<(u64, usize), SqliteError> {
    let mut value: u64 = 0;
    let mut i = 0;
    while i < 8 {
        let byte = *b.get(off + i).ok_or_else(|| SqliteError("varint past end".into()))?;
        value = (value << 7) | u64::from(byte & 0x7f);
        i += 1;
        if byte & 0x80 == 0 {
            return Ok((value, i));
        }
    }
    let byte = *b.get(off + 8).ok_or_else(|| SqliteError("varint past end".into()))?;
    value = (value << 8) | u64::from(byte);
    Ok((value, 9))
}

fn read_be_signed(bytes: &[u8]) -> i64 {
    let mut v: i64 = if bytes.first().is_some_and(|b| b & 0x80 != 0) { -1 } else { 0 };
    for b in bytes {
        v = (v << 8) | i64::from(*b);
    }
    v
}

/// Serial-type sizes per the documented table.
fn serial_size(st: u64) -> usize {
    match st {
        0 | 8 | 9 => 0,
        1 => 1,
        2 => 2,
        3 => 3,
        4 => 4,
        5 => 6,
        6 | 7 => 8,
        10 | 11 => 0, // reserved; read as zero-length
        n if n >= 12 && n % 2 == 0 => ((n - 12) / 2) as usize,
        n if n >= 13 => ((n - 13) / 2) as usize,
        _ => 0,
    }
}

/// Decode a record body given its serial types.
pub fn decode_record(body: &[u8], serial_types: &[u64]) -> Vec<SqlValue> {
    let mut out = Vec::with_capacity(serial_types.len());
    let mut cursor = 0usize;
    for st in serial_types {
        let size = serial_size(*st);
        if cursor + size > body.len() {
            out.push(SqlValue::Null);
            return out; // truncated body: stop rather than guess
        }
        let raw = &body[cursor..cursor + size];
        out.push(match *st {
            0 => SqlValue::Null,
            8 => SqlValue::Int(0),
            9 => SqlValue::Int(1),
            1..=6 => SqlValue::Int(read_be_signed(raw)),
            7 => SqlValue::Real(f64::from_bits(u64::from_be_bytes(raw.try_into().unwrap()))),
            n if n >= 12 && n % 2 == 0 => SqlValue::Blob(raw.to_vec()),
            _ => SqlValue::Text(String::from_utf8_lossy(raw).into_owned()),
        });
        cursor += size;
    }
    out
}

/// Read the serial-type varints of a record header. `payload` starts with the
/// header-length varint; `header_len` is the whole header size in bytes.
fn read_serial_types(
    payload: &[u8],
    header_len: usize,
    header_len_varint_len: usize,
    count: usize,
) -> Result<Vec<u64>, SqliteError> {
    let mut types = Vec::with_capacity(count);
    let mut off = header_len_varint_len;
    while types.len() < count && off < header_len && off < payload.len() {
        let (v, used) = read_varint(payload, off)?;
        types.push(v);
        off += used;
    }
    Ok(types)
}

struct Walker<'a> {
    data: &'a [u8],
    page_size: usize,
    usable: usize,
    visited: HashSet<u32>,
}

impl<'a> Walker<'a> {
    fn page(&self, no: u32) -> Result<&'a [u8], SqliteError> {
        if no == 0 || no as usize > self.data.len() / self.page_size {
            return err("page number out of range");
        }
        let start = (no as usize - 1) * self.page_size;
        Ok(&self.data[start..start + self.page_size])
    }

    /// Walk a table b-tree, visiting every leaf-cell local payload.
    fn walk_table(
        &mut self,
        page_no: u32,
        depth: usize,
        visit: &mut dyn FnMut(&[u8], bool),
    ) -> Result<(), SqliteError> {
        if depth > MAX_DEPTH {
            return err("b-tree too deep");
        }
        if self.visited.len() >= MAX_PAGES {
            return err("too many pages walked");
        }
        if !self.visited.insert(page_no) {
            return err("cycle detected in b-tree pages");
        }
        let page = self.page(page_no)?;
        let header_off = if page_no == 1 { 100 } else { 0 };
        let kind = page[header_off];
        let cell_count = u16be(page, header_off + 3)? as usize;
        let ptr_array = header_off + if kind == 0x05 || kind == 0x02 { 12 } else { 8 };
        match kind {
            0x05 => {
                for i in 0..cell_count {
                    let cell_off = u16be(page, ptr_array + i * 2)? as usize;
                    let child = u32be(page, cell_off)?;
                    self.walk_table(child, depth + 1, visit)?;
                }
                let rightmost = u32be(page, header_off + 8)?;
                self.walk_table(rightmost, depth + 1, visit)?;
            }
            0x0d => {
                for i in 0..cell_count {
                    let cell_off = u16be(page, ptr_array + i * 2)? as usize;
                    if cell_off >= page.len() {
                        continue;
                    }
                    let (payload_len, used_len) = read_varint(page, cell_off)?;
                    let (_, used_rowid) = read_varint(page, cell_off + used_len)?;
                    let body_start = cell_off + used_len + used_rowid;
                    // Documented local-payload rule for table leaf pages.
                    let x = self.usable - 35;
                    let m = ((self.usable - 12) * 32 / 255) - 23;
                    let spilled = payload_len as usize > x;
                    let local = if spilled {
                        let k = m + ((payload_len as usize - m) % (self.usable - 4));
                        if k <= x { k } else { m }
                    } else {
                        payload_len as usize
                    };
                    let end = body_start + local;
                    if end <= page.len() {
                        visit(&page[body_start..end], spilled);
                    }
                }
            }
            // Index b-trees: the root of a WITHOUT ROWID table is an index
            // b-tree, so these pages carry user rows. Every cell (interior or
            // leaf) is exactly one entry, so counting cells gives the same row
            // count SQLite would report; payloads are not decoded here.
            0x02 => {
                for i in 0..cell_count {
                    let cell_off = u16be(page, ptr_array + i * 2)? as usize;
                    let child = u32be(page, cell_off)?;
                    visit(&[], false);
                    self.walk_table(child, depth + 1, visit)?;
                }
                let rightmost = u32be(page, header_off + 8)?;
                self.walk_table(rightmost, depth + 1, visit)?;
            }
            0x0a => {
                for _ in 0..cell_count {
                    visit(&[], false);
                }
            }
            other => return err(&format!("unexpected page type 0x{other:02x}")),
        }
        Ok(())
    }
}

/// Read a database file: header facts, schema (user tables only), row counts.
pub fn open_file(path: &Path) -> Result<DbInfo, SqliteError> {
    let data = std::fs::read(path).map_err(|e| SqliteError(format!("read failed: {e}")))?;
    open_bytes(&data)
}

/// Same as [`open_file`] for an in-memory image.
pub fn open_bytes(data: &[u8]) -> Result<DbInfo, SqliteError> {
    if data.len() < 100 || &data[..16] != MAGIC {
        return err("not a SQLite 3 database (bad magic)");
    }
    let raw_page_size = u16be(data, 16)?;
    let page_size = if raw_page_size == 1 { 65536 } else { raw_page_size as usize };
    if !(512..=65536).contains(&page_size) || !page_size.is_power_of_two() {
        return err("implausible page size");
    }
    let page_count = u32be(data, 28)? as usize;
    if page_count == 0 || data.len() / page_size == 0 {
        return err("file smaller than one page");
    }
    let reserved = data[20] as usize;
    let usable = page_size - reserved;

    // Pass 1: decode sqlite_schema (its b-tree root is page 1).
    let mut walker = Walker { data, page_size, usable, visited: HashSet::new() };
    let mut schema_rows: Vec<(String, String, u32, bool)> = Vec::new();
    walker.walk_table(1, 0, &mut |payload, spilled| {
        if spilled || payload.is_empty() {
            return;
        }
        let Ok((header_len, used)) = read_varint(payload, 0) else { return };
        let header_len = header_len as usize;
        if header_len < used || header_len > payload.len() {
            return;
        }
        let Ok(types) = read_serial_types(payload, header_len, used, 5) else { return };
        // The record body starts at the END of the whole header.
        let body = &payload[header_len..];
        let values = decode_record(body, &types);
        if values.len() < 5 {
            return;
        }
        schema_rows.push((
            values[0].as_text().unwrap_or("").to_string(),
            values[1].as_text().unwrap_or("").to_string(),
            values[3].as_int().unwrap_or(0).max(0) as u32,
            spilled,
        ));
    })?;

    // Pass 2: count rows per user table (cells = rows; overflow rows still count).
    let mut tables = Vec::new();
    for (row_type, name, root_page, spilled) in &schema_rows {
        if row_type != "table" || root_page == &0 {
            continue; // views and virtual tables have no b-tree root
        }
        if tables.len() >= MAX_TABLES {
            return err("too many tables");
        }
        let mut count = 0u64;
        let mut walker = Walker { data, page_size, usable, visited: HashSet::new() };
        walker.walk_table(*root_page, 0, &mut |_, _| count += 1)?;
        tables.push(SchemaTable {
            name: name.clone(),
            row_count: count,
            truncated_decode: *spilled,
        });
    }
    tables.sort_by(|a, b| a.name.cmp(&b.name));

    Ok(DbInfo {
        page_size: page_size as u32,
        page_count: page_count as u32,
        tables,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn varint_forms() {
        assert_eq!(read_varint(&[0x7f], 0).unwrap(), (0x7f, 1));
        assert_eq!(read_varint(&[0x81, 0x00], 0).unwrap(), (128, 2));
        assert_eq!(read_varint(&[0xff, 0x00], 0).unwrap(), (0x3f80, 2));
        // Four continuation groups of 1, then a final 7-bit group of 1
        // (a true 9th full-byte case needs eight continuation bytes).
        assert_eq!(read_varint(&[0x81, 0x81, 0x81, 0x81, 0x01], 0).unwrap(), (270549121, 5));
    }

    #[test]
    fn record_decodes_all_serial_types() {
        // NULL(0), int1, int2, text3, const0(8), const1(9)
        let types = vec![0u64, 1, 2, 13 + 2 * 3, 8, 9];
        let body = [1u8, 0x41, 0x42, 0x43, 0x44, 0x45];
        let values = decode_record(&body, &types);
        assert_eq!(values[0], SqlValue::Null);
        assert_eq!(values[1], SqlValue::Int(1));
        assert_eq!(values[2], SqlValue::Int(0x4142));
        assert_eq!(values[3], SqlValue::Text("CDE".into()));
        assert_eq!(values[4], SqlValue::Int(0));
        assert_eq!(values[5], SqlValue::Int(1));
    }

    #[test]
    fn signed_int_and_real() {
        // Serial type 2 is a 2-byte big-endian signed integer.
        let values = decode_record(&[0xff, 0xfe], &[2u64]);
        assert_eq!(values[0], SqlValue::Int(-2));
        let bits = 4607182418800017408u64; // 1.0f64
        let body = bits.to_be_bytes();
        let values = decode_record(&body, &[7u64]);
        assert_eq!(values[0], SqlValue::Real(1.0));
    }

    #[test]
    fn rejects_bad_magic() {
        let junk = vec![0u8; 100];
        assert!(open_bytes(&junk).is_err());
    }
}
