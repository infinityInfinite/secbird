//! Reading Synapse 4's own profile store, so profiles come over without exporting them.
//!
//! Synapse 4 is a web app inside Razer App Engine (Chromium). It keeps profiles in IndexedDB,
//! through remoteStorage.js: one record per item, a V8-serialized object
//! `{path, common: {body, ...}, local: {body, ...}}` where `local` holds changes not yet synced
//! (all of them, when nobody is signed in) and wins over `common`; a `local.body` of `false` is
//! a deleted item. Profiles live at `/RZR_<account>/devices/<product id>/profiles/<guid>`, their
//! body is JSON `{"payload": "<the profile JSON>", "@context": ...}`, the same profile JSON as
//! in a `.synapse4` export.
//!
//! IndexedDB sits in a LevelDB folder. This reads it read-only, without the lock, so it works
//! while Synapse runs: the live table files (from the MANIFEST), then the write-ahead logs on
//! top, the newest record of each key winning. Only what that needs is here: log and table
//! formats, snappy, and the V8 value types remoteStorage stores. Checked on a copy of a real
//! Synapse 4 database (Basilisk V3, 2026-12-21).

use crate::error::{Error, Result};
use serde_json::{Map, Number, Value};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

/// Where Synapse 4 keeps its database, if it is there.
pub fn default_dir() -> Option<PathBuf> {
    let dir = PathBuf::from(std::env::var_os("LOCALAPPDATA")?)
        .join(r"Razer\RazerAppEngine\User Data\Default\IndexedDB\https_apps.razer.com_0.indexeddb.leveldb");
    dir.join("CURRENT").is_file().then_some(dir)
}

/// The profiles in a Synapse 4 database folder, by product id (decimal in Synapse, so 153 is
/// the Basilisk V3, 0x0099), oldest first within a product.
pub fn read_profiles(dir: &Path) -> Result<BTreeMap<u16, Vec<Value>>> {
    let records = read_leveldb(dir)?;
    let mut out: BTreeMap<u16, Vec<(String, Value)>> = BTreeMap::new();
    for value in records.values() {
        let Some(doc) = idb_value(value) else { continue };
        let Some(path) = doc["path"].as_str() else { continue };
        let Some((product, guid)) = profile_path(path) else { continue };
        let Some(profile) = live_body(&doc).and_then(|body| payload(&body)) else { continue };
        let list = out.entry(product).or_default();
        // The same profile under two accounts (signed in, then out) comes over once.
        if !list.iter().any(|(g, _)| *g == guid) {
            list.push((guid, profile));
        }
    }
    Ok(out.into_iter().map(|(p, list)| (p, list.into_iter().map(|(_, v)| v).collect())).collect())
}

/// `/RZR_x/devices/153/profiles/<guid>` -> `(153, guid)`.
fn profile_path(path: &str) -> Option<(u16, String)> {
    let mut parts = path.trim_start_matches('/').split('/');
    let (_, devices, product, profiles, guid) = (parts.next()?, parts.next()?, parts.next()?, parts.next()?, parts.next()?);
    if devices != "devices" || profiles != "profiles" || guid.is_empty() || parts.next().is_some() {
        return None;
    }
    Some((product.parse().ok()?, guid.to_string()))
}

/// The body remoteStorage would show: `local` when it has one, else `common`. `None` when the
/// item is deleted or empty.
fn live_body(doc: &Value) -> Option<Value> {
    let local = &doc["local"];
    let body = if local.get("body").is_some() { &local["body"] } else { &doc["common"]["body"] };
    match body {
        Value::String(text) => serde_json::from_str(text).ok(),
        Value::Object(_) => Some(body.clone()),
        _ => None,
    }
}

/// The profile inside a body: its `payload`, as JSON text or an object.
fn payload(body: &Value) -> Option<Value> {
    let p = &body["payload"];
    let profile = match p {
        Value::String(text) => serde_json::from_str(text).ok()?,
        Value::Object(_) => p.clone(),
        _ => return None,
    };
    profile.is_object().then_some(profile)
}

// ---------------------------------------------------------------- LevelDB

