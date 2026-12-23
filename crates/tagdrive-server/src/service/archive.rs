//! Folder download as a ZIP stream (`GET /nodes/{id}/archive`).
//!
//! Entries are stored (no compression: the data is usually already compressed and this keeps the CPU cost flat),
//! written in one pass with a data descriptor, so memory stays bounded however large the folder is. ZIP64 records
//! are always used, which removes every 4 GiB / 65535-entry limit. Like a file download, the stream aborts (rather
//! than substituting bytes) if a block disappears mid-way.

use std::collections::HashMap;
use std::io;

use bytes::Bytes;
use futures_util::{Stream, StreamExt as _};
use tagdrive_core::{NodeId, UserId};
use tagdrive_db::nodes::{KIND_FILE, KIND_FOLDER};
use tokio::sync::mpsc;

use super::storage::StorageService;
use super::{authz, ServiceError, ServiceResult};

/// Upper bounds of one archive's plan (held in memory until the stream ends).
const MAX_ENTRIES: usize = 200_000;
const MAX_PATH_BYTES: usize = 32 * 1024 * 1024;

/// One file of the archive.
#[derive(Debug, Clone)]
pub struct ArchiveEntry {
    /// Path inside the archive, `/`-separated, folders end with `/`.
    pub path: String,
    /// `Some((revision id, size))` for files.
    pub file: Option<(String, u64)>,
    /// Modification time, Unix milliseconds.
    pub mtime_ms: i64,
}

/// What `GET /nodes/{id}/archive` serves.
#[derive(Debug, Clone)]
pub struct ArchivePlan {
    pub name: String,
    pub entries: Vec<ArchiveEntry>,
}

impl StorageService {
    /// The live subtree of folder `id` as archive entries (the folder itself is the top-level directory).
    pub async fn archive_plan(&self, user: UserId, id: NodeId) -> ServiceResult<ArchivePlan> {
        let mut conn = self.db().read().await?;
        let root = authz::node(&mut conn, &user.to_string(), id).await?;
        if root.kind != KIND_FOLDER {
            return Err(ServiceError::NotAFolder);
        }
        let rows = tagdrive_db::nodes::subtree_bottom_up(&mut conn, &root.id).await?;
        // Live nodes; for a trashed root, the items trashed together with it (not ones trashed separately before).
        let mut live: Vec<_> = rows
            .into_iter()
            .filter(|r| match &root.trash_root_id {
                Some(t) => r.node.trash_root_id.as_deref() == Some(t.as_str()),
                None => r.node.trashed_at.is_none(),
            })
            .collect();
        live.sort_by_key(|r| r.depth);
        // Directory prefix (with trailing `/`) of every folder seen so far.
        let mut dirs: HashMap<String, String> = HashMap::new();
        let mut entries = Vec::with_capacity(live.len().min(MAX_ENTRIES));
        let mut path_bytes = 0usize;
        // The drive root has an empty name.
        let root_name = if root.name.is_empty() {
            "Drive"
        } else {
            root.name.as_str()
        };
        for r in live {
            let n = r.node;
            let name = if n.id == root.id {
                root_name
            } else {
                n.name.as_str()
            }
            .replace(['/', '\\'], "_");
            let path = if n.id == root.id {
                format!("{name}/")
            } else {
                match n.parent_id.as_ref().and_then(|p| dirs.get(p)) {
                    Some(parent) => format!("{parent}{name}"),
                    None => continue, // parent is not part of the archive
                }
            };
            path_bytes += path.len();
            if entries.len() >= MAX_ENTRIES
                || path_bytes > MAX_PATH_BYTES
                || path.len() >= usize::from(u16::MAX)
            {
                return Err(ServiceError::PayloadTooLarge(
                    "folder is too large to archive".into(),
                ));
            }
            if n.kind == KIND_FOLDER {
                let dir = if n.id == root.id {
                    path
                } else {
                    format!("{path}/")
                };
                dirs.insert(n.id.clone(), dir.clone());
                entries.push(ArchiveEntry {
                    path: dir,
                    file: None,
                    mtime_ms: n.updated_at,
                });
            } else if n.kind == KIND_FILE {
                let Some(rev) = n.current_revision_id else {
                    continue;
                };
                entries.push(ArchiveEntry {
                    path,
                    file: Some((rev, u64::try_from(n.size).unwrap_or(0))),
                    mtime_ms: n.updated_at,
                });
            }
        }
        Ok(ArchivePlan {
            name: root_name.to_owned(),
            entries,
        })
    }

