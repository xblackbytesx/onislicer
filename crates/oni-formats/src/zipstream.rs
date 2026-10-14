// SPDX-License-Identifier: AGPL-3.0-or-later
//! A minimal **streaming** ZIP writer for archives of already-compressed entries (PNG layers).
//!
//! Each entry is written straight to the output the moment it is added, so an archive of thousands
//! of layers never exists in memory: only the central-directory bookkeeping (name, CRC, size,
//! offset per entry) is kept until [`ZipStream::finish`]. Entries are *stored* (PNG is already
//! deflated, compressing it again only costs time) and their size and CRC are known before the
//! local header is written, so there are no data descriptors, which keeps the output readable by
//! the simplest parsers. Zip64 records are added only when the archive needs them (more than
//! 65 535 entries, or a central directory past 4 GiB), exactly as the spec prescribes.
//!
//! Needs only `Write`, not `Seek`, which is what lets it sit behind the streaming
//! [`crate::FormatWriter`] contract.

use std::io::{self, Write};

const LOCAL_SIG: u32 = 0x0403_4b50;
const CENTRAL_SIG: u32 = 0x0201_4b50;
const EOCD_SIG: u32 = 0x0605_4b50;
const ZIP64_EOCD_SIG: u32 = 0x0606_4b50;
const ZIP64_LOCATOR_SIG: u32 = 0x0706_4b50;
/// "Version needed": 2.0 for a plain stored entry, 4.5 once Zip64 fields are involved.
const VERSION_BASIC: u16 = 20;
const VERSION_ZIP64: u16 = 45;
/// DOS date 1980-01-01, time 00:00: a fixed timestamp keeps the output deterministic.
const DOS_DATE: u16 = (1 << 5) | 1;

struct Entry {
    name: String,
    crc: u32,
    size: u32,
    offset: u64,
}

/// Streaming writer state. Add entries in order with [`Self::add`], then call [`Self::finish`].
#[derive(Default)]
pub struct ZipStream {
    entries: Vec<Entry>,
    /// Bytes written so far = offset of the next local header.
    pos: u64,
}

impl ZipStream {
    pub fn new() -> Self {
        Self::default()
    }

    /// Write one stored entry (local header + data) to `out`. A single entry must be under 4 GiB,
    /// which a layer image always is.
    pub fn add(&mut self, out: &mut dyn Write, name: &str, data: &[u8]) -> io::Result<()> {
        let size = u32::try_from(data.len())
            .ok()
            .filter(|&s| s != u32::MAX)
            .ok_or_else(|| io::Error::other(format!("zip entry `{name}` is over 4 GiB")))?;
        let name_len =
            u16::try_from(name.len()).map_err(|_| io::Error::other("zip entry name too long"))?;
        let crc = crc32fast::hash(data);
        let mut h = Vec::with_capacity(30 + name.len());
        put32(&mut h, LOCAL_SIG);
        put16(&mut h, VERSION_BASIC);
        put16(&mut h, 0); // flags: no data descriptor, no encryption
        put16(&mut h, 0); // method: stored
        put16(&mut h, 0); // mod time
        put16(&mut h, DOS_DATE);
        put32(&mut h, crc);
        put32(&mut h, size); // compressed
        put32(&mut h, size); // uncompressed
        put16(&mut h, name_len);
        put16(&mut h, 0); // extra length
        h.extend_from_slice(name.as_bytes());
        out.write_all(&h)?;
        out.write_all(data)?;
        self.entries.push(Entry {
            name: name.to_string(),
            crc,
            size,
            offset: self.pos,
        });
        self.pos += h.len() as u64 + data.len() as u64;
        Ok(())
    }