/// Every live key and its newest value.
fn read_leveldb(dir: &Path) -> Result<BTreeMap<Vec<u8>, Vec<u8>>> {
    let io = |e: std::io::Error| Error::Db(format!("{}: {e}", dir.display()));
    let mut latest: HashMap<Vec<u8>, (u64, Option<Vec<u8>>)> = HashMap::new();
    let mut put = |key: Vec<u8>, seq: u64, value: Option<Vec<u8>>| match latest.get(&key) {
        Some((s, _)) if *s >= seq => {}
        _ => {
            latest.insert(key, (seq, value));
        }
    };

    let mut tables = Vec::new();
    let mut logs = Vec::new();
    for entry in std::fs::read_dir(dir).map_err(io)?.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        let number = name.split('.').next().and_then(|n| n.parse::<u64>().ok());
        match (number, name.rsplit('.').next()) {
            (Some(n), Some("ldb" | "sst")) => tables.push((n, entry.path())),
            (Some(n), Some("log")) => logs.push((n, entry.path())),
            _ => {}
        }
    }
    // Tables a compaction already replaced may linger; the MANIFEST says which are live.
    if let Some(live) = live_tables(dir) {
        tables.retain(|(n, _)| live.contains(n));
    }
    for (_, path) in &tables {
        let data = std::fs::read(path).map_err(io)?;
        // A table being written or damaged is skipped rather than failing the whole read.
        if let Some(entries) = read_table(&data) {
            for (internal, value) in entries {
                if internal.len() < 8 {
                    continue;
                }
                let (key, trailer) = internal.split_at(internal.len() - 8);
                let tag = u64::from_le_bytes(trailer.try_into().unwrap());
                put(key.to_vec(), tag >> 8, (tag & 0xFF == 1).then_some(value));
            }
        }
    }
    logs.sort();
    for (_, path) in &logs {
        let data = std::fs::read(path).map_err(io)?;
        for batch in log_records(&data) {
            read_batch(&batch, &mut put);
        }
    }
    Ok(latest.into_iter().filter_map(|(k, (_, v))| Some((k, v?))).collect())
}

/// Table file numbers the current MANIFEST lists as live. `None` if it can't be read.
fn live_tables(dir: &Path) -> Option<Vec<u64>> {
    let current = std::fs::read_to_string(dir.join("CURRENT")).ok()?;
    let manifest = std::fs::read(dir.join(current.trim())).ok()?;
    let mut live: Vec<(u32, u64)> = Vec::new();
    for edit in log_records(&manifest) {
        let mut r = Reader::new(&edit);
        while !r.done() {
            match r.varint()? {
                1 => drop(r.bytes()?),                         // comparator
                2 | 3 | 4 | 9 => drop(r.varint()?),            // log, next file, last sequence, prev log
                5 => drop((r.varint()?, r.bytes()?)),         // compact pointer
                6 => {
                    let (level, number) = (r.varint()? as u32, r.varint()?);
                    live.retain(|f| *f != (level, number));
                }
                7 => {
                    let (level, number) = (r.varint()? as u32, r.varint()?);
                    let _size = r.varint()?;
                    let (_smallest, _largest) = (r.bytes()?, r.bytes()?);
                    live.push((level, number));
                }
                _ => return None,
            }
        }
    }
    Some(live.into_iter().map(|(_, n)| n).collect())
}

/// Records of a LevelDB log (write-ahead log or MANIFEST): 32 KiB blocks of fragments, each with
/// a 7-byte header (crc, length, type). A torn tail is dropped.
fn log_records(data: &[u8]) -> Vec<Vec<u8>> {
    const BLOCK: usize = 32 * 1024;
    let mut out = Vec::new();
    let mut partial: Option<Vec<u8>> = None;
    let mut pos = 0;
    while pos + 7 <= data.len() {
        let left_in_block = BLOCK - pos % BLOCK;
        if left_in_block < 7 {
            pos += left_in_block;
            continue;
        }
        let len = u16::from_le_bytes([data[pos + 4], data[pos + 5]]) as usize;
        let kind = data[pos + 6];
        let start = pos + 7;
        if kind == 0 && len == 0 {
            // Zeroed space: preallocated, or the rest of the block.
            pos += left_in_block;
            continue;
        }
        if start + len > data.len() || len > left_in_block - 7 {
            break;
        }
        let fragment = &data[start..start + len];
        match kind {
            1 => out.push(fragment.to_vec()),
            2 => partial = Some(fragment.to_vec()),
            3 => {
                if let Some(p) = partial.as_mut() {
                    p.extend_from_slice(fragment);
                }
            }
            4 => {
                if let Some(mut p) = partial.take() {
                    p.extend_from_slice(fragment);
                    out.push(p);
                }
            }
            _ => break,
        }
        pos = start + len;
    }
    out
}