    /// Streams the archive described by `plan`.
    pub fn archive_stream(
        &self,
        plan: ArchivePlan,
    ) -> impl Stream<Item = io::Result<Bytes>> + Send + 'static {
        let (tx, rx) = mpsc::channel::<io::Result<Bytes>>(2);
        let svc = self.clone();
        tokio::spawn(async move {
            if let Err(e) = svc.write_archive(&plan, &tx).await {
                tracing::warn!(error = %e, "archive aborted");
                let _ = tx.send(Err(e)).await;
            }
        });
        futures_util::stream::unfold(rx, |mut rx| async move {
            rx.recv().await.map(|item| (item, rx))
        })
    }

    async fn write_archive(
        &self,
        plan: &ArchivePlan,
        tx: &mpsc::Sender<io::Result<Bytes>>,
    ) -> io::Result<()> {
        let mut offset = 0u64;
        let mut central: Vec<Central> = Vec::with_capacity(plan.entries.len());
        macro_rules! emit {
            ($b:expr) => {{
                let b: Vec<u8> = $b;
                offset += b.len() as u64;
                if tx.send(Ok(Bytes::from(b))).await.is_err() {
                    return Ok(()); // client went away
                }
            }};
        }
        for e in &plan.entries {
            let (dos_time, dos_date) = dos_datetime(e.mtime_ms);
            let local_offset = offset;
            emit!(local_header(&e.path, e.file.is_some(), dos_time, dos_date));
            let (mut crc, mut size) = (Crc32::new(), 0u64);
            if let Some((rev, len)) = &e.file {
                let mut s = Box::pin(self.stream_range(rev.clone(), 0, *len));
                while let Some(chunk) = s.next().await {
                    let chunk = chunk?;
                    crc.update(&chunk);
                    size += chunk.len() as u64;
                    offset += chunk.len() as u64;
                    if tx.send(Ok(chunk)).await.is_err() {
                        return Ok(());
                    }
                }
                if size != *len {
                    return Err(io::Error::other("file shorter than its revision"));
                }
                let crc = crc.finish();
                emit!(data_descriptor(crc, size));
                central.push(Central::new(e, dos_time, dos_date, crc, size, local_offset));
            } else {
                central.push(Central::new(e, dos_time, dos_date, 0, 0, local_offset));
            }
        }
        let cd_start = offset;
        for c in &central {
            emit!(c.encode());
        }
        let cd_size = offset - cd_start;
        let end = end_records(central.len() as u64, cd_size, cd_start, offset);
        let _ = tx.send(Ok(Bytes::from(end))).await;
        Ok(())
    }
}

const VERSION: u16 = 45; // ZIP64
const FLAG_DESCRIPTOR: u16 = 1 << 3;
const FLAG_UTF8: u16 = 1 << 11;

fn put16(v: &mut Vec<u8>, x: u16) {
    v.extend_from_slice(&x.to_le_bytes());
}
fn put32(v: &mut Vec<u8>, x: u32) {
    v.extend_from_slice(&x.to_le_bytes());
}
fn put64(v: &mut Vec<u8>, x: u64) {
    v.extend_from_slice(&x.to_le_bytes());
}

/// Local file header; sizes/CRC follow in the data descriptor (a ZIP64 extra marks 8-byte sizes there).
fn local_header(path: &str, is_file: bool, time: u16, date: u16) -> Vec<u8> {
    let mut v = Vec::with_capacity(30 + path.len() + 20);
    put32(&mut v, 0x0403_4b50);
    put16(&mut v, VERSION);
    put16(
        &mut v,
        FLAG_UTF8 | if is_file { FLAG_DESCRIPTOR } else { 0 },
    );
    put16(&mut v, 0); // stored
    put16(&mut v, time);
    put16(&mut v, date);
    put32(&mut v, 0); // crc (descriptor)
    put32(&mut v, if is_file { 0xFFFF_FFFF } else { 0 });
    put32(&mut v, if is_file { 0xFFFF_FFFF } else { 0 });
    put16(&mut v, path.len() as u16);
    put16(&mut v, if is_file { 20 } else { 0 });
    v.extend_from_slice(path.as_bytes());
    if is_file {
        put16(&mut v, 1); // ZIP64 extra
        put16(&mut v, 16);
        put64(&mut v, 0);
        put64(&mut v, 0);
    }
    v
}

fn data_descriptor(crc: u32, size: u64) -> Vec<u8> {
    let mut v = Vec::with_capacity(24);
    put32(&mut v, 0x0807_4b50);
    put32(&mut v, crc);
    put64(&mut v, size); // compressed
    put64(&mut v, size); // uncompressed
    v
}

struct Central {
    path: String,
    is_file: bool,
    time: u16,
    date: u16,
    crc: u32,
    size: u64,
    offset: u64,
}

impl Central {
    fn new(e: &ArchiveEntry, time: u16, date: u16, crc: u32, size: u64, offset: u64) -> Self {
        Self {
            path: e.path.clone(),
            is_file: e.file.is_some(),
            time,
            date,
            crc,
            size,
            offset,
        }
    }

