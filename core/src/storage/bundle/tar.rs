//! A strict POSIX ustar writer and reader for bundles.
//!
//! The writer emits only regular-file entries with fixed metadata (mode
//! 0644, owner 0, time 0), so a bundle is reproducible and opens with any
//! `tar` tool. The reader accepts only what the writer emits: ustar magic,
//! a valid header checksum, octal sizes, and regular files. Links,
//! folders, devices, PAX/GNU extension headers and data after the end
//! marker are refused. Path checks happen in the bundle layer.

use std::io::{self, Read, Write};

const BLOCK: usize = 512;
/// Most bytes reserved before an entry's data is read.
const PREALLOCATE_MAX: u64 = 1024 * 1024;

/// Why an archive was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum TarError {
    Io(String),
    /// Damaged or not a ustar archive.
    Corrupt(String),
    /// An entry type other than a regular file.
    Unsupported {
        path: String,
        kind: char,
    },
    /// More entries, or bigger ones, than the limits allow.
    TooLarge(String),
    /// A path that cannot be stored in a ustar header (over 255 bytes or
    /// without a usable split).
    PathTooLong(String),
}

fn io_err(e: io::Error) -> TarError {
    TarError::Io(e.to_string())
}

fn octal(field: &mut [u8], value: u64) {
    let width = field.len() - 1;
    let s = format!("{value:0width$o}");
    field[..width].copy_from_slice(s.as_bytes());
    field[width] = 0;
}

/// Split a path into ustar `prefix` (up to 155 bytes) and `name` (up to
/// 100 bytes) at a `/`.
fn split_path(path: &str) -> Option<(&str, &str)> {
    if path.len() <= 100 {
        return Some(("", path));
    }
    if path.len() > 256 {
        return None;
    }
    let bytes = path.as_bytes();
    (0..bytes.len())
        .filter(|&i| bytes[i] == b'/')
        .find(|&i| i <= 155 && path.len() - i - 1 <= 100 && i > 0)
        .map(|i| (&path[..i], &path[i + 1..]))
}

/// Write one regular file entry.
pub(super) fn write_entry(out: &mut dyn Write, path: &str, data: &[u8]) -> Result<(), TarError> {
    let (prefix, name) = split_path(path).ok_or_else(|| TarError::PathTooLong(path.to_owned()))?;
    let mut h = [0u8; BLOCK];
    h[..name.len()].copy_from_slice(name.as_bytes());
    octal(&mut h[100..108], 0o644);
    octal(&mut h[108..116], 0);
    octal(&mut h[116..124], 0);
    octal(&mut h[124..136], data.len() as u64);
    octal(&mut h[136..148], 0);
    h[156] = b'0';
    h[257..263].copy_from_slice(b"ustar\0");
    h[263..265].copy_from_slice(b"00");
    h[345..345 + prefix.len()].copy_from_slice(prefix.as_bytes());
    h[148..156].copy_from_slice(b"        ");
    let sum: u32 = h.iter().map(|&b| u32::from(b)).sum();
    let s = format!("{sum:06o}\0 ");
    h[148..156].copy_from_slice(s.as_bytes());
    out.write_all(&h).map_err(io_err)?;
    out.write_all(data).map_err(io_err)?;
    let pad = (BLOCK - data.len() % BLOCK) % BLOCK;
    out.write_all(&[0u8; BLOCK][..pad]).map_err(io_err)?;
    Ok(())
}

/// Write the end-of-archive marker (two zero blocks).
pub(super) fn finish(out: &mut dyn Write) -> Result<(), TarError> {
    out.write_all(&[0u8; BLOCK * 2]).map_err(io_err)?;
    out.flush().map_err(io_err)
}

/// Limits applied while reading, before any entry is used.
#[derive(Debug, Clone, Copy)]
pub(super) struct ReadLimits {
    pub max_entries: usize,
    pub max_file_bytes: u64,
    pub max_total_bytes: u64,
}

fn read_block(input: &mut dyn Read, buf: &mut [u8; BLOCK]) -> Result<bool, TarError> {
    let mut filled = 0;
    while filled < BLOCK {
        match input.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(io_err(e)),
        }
    }
    match filled {
        0 => Ok(false),
        BLOCK => Ok(true),
        _ => Err(TarError::Corrupt("the archive ends inside a block".into())),
    }
}

