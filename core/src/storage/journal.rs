//! Recovery journal for unsaved edits (MRK-R6.AC2).
//!
//! Each document with unsaved edits has one record in
//! `.markright/journal/<hash>.mrj`, written atomically. A record holds the
//! document path, the revision the edits started from (so recovery can
//! detect an external change) and the edited text. A checksum line at the
//! end detects a torn or damaged record; damaged records are reported and
//! never deleted automatically.
//!
//! Format (lengths are byte counts in decimal):
//!
//! ```text
//! MRKJ1
//! path <n>\n<n bytes>\n
//! baseline <n>\n<n bytes>\n        (or `baseline-none\n` for a new file)
//! text <n>\n<n bytes>\n
//! end <fnv64 of everything above, 16 hex digits>\n
//! ```

use super::collection::{Collection, content_hash};
use super::error::{StorageError, StorageErrorKind as K, StorageResult};

const MAGIC: &[u8] = b"MRKJ1\n";

/// One journaled document with unsaved edits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryEntry {
    pub path: String,
    /// The on-disk revision the edits were based on (`None` for a file that
    /// was never saved).
    pub baseline: Option<Vec<u8>>,
    /// The unsaved text.
    pub text: Vec<u8>,
}

/// Everything found in the journal at startup.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Recoveries {
    pub entries: Vec<RecoveryEntry>,
    /// Journal files that could not be read or failed their checksum. They
    /// are left on disk.
    pub damaged: Vec<String>,
}

fn field(out: &mut Vec<u8>, tag: &str, data: &[u8]) {
    out.extend_from_slice(format!("{tag} {}\n", data.len()).as_bytes());
    out.extend_from_slice(data);
    out.push(b'\n');
}

pub fn encode(path: &str, baseline: Option<&[u8]>, text: &[u8]) -> Vec<u8> {
    let mut out = MAGIC.to_vec();
    field(&mut out, "path", path.as_bytes());
    match baseline {
        Some(b) => field(&mut out, "baseline", b),
        None => out.extend_from_slice(b"baseline-none\n"),
    }
    field(&mut out, "text", text);
    let sum = content_hash(&out);
    out.extend_from_slice(format!("end {sum:016x}\n").as_bytes());
    out
}

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn line(&mut self) -> Option<&'a str> {
        let rest = &self.data[self.pos..];
        let end = rest.iter().position(|b| *b == b'\n')?;
        self.pos += end + 1;
        std::str::from_utf8(&rest[..end]).ok()
    }
    fn field(&mut self, tag: &str) -> Option<&'a [u8]> {
        let header = self.line()?;
        let len: usize = header.strip_prefix(tag)?.strip_prefix(' ')?.parse().ok()?;
        let end = self.pos.checked_add(len)?;
        if end >= self.data.len() || self.data[end] != b'\n' {
            return None;
        }
        let value = &self.data[self.pos..end];
        self.pos = end + 1;
        Some(value)
    }
}

pub fn decode(data: &[u8]) -> Result<RecoveryEntry, &'static str> {
    if !data.starts_with(MAGIC) {
        return Err("not a journal record");
    }
    let mut r = Reader {
        data,
        pos: MAGIC.len(),
    };
    let path = r.field("path").ok_or("path")?;
    let path = std::str::from_utf8(path).map_err(|_| "path")?.to_owned();
    let baseline = if data[r.pos..].starts_with(b"baseline-none\n") {
        r.pos += "baseline-none\n".len();
        None
    } else {
        Some(r.field("baseline").ok_or("baseline")?.to_vec())
    };
    let text = r.field("text").ok_or("text")?.to_vec();
    let body_end = r.pos;
    let end = r.line().ok_or("missing end")?;
    let sum = u64::from_str_radix(end.strip_prefix("end ").ok_or("end")?, 16).map_err(|_| "end")?;
    if sum != content_hash(&data[..body_end]) || r.pos != data.len() {
        return Err("checksum mismatch");
    }
    Ok(RecoveryEntry {
        path,
        baseline,
        text,
    })
}

impl Collection {
    /// Record unsaved `text` for `rel`, based on revision `baseline`.
    /// Returns whether the record was flushed durably.
    pub fn write_journal(
        &self,
        rel: &str,
        baseline: Option<&[u8]>,
        text: &[u8],
    ) -> StorageResult<bool> {
        self.write_journal_bytes(rel, &encode(rel, baseline, text))
    }

    /// Remove the journal record for `rel` after a successful save.
    pub fn clear_journal(&self, rel: &str) -> StorageResult<()> {
        self.remove_journal(rel)
    }

    /// Unsaved edits left by an earlier session (crash, kill, power loss).
    pub fn recoveries(&self) -> StorageResult<Recoveries> {
        let mut out = Recoveries::default();
        for (name, bytes) in self.read_journal_files()? {
            match bytes.as_deref().map_err(|_| "unreadable").and_then(decode) {
                Ok(entry) if self.journal_file(&entry.path) == name => out.entries.push(entry),
                _ => out.damaged.push(name),
            }
        }
        Ok(out)
    }

    /// Read back the journal record for one document, if any.
    pub fn journal_entry(&self, rel: &str) -> StorageResult<Option<RecoveryEntry>> {
        let r = self.recoveries()?;
        if r.damaged.contains(&self.journal_file(rel)) {
            return Err(StorageError::new(
                K::Corrupt,
                "read recovery journal",
                rel,
                "damaged record",
            ));
        }
        Ok(r.entries.into_iter().find(|e| e.path == rel))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_exact_bytes_and_rejects_damage() {
        let text = b"line\r\nmixed\rend\n\0\xff not utf-8";
        let rec = encode("a/b.mrk", Some(b"old\n"), text);
        let back = decode(&rec).unwrap();
        assert_eq!(back.path, "a/b.mrk");
        assert_eq!(back.baseline.as_deref(), Some(&b"old\n"[..]));
        assert_eq!(back.text, text);
        let none = decode(&encode("n.md", None, b"")).unwrap();
        assert_eq!(none.baseline, None);
        for cut in 0..rec.len() {
            assert!(decode(&rec[..cut]).is_err(), "torn at {cut}");
        }
        let mut flipped = rec.clone();
        let i = flipped.len() / 2;
        flipped[i] ^= 1;
        assert!(decode(&flipped).is_err());
    }
}