    fn encode(&self) -> Vec<u8> {
        let mut v = Vec::with_capacity(46 + self.path.len() + 28);
        put32(&mut v, 0x0201_4b50);
        put16(&mut v, (3 << 8) | VERSION); // made by: Unix
        put16(&mut v, VERSION);
        put16(
            &mut v,
            FLAG_UTF8 | if self.is_file { FLAG_DESCRIPTOR } else { 0 },
        );
        put16(&mut v, 0);
        put16(&mut v, self.time);
        put16(&mut v, self.date);
        put32(&mut v, self.crc);
        put32(&mut v, 0xFFFF_FFFF);
        put32(&mut v, 0xFFFF_FFFF);
        put16(&mut v, self.path.len() as u16);
        put16(&mut v, 28); // ZIP64 extra: sizes + offset
        put16(&mut v, 0); // comment
        put16(&mut v, 0); // disk
        put16(&mut v, 0); // internal attrs
        let mode: u32 = if self.is_file { 0o100_644 } else { 0o040_755 };
        put32(&mut v, mode << 16);
        put32(&mut v, 0xFFFF_FFFF);
        v.extend_from_slice(self.path.as_bytes());
        put16(&mut v, 1);
        put16(&mut v, 24);
        put64(&mut v, self.size);
        put64(&mut v, self.size);
        put64(&mut v, self.offset);
        v
    }
}

fn end_records(entries: u64, cd_size: u64, cd_start: u64, zip64_eocd_at: u64) -> Vec<u8> {
    let mut v = Vec::with_capacity(98);
    put32(&mut v, 0x0606_4b50); // ZIP64 end of central directory
    put64(&mut v, 44);
    put16(&mut v, VERSION);
    put16(&mut v, VERSION);
    put32(&mut v, 0);
    put32(&mut v, 0);
    put64(&mut v, entries);
    put64(&mut v, entries);
    put64(&mut v, cd_size);
    put64(&mut v, cd_start);
    put32(&mut v, 0x0706_4b50); // locator
    put32(&mut v, 0);
    put64(&mut v, zip64_eocd_at);
    put32(&mut v, 1);
    put32(&mut v, 0x0605_4b50); // classic end record, all fields saturated
    put16(&mut v, 0);
    put16(&mut v, 0);
    put16(&mut v, 0xFFFF);
    put16(&mut v, 0xFFFF);
    put32(&mut v, 0xFFFF_FFFF);
    put32(&mut v, 0xFFFF_FFFF);
    put16(&mut v, 0);
    v
}

/// MS-DOS `(time, date)` of a Unix-millisecond timestamp (UTC; clamped to the format's 1980–2107 range).
fn dos_datetime(ms: i64) -> (u16, u16) {
    let secs = ms.div_euclid(1000);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    // Civil-from-days (Howard Hinnant).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    if !(1980..=2107).contains(&y) {
        return (0, (1 << 5) | 1); // 1980-01-01
    }
    let time = ((rem / 3600) << 11) | ((rem % 3600 / 60) << 5) | (rem % 60 / 2);
    let date = ((y - 1980) << 9) | (m << 5) | d;
    (time as u16, date as u16)
}

/// Incremental CRC-32 (IEEE).
struct Crc32(u32);

impl Crc32 {
    fn new() -> Self {
        Self(0xFFFF_FFFF)
    }
    fn update(&mut self, data: &[u8]) {
        static TABLE: std::sync::OnceLock<[u32; 256]> = std::sync::OnceLock::new();
        let t = TABLE.get_or_init(|| {
            let mut t = [0u32; 256];
            for (i, e) in t.iter_mut().enumerate() {
                let mut c = i as u32;
                for _ in 0..8 {
                    c = if c & 1 != 0 {
                        0xEDB8_8320 ^ (c >> 1)
                    } else {
                        c >> 1
                    };
                }
                *e = c;
            }
            t
        });
        for &b in data {
            self.0 = t[((self.0 ^ u32::from(b)) & 0xFF) as usize] ^ (self.0 >> 8);
        }
    }
    fn finish(&self) -> u32 {
        !self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc32_known_value() {
        let mut c = Crc32::new();
        c.update(b"123456789");
        assert_eq!(c.finish(), 0xCBF4_3926);
    }

    #[test]
    fn dos_time() {
        // 2024-03-05 13:46:08 UTC
        let (t, d) = dos_datetime(1_709_646_368_000);
        assert_eq!(d, ((2024 - 1980) << 9) | (3 << 5) | 5);
        assert_eq!(t, (13 << 11) | (46 << 5) | 4);
        assert_eq!(dos_datetime(0).1, (1 << 5) | 1);
    }
}