/// A write batch: sequence (u64), count (u32), then puts (1, key, value) and deletes (0, key).
fn read_batch(batch: &[u8], put: &mut impl FnMut(Vec<u8>, u64, Option<Vec<u8>>)) {
    if batch.len() < 12 {
        return;
    }
    let seq = u64::from_le_bytes(batch[..8].try_into().unwrap());
    let mut r = Reader::new(&batch[12..]);
    let mut n = 0;
    while !r.done() {
        let Some(kind) = r.byte() else { return };
        let Some(key) = r.bytes() else { return };
        let value = match kind {
            1 => match r.bytes() {
                Some(v) => Some(v.to_vec()),
                None => return,
            },
            0 => None,
            _ => return,
        };
        put(key.to_vec(), seq + n, value);
        n += 1;
    }
}

/// Every entry of an SSTable: the index block points at the data blocks.
fn read_table(data: &[u8]) -> Option<Vec<(Vec<u8>, Vec<u8>)>> {
    const MAGIC: u64 = 0xdb47_7524_8b80_fb57;
    let footer = data.get(data.len().checked_sub(48)?..)?;
    if u64::from_le_bytes(footer[40..].try_into().ok()?) != MAGIC {
        return None;
    }
    let mut r = Reader::new(footer);
    let (_meta_offset, _meta_size) = (r.varint()?, r.varint()?);
    let (index_offset, index_size) = (r.varint()?, r.varint()?);
    let index = block(data, index_offset, index_size)?;
    let mut out = Vec::new();
    for (_, handle) in block_entries(&index)? {
        let mut h = Reader::new(&handle);
        let (offset, size) = (h.varint()?, h.varint()?);
        out.extend(block_entries(&block(data, offset, size)?)?);
    }
    Some(out)
}

/// A block's contents, uncompressed (the byte after it says: 0 none, 1 snappy).
fn block(data: &[u8], offset: u64, size: u64) -> Option<Vec<u8>> {
    let (start, end) = (usize::try_from(offset).ok()?, usize::try_from(offset + size).ok()?);
    let raw = data.get(start..end)?;
    match *data.get(end)? {
        0 => Some(raw.to_vec()),
        1 => snappy(raw),
        _ => None,
    }
}

/// Entries of a block: keys share prefixes with the one before; restart points at the end.
fn block_entries(block: &[u8]) -> Option<Vec<(Vec<u8>, Vec<u8>)>> {
    let restarts = u32::from_le_bytes(block.get(block.len().checked_sub(4)?..)?.try_into().ok()?) as usize;
    let end = block.len().checked_sub(4 + 4 * restarts)?;
    let mut r = Reader::new(&block[..end]);
    let mut key: Vec<u8> = Vec::new();
    let mut out = Vec::new();
    while !r.done() {
        let (shared, unshared, len) = (r.varint()? as usize, r.varint()? as usize, r.varint()? as usize);
        if shared > key.len() {
            return None;
        }
        key.truncate(shared);
        key.extend_from_slice(r.take(unshared)?);
        out.push((key.clone(), r.take(len)?.to_vec()));
    }
    Some(out)
}

/// Snappy block decompression.
fn snappy(input: &[u8]) -> Option<Vec<u8>> {
    let mut r = Reader::new(input);
    let len = r.varint()? as usize;
    let mut out: Vec<u8> = Vec::with_capacity(len.min(64 << 20));
    while !r.done() {
        let tag = r.byte()?;
        let (copy_len, offset) = match tag & 3 {
            0 => {
                let mut n = (tag >> 2) as usize;
                if n >= 60 {
                    let extra = n - 59;
                    let bytes = r.take(extra)?;
                    n = bytes.iter().rev().fold(0usize, |acc, b| (acc << 8) | *b as usize);
                }
                out.extend_from_slice(r.take(n + 1)?);
                continue;
            }
            1 => (((tag >> 2) & 7) as usize + 4, ((tag as usize >> 5) << 8) | r.byte()? as usize),
            2 => ((tag >> 2) as usize + 1, u16::from_le_bytes(r.take(2)?.try_into().ok()?) as usize),
            _ => ((tag >> 2) as usize + 1, u32::from_le_bytes(r.take(4)?.try_into().ok()?) as usize),
        };
        if offset == 0 || offset > out.len() {
            return None;
        }
        let from = out.len() - offset;
        for i in 0..copy_len {
            let b = out[from + i];
            out.push(b);
        }
    }
    (out.len() == len).then_some(out)
}

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Reader { data, pos: 0 }
    }
    fn done(&self) -> bool {
        self.pos >= self.data.len()
    }
    fn byte(&mut self) -> Option<u8> {
        let b = *self.data.get(self.pos)?;
        self.pos += 1;
        Some(b)
    }
    fn peek(&self) -> Option<u8> {
        self.data.get(self.pos).copied()
    }
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let s = self.data.get(self.pos..self.pos.checked_add(n)?)?;
        self.pos += n;
        Some(s)
    }
    fn varint(&mut self) -> Option<u64> {
        let mut v = 0u64;
        for shift in (0..64).step_by(7) {
            let b = self.byte()?;
            v |= u64::from(b & 0x7F) << shift;
            if b & 0x80 == 0 {
                return Some(v);
            }
        }
        None
    }
    /// A varint length, then that many bytes.
    fn bytes(&mut self) -> Option<&'a [u8]> {
        let n = usize::try_from(self.varint()?).ok()?;
        self.take(n)
    }
}