fn parse_octal(field: &[u8], what: &str) -> Result<u64, TarError> {
    let end = field
        .iter()
        .position(|&b| b == 0 || b == b' ')
        .unwrap_or(field.len());
    let digits = &field[..end];
    if digits.is_empty()
        || !digits.iter().all(|b| (b'0'..=b'7').contains(b))
        || field[end..].iter().any(|&b| b != 0 && b != b' ')
    {
        return Err(TarError::Corrupt(format!("the {what} field is not octal")));
    }
    let s = std::str::from_utf8(digits).expect("octal digits are ASCII");
    u64::from_str_radix(s, 8).map_err(|_| TarError::Corrupt(format!("the {what} is too large")))
}

fn c_string(field: &[u8], what: &str) -> Result<String, TarError> {
    let end = field.iter().position(|&b| b == 0).unwrap_or(field.len());
    if field[end..].iter().any(|&b| b != 0) {
        return Err(TarError::Corrupt(format!(
            "the {what} field has data after its end"
        )));
    }
    String::from_utf8(field[..end].to_vec())
        .map_err(|_| TarError::Corrupt(format!("the {what} is not UTF-8")))
}

/// Read every entry into memory, refusing anything the writer would not
/// produce. Sizes are checked against the limits before the data is read.
pub(super) fn read_all(
    input: &mut dyn Read,
    limits: ReadLimits,
) -> Result<Vec<(String, Vec<u8>)>, TarError> {
    let mut entries = Vec::new();
    let mut total: u64 = 0;
    let mut h = [0u8; BLOCK];
    loop {
        if !read_block(input, &mut h)? {
            return Err(TarError::Corrupt("the archive has no end marker".into()));
        }
        if h.iter().all(|&b| b == 0) {
            // End marker: a second zero block, then only zero padding.
            if !read_block(input, &mut h)? || h.iter().any(|&b| b != 0) {
                return Err(TarError::Corrupt("the end marker is incomplete".into()));
            }
            while read_block(input, &mut h)? {
                if h.iter().any(|&b| b != 0) {
                    return Err(TarError::Corrupt(
                        "there is data after the end marker".into(),
                    ));
                }
            }
            return Ok(entries);
        }
        if &h[257..263] != b"ustar\0" || &h[263..265] != b"00" {
            return Err(TarError::Corrupt("an entry is not in ustar format".into()));
        }
        let stored = parse_octal(&h[148..156], "checksum")?;
        let mut sum: u64 = 0;
        for (i, &b) in h.iter().enumerate() {
            sum += if (148..156).contains(&i) {
                32
            } else {
                u64::from(b)
            };
        }
        if sum != stored {
            return Err(TarError::Corrupt(
                "an entry header checksum is wrong".into(),
            ));
        }
        let name = c_string(&h[0..100], "name")?;
        let prefix = c_string(&h[345..500], "prefix")?;
        let path = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}/{name}")
        };
        let kind = h[156];
        if kind != b'0' && kind != 0 {
            return Err(TarError::Unsupported {
                path,
                kind: char::from(kind),
            });
        }
        // A regular file carries no link target (MRK-79): the writer never
        // sets one, and a reader that honored it would follow it.
        if h[157..257].iter().any(|&b| b != 0) {
            return Err(TarError::Corrupt(format!("{path} has a link target")));
        }
        let size = parse_octal(&h[124..136], "size")?;
        if entries.len() >= limits.max_entries {
            return Err(TarError::TooLarge(format!(
                "the bundle has more than {} files",
                limits.max_entries
            )));
        }
        if size > limits.max_file_bytes {
            return Err(TarError::TooLarge(format!(
                "{path} is {size} bytes; the limit is {} bytes",
                limits.max_file_bytes
            )));
        }
        total = total.saturating_add(size);
        if total > limits.max_total_bytes {
            return Err(TarError::TooLarge(format!(
                "the bundle is over {} bytes",
                limits.max_total_bytes
            )));
        }
        let padded = size.div_ceil(BLOCK as u64) * BLOCK as u64;
        // Reserve only a little up front (MRK-79): the size field is not
        // trusted until the data has arrived, so a 512-byte header cannot
        // make the reader allocate the whole per-file limit.
        let mut data = Vec::with_capacity(size.min(PREALLOCATE_MAX) as usize);
        input.take(padded).read_to_end(&mut data).map_err(io_err)?;
        if data.len() as u64 != padded {
            return Err(TarError::Corrupt(format!("{path} is cut short")));
        }
        // The padding is zeros, as the writer emits it, so no bytes in the
        // archive are silently ignored.
        if data[size as usize..].iter().any(|&b| b != 0) {
            return Err(TarError::Corrupt(format!(
                "{path} has data in its block padding"
            )));
        }
        data.truncate(size as usize);
        entries.push((path, data));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIMITS: ReadLimits = ReadLimits {
        max_entries: 10,
        max_file_bytes: 1 << 20,
        max_total_bytes: 1 << 20,
    };

    /// Recompute the checksum of the first header after a test edits it.
    fn reseal(archive: &mut [u8]) {
        archive[148..156].copy_from_slice(b"        ");
        let sum: u32 = archive[..BLOCK].iter().map(|&b| u32::from(b)).sum();
        archive[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
    }

    #[test]
    fn numeric_fields_are_strict_octal() {
        assert_eq!(parse_octal(b"0000644\0", "mode"), Ok(0o644));
        assert_eq!(parse_octal(b"00000000017 ", "size"), Ok(0o17));
        for bad in [
            &b"\0\0\0\0\0\0\0\0"[..], // empty
            b"0000008\0",             // not octal
            b"00 0001\0",             // data after the end
            b"\x80\0\0\0\0\0\0\x10",  // GNU base-256
            b"-000001\0",             // sign
            b"+000001\0",
        ] {
            assert!(parse_octal(bad, "size").is_err(), "{bad:?}");
        }
        // Twelve octal digits with no terminator still fit in u64.
        assert_eq!(parse_octal(b"777777777777", "size"), Ok(0o777777777777));
    }

    #[test]
    fn a_huge_size_field_does_not_allocate_it() {
        // A header that claims the whole limit, followed by nothing. The
        // reader must fail on the missing data, not reserve 256 MiB first.
        let mut out = Vec::new();
        write_entry(&mut out, "a.txt", b"").unwrap();
        octal(&mut out[124..136], 200 * 1024 * 1024);
        reseal(&mut out);
        let limits = ReadLimits {
            max_entries: 10,
            max_file_bytes: 256 * 1024 * 1024,
            max_total_bytes: 512 * 1024 * 1024,
        };
        assert!(matches!(
            read_all(&mut out.as_slice(), limits),
            Err(TarError::Corrupt(_))
        ));
    }

    #[test]
    fn round_trip_with_long_paths() {
        let long = format!("source/{}/{}.md", "d".repeat(120), "f".repeat(90));
        let mut out = Vec::new();
        write_entry(&mut out, "a.txt", b"hello").unwrap();
        write_entry(&mut out, &long, b"").unwrap();
        finish(&mut out).unwrap();
        let got = read_all(&mut out.as_slice(), LIMITS).unwrap();
        assert_eq!(
            got,
            vec![("a.txt".into(), b"hello".to_vec()), (long, Vec::new())]
        );
        assert!(matches!(
            write_entry(&mut Vec::new(), &"x".repeat(300), b""),
            Err(TarError::PathTooLong(_))
        ));
    }

    #[test]
    fn damaged_archives_are_refused() {
        let mut out = Vec::new();
        write_entry(&mut out, "a.txt", b"hello").unwrap();
        finish(&mut out).unwrap();
        let mut bad = out.clone();
        bad[0] = b'b';
        assert!(matches!(
            read_all(&mut bad.as_slice(), LIMITS),
            Err(TarError::Corrupt(_))
        ));
        let mut link = out.clone();
        link[156] = b'2';
        assert!(matches!(
            read_all(&mut link.as_slice(), LIMITS),
            Err(TarError::Corrupt(_))
        ));
        // With a fixed checksum, the link type itself is refused.
        reseal(&mut link);
        assert!(matches!(
            read_all(&mut link.as_slice(), LIMITS),
            Err(TarError::Unsupported { kind: '2', .. })
        ));
        // A regular file with a link target, and non-zero block padding.
        let mut target = out.clone();
        target[157..163].copy_from_slice(b"/etc/x");
        reseal(&mut target);
        assert!(matches!(
            read_all(&mut target.as_slice(), LIMITS),
            Err(TarError::Corrupt(_))
        ));
        let mut padding = out.clone();
        padding[512 + 5] = b'!';
        assert!(matches!(
            read_all(&mut padding.as_slice(), LIMITS),
            Err(TarError::Corrupt(_))
        ));
        let cut = &out[..600];
        assert!(read_all(&mut &cut[..], LIMITS).is_err());
        let mut trailing = out.clone();
        trailing.extend_from_slice(&[1u8; 512]);
        assert!(read_all(&mut trailing.as_slice(), LIMITS).is_err());
        let small = ReadLimits {
            max_file_bytes: 4,
            ..LIMITS
        };
        assert!(matches!(
            read_all(&mut out.as_slice(), small),
            Err(TarError::TooLarge(_))
        ));
    }
}
