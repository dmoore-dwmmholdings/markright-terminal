//! Source coordinates. Native Comrak positions are one-based UTF-8 byte
//! columns with inclusive ends; editor spans are zero-based UTF-16 half-open
//! offsets (format 0.1, "Errors, ranges and evolution").

/// A half-open range into the exact source, in UTF-8 bytes and UTF-16 code
/// units, plus the one-based line of its start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    pub line: usize,
    pub start: usize,
    pub end: usize,
    pub utf16_start: usize,
    pub utf16_end: usize,
}

/// Line starts for LF, CRLF and CR line endings, over the exact source.
#[derive(Clone, Debug)]
pub struct LineIndex {
    starts: Vec<usize>,
    len: usize,
    /// `(byte, utf16)` at char boundaries about every `UTF16_STEP` bytes, so
    /// `span` maps offsets without counting from the start (MRK-69). Empty
    /// for ASCII sources, where both offsets are equal.
    utf16: Vec<(usize, usize)>,
}

const UTF16_STEP: usize = 64;

impl LineIndex {
    pub fn new(source: &str) -> Self {
        let bytes = source.as_bytes();
        let mut starts = vec![0];
        let mut i = 0;
        while i < bytes.len() {
            match bytes[i] {
                b'\r' => {
                    if bytes.get(i + 1) == Some(&b'\n') {
                        i += 1;
                    }
                    starts.push(i + 1);
                }
                b'\n' => starts.push(i + 1),
                _ => {}
            }
            i += 1;
        }
        let mut utf16 = vec![];
        if !source.is_ascii() {
            utf16.push((0, 0));
            let mut u = 0;
            let mut next = UTF16_STEP;
            for (b, c) in source.char_indices() {
                if b >= next {
                    utf16.push((b, u));
                    next = b + UTF16_STEP;
                }
                u += c.len_utf16();
            }
        }
        LineIndex {
            starts,
            len: bytes.len(),
            utf16,
        }
    }

    /// UTF-16 offset of a byte offset in the indexed source. Panics on an
    /// offset that is not a scalar boundary, as `span` documents.
    fn utf16_at(&self, source: &str, byte: usize) -> usize {
        assert!(source.is_char_boundary(byte), "scalar boundary");
        if self.utf16.is_empty() {
            return byte;
        }
        let i = self.utf16.partition_point(|&(b, _)| b <= byte) - 1;
        let (b, u) = self.utf16[i];
        u + source[b..byte].encode_utf16().count()
    }

    /// Number of physical lines (a trailing line ending starts an empty line).
    pub fn line_count(&self) -> usize {
        self.starts.len()
    }

    /// Byte offset of the start of a one-based line.
    pub fn line_start(&self, line: usize) -> Option<usize> {
        line.checked_sub(1)
            .and_then(|i| self.starts.get(i))
            .copied()
    }

    /// One-based line containing a byte offset.
    pub fn line_of(&self, byte: usize) -> usize {
        match self.starts.binary_search(&byte) {
            Ok(i) => i + 1,
            Err(i) => i,
        }
    }

    /// Byte range of a one-based line, without its line ending.
    pub fn line_range(&self, source: &str, line: usize) -> Option<(usize, usize)> {
        let start = self.line_start(line)?;
        let mut end = self.line_start(line + 1).unwrap_or(self.len);
        let b = source.as_bytes();
        if end > start && b[end - 1] == b'\n' {
            end -= 1;
        }
        if end > start && b[end - 1] == b'\r' {
            end -= 1;
        }
        Some((start, end))
    }

    /// Map a Comrak source position to a half-open byte range. Returns `None`
    /// for unspecified (zero) starts, out-of-range lines, reversed ranges and
    /// offsets that are not UTF-8 scalar boundaries.
    pub fn byte_range(
        &self,
        source: &str,
        pos: comrak::nodes::Sourcepos,
    ) -> Option<(usize, usize)> {
        if pos.start.line == 0 || pos.start.column == 0 || pos.end.line == 0 {
            return None;
        }
        let start = self.line_start(pos.start.line)? + pos.start.column - 1;
        // An end column of 0 means "before the first byte of that line".
        let end = (self.line_start(pos.end.line)? + pos.end.column).min(self.len);
        if start > end || !source.is_char_boundary(start) || !source.is_char_boundary(end) {
            return None;
        }
        Some((start, end))
    }

    /// Build a full span from a byte range. Panics only on a non-boundary
    /// offset, which callers exclude.
    pub fn span(&self, source: &str, start: usize, end: usize) -> Span {
        Span {
            line: self.line_of(start),
            start,
            end,
            utf16_start: self.utf16_at(source, start),
            utf16_end: self.utf16_at(source, end),
        }
    }
}

/// UTF-16 offset of a byte offset, or `None` for a mid-scalar offset.
pub fn utf16_offset(source: &str, byte: usize) -> Option<usize> {
    source.get(..byte).map(|s| s.encode_utf16().count())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_endings_are_indexed_without_normalizing() {
        let s = "a\r\nb\rc\nd";
        let ix = LineIndex::new(s);
        assert_eq!(ix.line_count(), 4);
        assert_eq!(ix.line_range(s, 1), Some((0, 1)));
        assert_eq!(ix.line_range(s, 2), Some((3, 4)));
        assert_eq!(ix.line_range(s, 3), Some((5, 6)));
        assert_eq!(ix.line_range(s, 4), Some((7, 8)));
        assert_eq!(ix.line_of(4), 2);
    }

    #[test]
    fn mid_scalar_offsets_are_rejected() {
        let s = "a\u{1F600}e\u{301}\u{4E2D}";
        assert_eq!(utf16_offset(s, 1), Some(1));
        assert_eq!(utf16_offset(s, 5), Some(3));
        for b in [2, 3, 4, 7, 9, 10] {
            assert_eq!(utf16_offset(s, b), None);
        }
        assert_eq!(utf16_offset(s, s.len()), Some(6));
    }

    #[test]
    fn indexed_utf16_offsets_match_counting() {
        let mut s = String::new();
        for i in 0..400 {
            s.push_str(if i % 3 == 0 {
                "a\u{1F600}é\r\n"
            } else {
                "plain text line\n"
            });
        }
        let ix = LineIndex::new(&s);
        for b in (0..=s.len()).filter(|&b| s.is_char_boundary(b)) {
            let span = ix.span(&s, b, b);
            assert_eq!(Some(span.utf16_start), utf16_offset(&s, b), "byte {b}");
        }
    }
}