    /// Write the central directory and end records.
    pub fn finish(self, out: &mut dyn Write) -> io::Result<()> {
        let cd_start = self.pos;
        let mut cd = Vec::with_capacity(self.entries.len() * 64);
        for e in &self.entries {
            let far = e.offset >= u32::MAX as u64;
            put32(&mut cd, CENTRAL_SIG);
            put16(&mut cd, VERSION_ZIP64); // made by
            put16(&mut cd, if far { VERSION_ZIP64 } else { VERSION_BASIC });
            put16(&mut cd, 0); // flags
            put16(&mut cd, 0); // method: stored
            put16(&mut cd, 0); // mod time
            put16(&mut cd, DOS_DATE);
            put32(&mut cd, e.crc);
            put32(&mut cd, e.size);
            put32(&mut cd, e.size);
            put16(&mut cd, e.name.len() as u16);
            put16(&mut cd, if far { 12 } else { 0 }); // extra length
            put16(&mut cd, 0); // comment length
            put16(&mut cd, 0); // disk number start
            put16(&mut cd, 0); // internal attributes
            put32(&mut cd, 0); // external attributes
            put32(&mut cd, if far { u32::MAX } else { e.offset as u32 });
            cd.extend_from_slice(e.name.as_bytes());
            if far {
                // Zip64 extended information: only the field that overflowed (the offset).
                put16(&mut cd, 0x0001);
                put16(&mut cd, 8);
                put64(&mut cd, e.offset);
            }
        }
        let cd_size = cd.len() as u64;
        let count = self.entries.len() as u64;
        let zip64 =
            count >= u16::MAX as u64 || cd_start >= u32::MAX as u64 || cd_size >= u32::MAX as u64;
        if zip64 {
            let eocd64_at = cd_start + cd_size;
            put32(&mut cd, ZIP64_EOCD_SIG);
            put64(&mut cd, 44); // size of the remaining record
            put16(&mut cd, VERSION_ZIP64);
            put16(&mut cd, VERSION_ZIP64);
            put32(&mut cd, 0); // this disk
            put32(&mut cd, 0); // disk with the central directory
            put64(&mut cd, count);
            put64(&mut cd, count);
            put64(&mut cd, cd_size);
            put64(&mut cd, cd_start);
            put32(&mut cd, ZIP64_LOCATOR_SIG);
            put32(&mut cd, 0); // disk with the zip64 end record
            put64(&mut cd, eocd64_at);
            put32(&mut cd, 1); // total disks
        }
        let clamp16 = |v: u64| v.min(u16::MAX as u64) as u16;
        let clamp32 = |v: u64| v.min(u32::MAX as u64) as u32;
        put32(&mut cd, EOCD_SIG);
        put16(&mut cd, 0);
        put16(&mut cd, 0);
        put16(&mut cd, clamp16(count));
        put16(&mut cd, clamp16(count));
        put32(&mut cd, clamp32(cd_size));
        put32(&mut cd, clamp32(cd_start));
        put16(&mut cd, 0); // comment length
        out.write_all(&cd)
    }
}

fn put16(b: &mut Vec<u8>, v: u16) {
    b.extend_from_slice(&v.to_le_bytes());
}
fn put32(b: &mut Vec<u8>, v: u32) {
    b.extend_from_slice(&v.to_le_bytes());
}
fn put64(b: &mut Vec<u8>, v: u64) {
    b.extend_from_slice(&v.to_le_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Cursor, Read};

    fn read_back(bytes: Vec<u8>) -> zip::ZipArchive<Cursor<Vec<u8>>> {
        zip::ZipArchive::new(Cursor::new(bytes)).expect("a standard reader must open it")
    }

    #[test]
    fn entries_round_trip_through_a_standard_reader() {
        let mut out = Vec::new();
        let mut z = ZipStream::new();
        z.add(&mut out, "a.json", b"{\"x\":1}").unwrap();
        z.add(&mut out, "1.png", &[0u8, 1, 2, 3, 255]).unwrap();
        z.add(&mut out, "empty", b"").unwrap();
        z.finish(&mut out).unwrap();
        let mut a = read_back(out);
        assert_eq!(a.len(), 3);
        let mut s = String::new();
        a.by_name("a.json").unwrap().read_to_string(&mut s).unwrap();
        assert_eq!(s, "{\"x\":1}");
        let mut b = Vec::new();
        a.by_name("1.png").unwrap().read_to_end(&mut b).unwrap();
        assert_eq!(b, [0, 1, 2, 3, 255]);
    }

    /// More entries than the classic end record can count: the Zip64 records must take over.
    #[test]
    fn more_than_65535_entries_use_zip64() {
        let mut out = Vec::new();
        let mut z = ZipStream::new();
        for i in 0..70_000u32 {
            z.add(&mut out, &format!("{i}.png"), &i.to_le_bytes())
                .unwrap();
        }
        z.finish(&mut out).unwrap();
        let mut a = read_back(out);
        assert_eq!(a.len(), 70_000);
        let mut b = Vec::new();
        a.by_name("69999.png").unwrap().read_to_end(&mut b).unwrap();
        assert_eq!(b, 69_999u32.to_le_bytes());
    }
}