// ---------------------------------------------------------------- IndexedDB values

/// An IndexedDB record value as JSON. Chromium stores a varint version, then Blink's wrapper
/// (`FF <version>`, and from version 21 a trailer offset `FE` + 12 bytes), then V8's
/// serialization (`FF <version>` and the value). `None` for anything else (index entries,
/// metadata).
fn idb_value(raw: &[u8]) -> Option<Value> {
    let mut r = Reader::new(raw);
    r.varint()?;
    if r.byte()? != 0xFF {
        return None;
    }
    r.varint()?;
    if r.peek()? == 0xFE {
        r.take(13)?;
    }
    if r.byte()? != 0xFF {
        return None;
    }
    r.varint()?;
    let mut v8 = V8 { r, depth: 0 };
    v8.value()
}

struct V8<'a> {
    r: Reader<'a>,
    depth: u32,
}

impl V8<'_> {
    /// The value types remoteStorage writes: objects, arrays, strings, numbers, booleans.
    fn value(&mut self) -> Option<Value> {
        self.depth += 1;
        if self.depth > 64 {
            return None;
        }
        let v = self.value_inner();
        self.depth -= 1;
        v
    }

    fn value_inner(&mut self) -> Option<Value> {
        let r = &mut self.r;
        let tag = loop {
            match r.byte()? {
                0x00 => continue, // padding before a two-byte string
                t => break t,
            }
        };
        Some(match tag {
            b'_' | b'0' => Value::Null,
            b'T' => Value::Bool(true),
            b'F' => Value::Bool(false),
            b'I' => {
                let z = r.varint()?;
                Value::from(((z >> 1) as i64) ^ -((z & 1) as i64))
            }
            b'U' => Value::from(r.varint()?),
            b'N' => Number::from_f64(f64::from_le_bytes(r.take(8)?.try_into().ok()?)).map_or(Value::Null, Value::Number),
            b'D' => {
                r.take(8)?;
                Value::Null
            }
            b'"' | b'c' | b'S' => Value::String(self.string_body(tag)?),
            b'o' => {
                let mut map = Map::new();
                loop {
                    if self.r.peek()? == b'{' {
                        self.r.byte();
                        self.r.varint()?;
                        break;
                    }
                    let key = match self.value()? {
                        Value::String(s) => s,
                        other => other.to_string(),
                    };
                    let value = self.value()?;
                    map.insert(key, value);
                }
                Value::Object(map)
            }
            b'A' => {
                let len = self.r.varint()? as usize;
                let mut list = Vec::with_capacity(len.min(4096));
                for _ in 0..len {
                    // A hole in a dense array.
                    if self.r.peek()? == b'-' {
                        self.r.byte();
                        list.push(Value::Null);
                    } else {
                        list.push(self.value()?);
                    }
                }
                // Extra named properties (none from JSON), then the counts.
                while self.r.peek()? != b'$' {
                    self.value()?;
                    self.value()?;
                }
                self.r.byte();
                self.r.varint()?;
                self.r.varint()?;
                Value::Array(list)
            }
            b'a' => {
                let len = self.r.varint()? as usize;
                let mut list = vec![Value::Null; len.min(4096)];
                while self.r.peek()? != b'@' {
                    let index = self.value()?;
                    let value = self.value()?;
                    if let Some(slot) = index.as_u64().and_then(|i| list.get_mut(i as usize)) {
                        *slot = value;
                    }
                }
                self.r.byte();
                self.r.varint()?;
                self.r.varint()?;
                Value::Array(list)
            }
            _ => return None,
        })
    }

    fn string_body(&mut self, tag: u8) -> Option<String> {
        let bytes = self.r.bytes()?;
        Some(match tag {
            // One-byte strings are Latin-1.
            b'"' => bytes.iter().map(|&b| b as char).collect(),
            b'S' => String::from_utf8_lossy(bytes).into_owned(),
            _ => {
                let units: Vec<u16> = bytes.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
                String::from_utf16_lossy(&units)
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn varint(mut v: u64, out: &mut Vec<u8>) {
        while v >= 0x80 {
            out.push(v as u8 | 0x80);
            v >>= 7;
        }
        out.push(v as u8);
    }

    fn one_byte(s: &str, out: &mut Vec<u8>) {
        out.push(b'"');
        varint(s.len() as u64, out);
        out.extend_from_slice(s.as_bytes());
    }

    /// A record value the way Synapse's database holds one (see the module docs).
    fn record(path: &str, local_body: Option<&str>) -> Vec<u8> {
        let mut v = vec![0x18, 0xFF, 0x15, 0xFE];
        v.extend([0u8; 12]);
        v.extend([0xFF, 0x0F, b'o']);
        one_byte("path", &mut v);
        one_byte(path, &mut v);
        one_byte("common", &mut v);
        v.extend([b'o', b'{', 0]);
        one_byte("local", &mut v);
        v.push(b'o');
        one_byte("body", &mut v);
        match local_body {
            Some(text) => one_byte(text, &mut v),
            None => v.push(b'F'),
        }
        v.extend([b'{', 1, b'{', 3]);
        v
    }

    fn body(name: &str) -> String {
        let profile = serde_json::json!({ "guid": "g", "name": name, "pollingRate": 500 }).to_string();
        serde_json::json!({ "payload": profile, "@context": "x" }).to_string()
    }

    fn log_file(batches: &[Vec<u8>]) -> Vec<u8> {
        let mut out = Vec::new();
        for b in batches {
            out.extend([0, 0, 0, 0]);
            out.extend((b.len() as u16).to_le_bytes());
            out.push(1);
            out.extend(b);
        }
        out
    }

    fn batch(seq: u64, ops: &[(&[u8], Option<&[u8]>)]) -> Vec<u8> {
        let mut b = seq.to_le_bytes().to_vec();
        b.extend((ops.len() as u32).to_le_bytes());
        for (key, value) in ops {
            b.push(u8::from(value.is_some()));
            varint(key.len() as u64, &mut b);
            b.extend(*key);
            if let Some(v) = value {
                varint(v.len() as u64, &mut b);
                b.extend(*v);
            }
        }
        b
    }

    #[test]
    fn v8_record() {
        let v = idb_value(&record("/RZR_1/devices/153/profiles/abc", Some(&body("A")))).unwrap();
        assert_eq!(v["path"], "/RZR_1/devices/153/profiles/abc");
        assert_eq!(payload(&live_body(&v).unwrap()).unwrap()["name"], "A");
        let deleted = idb_value(&record("/RZR_1/devices/153/profiles/abc", None)).unwrap();
        assert!(live_body(&deleted).is_none());
    }

    #[test]
    fn two_byte_names_and_numbers() {
        let mut v = vec![b'o'];
        one_byte("n", &mut v);
        v.extend([b'I', 0x07]); // zigzag -4
        one_byte("s", &mut v);
        let units: Vec<u8> = "配置".encode_utf16().flat_map(u16::to_le_bytes).collect();
        v.extend([0x00, b'c', units.len() as u8]);
        v.extend(&units);
        one_byte("a", &mut v);
        v.extend([b'A', 2, b'T', b'N']);
        v.extend(1.5f64.to_le_bytes());
        v.extend([b'$', 0, 2, b'{', 3]);
        let parsed = V8 { r: Reader::new(&v), depth: 0 }.value().unwrap();
        assert_eq!(parsed, serde_json::json!({ "n": -4, "s": "配置", "a": [true, 1.5] }));
    }

    #[test]
    fn newest_record_wins_and_deletes_stick() {
        let dir = std::env::temp_dir().join(format!("secbird-syndb-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let a = record("/RZR_1/devices/153/profiles/a", Some(&body("Old name")));
        let a2 = record("/RZR_1/devices/153/profiles/a", Some(&body("New name")));
        let b = record("/RZR_1/devices/153/profiles/b", Some(&body("Deleted later")));
        let c = record("/RZR_1/devices/170/profiles/c", Some(&body("Other mouse")));
        let log = log_file(&[
            batch(1, &[(b"ka", Some(&a)), (b"kb", Some(&b))]),
            batch(3, &[(b"ka", Some(&a2)), (b"kc", Some(&c))]),
            batch(5, &[(b"kb", None)]),
        ]);
        std::fs::write(dir.join("000003.log"), log).unwrap();
        std::fs::write(dir.join("CURRENT"), "MANIFEST-000001\n").unwrap();
        let profiles = read_profiles(&dir).unwrap();
        std::fs::remove_dir_all(&dir).ok();
        assert_eq!(profiles[&153].len(), 1);
        assert_eq!(profiles[&153][0]["name"], "New name");
        assert_eq!(profiles[&170][0]["name"], "Other mouse");
    }

    #[test]
    fn snappy_literals_and_copies() {
        // "abcabcabcX": literal "abc", copy offset 3 length 6, literal "X".
        let compressed = [10, 0b0000_1000, b'a', b'b', b'c', 0b0000_1001, 3, 0b0000_0000, b'X'];
        assert_eq!(snappy(&compressed).unwrap(), b"abcabcabcX");
        assert!(snappy(&[5, 0b0000_0101, 9]).is_none(), "copy before the start");
    }

    #[test]
    fn table_blocks() {
        // One data block with two keys sharing a prefix, uncompressed, and its index.
        let mut data_block = Vec::new();
        for (shared, rest, value) in [(0u8, &b"key1"[..], &b"v1"[..]), (3, b"2", b"v2")] {
            data_block.extend([shared, rest.len() as u8, value.len() as u8]);
            data_block.extend(rest);
            data_block.extend(value);
        }
        data_block.extend(0u32.to_le_bytes());
        data_block.extend(1u32.to_le_bytes());
        let mut file = data_block.clone();
        file.extend([0, 0, 0, 0, 0]);
        let index_offset = file.len();
        let mut index = vec![0, 4, 2];
        index.extend(b"key2");
        index.extend([0, data_block.len() as u8]);
        index.extend(0u32.to_le_bytes());
        index.extend(1u32.to_le_bytes());
        file.extend(&index);
        file.extend([0, 0, 0, 0, 0]);
        let mut footer = vec![0, 0, index_offset as u8, index.len() as u8];
        footer.resize(40, 0);
        footer.extend(0xdb47_7524_8b80_fb57u64.to_le_bytes());
        file.extend(footer);
        let entries = read_table(&file).unwrap();
        assert_eq!(entries, vec![(b"key1".to_vec(), b"v1".to_vec()), (b"key2".to_vec(), b"v2".to_vec())]);
    }

    /// `SECBIRD_SYNAPSE_DB=<folder> cargo test -p secbird-core real_database -- --ignored --nocapture`
    #[test]
    #[ignore = "needs a copy of a Synapse database"]
    fn real_database() {
        let dir = PathBuf::from(std::env::var_os("SECBIRD_SYNAPSE_DB").expect("SECBIRD_SYNAPSE_DB"));
        for entry in std::fs::read_dir(&dir).unwrap().flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|e| e == "ldb" || e == "sst") {
                let entries = read_table(&std::fs::read(&path).unwrap()).expect("table reads");
                println!("{}: {} entries", path.display(), entries.len());
                for (k, v) in entries.iter().take(8) {
                    println!("  {:?} = {} bytes", String::from_utf8_lossy(k), v.len());
                }
                assert!(!entries.is_empty());
            }
        }
        println!("live tables: {:?}", live_tables(&dir));
        for (product, list) in read_profiles(&dir).unwrap() {
            println!("{product}: {:?}", list.iter().map(|p| p["name"].as_str().unwrap_or("")).collect::<Vec<_>>());
        }
    }

    #[test]
    fn profile_paths() {
        assert_eq!(profile_path("/RZR_x/devices/153/profiles/abc"), Some((153, "abc".into())));
        assert_eq!(profile_path("/RZR_x/devices/153/profiles/"), None);
        assert_eq!(profile_path("/RZR_x/devices/153/main.json"), None);
        assert_eq!(profile_path("/RZR_x/devices/153/calibrationProfiles/undefined"), None);
    }
}
