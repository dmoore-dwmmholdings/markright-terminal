//! Three-way line merge that refuses anything it cannot prove safe.
//!
//! Lines keep their own line ends, so the bytes of every untouched line are
//! kept exactly (LF, CRLF and a missing final newline alike). Two edits
//! merge only when they change base ranges that neither overlap nor touch.
//! An insertion at the same place as another change, adjacent changes,
//! non-UTF-8 input and inputs too large for the exact diff all count as
//! overlap: the caller keeps both versions instead.

/// Largest diff table (base lines times other lines, after the common
/// prefix and suffix are removed). Larger inputs are reported as overlap.
const MAX_DIFF_CELLS: usize = 4_000_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TextMerge {
    /// Both sides' changes applied.
    Clean(Vec<u8>),
    /// The changes overlap or the merge cannot be shown to be safe.
    Overlap,
}

#[derive(Debug, PartialEq, Eq)]
struct Hunk<'a> {
    start: usize,
    end: usize,
    lines: Vec<&'a [u8]>,
}

fn lines(bytes: &[u8]) -> Vec<&[u8]> {
    bytes.split_inclusive(|b| *b == b'\n').collect()
}

/// Changes that turn `base` into `other`, in base order, or `None` when the
/// diff is too large to compute exactly.
fn diff<'a>(base: &[&'a [u8]], other: &[&'a [u8]]) -> Option<Vec<Hunk<'a>>> {
    let mut pre = 0;
    while pre < base.len() && pre < other.len() && base[pre] == other[pre] {
        pre += 1;
    }
    let mut suf = 0;
    while suf < base.len() - pre
        && suf < other.len() - pre
        && base[base.len() - 1 - suf] == other[other.len() - 1 - suf]
    {
        suf += 1;
    }
    let a = &base[pre..base.len() - suf];
    let b = &other[pre..other.len() - suf];
    if a.is_empty() && b.is_empty() {
        return Some(Vec::new());
    }
    let (n, m) = (a.len(), b.len());
    if (n + 1).saturating_mul(m + 1) > MAX_DIFF_CELLS {
        return None;
    }
    // lcs[i][j] = longest common subsequence of a[i..] and b[j..].
    let w = m + 1;
    let mut lcs = vec![0u32; (n + 1) * w];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            lcs[i * w + j] = if a[i] == b[j] {
                lcs[(i + 1) * w + j + 1] + 1
            } else {
                lcs[(i + 1) * w + j].max(lcs[i * w + j + 1])
            };
        }
    }
    let mut hunks = Vec::new();
    let (mut i, mut j) = (0, 0);
    let mut open: Option<(usize, usize)> = None;
    let close =
        |open: &mut Option<(usize, usize)>, i: usize, j: usize, hunks: &mut Vec<Hunk<'a>>| {
            if let Some((si, sj)) = open.take() {
                hunks.push(Hunk {
                    start: pre + si,
                    end: pre + i,
                    lines: b[sj..j].to_vec(),
                });
            }
        };
    while i < n || j < m {
        if i < n && j < m && a[i] == b[j] {
            close(&mut open, i, j, &mut hunks);
            i += 1;
            j += 1;
            continue;
        }
        if open.is_none() {
            open = Some((i, j));
        }
        if j >= m || (i < n && lcs[(i + 1) * w + j] >= lcs[i * w + j + 1]) {
            i += 1;
        } else {
            j += 1;
        }
    }
    close(&mut open, i, j, &mut hunks);
    Some(hunks)
}

fn touches(a: &Hunk<'_>, b: &Hunk<'_>) -> bool {
    a.start <= b.end && b.start <= a.end
}

/// Merge `ours` and `theirs`, both derived from `base`.
pub fn merge_text(base: &[u8], ours: &[u8], theirs: &[u8]) -> TextMerge {
    if ours == theirs || theirs == base {
        return TextMerge::Clean(ours.to_vec());
    }
    if ours == base {
        return TextMerge::Clean(theirs.to_vec());
    }
    if std::str::from_utf8(base).is_err()
        || std::str::from_utf8(ours).is_err()
        || std::str::from_utf8(theirs).is_err()
    {
        return TextMerge::Overlap;
    }
    let base_lines = lines(base);
    let (Some(o), Some(t)) = (
        diff(&base_lines, &lines(ours)),
        diff(&base_lines, &lines(theirs)),
    ) else {
        return TextMerge::Overlap;
    };
    let mut out: Vec<u8> = Vec::with_capacity(ours.len().max(theirs.len()));
    let mut pos = 0;
    let (mut i, mut j) = (0, 0);
    let apply = |h: &Hunk<'_>, pos: &mut usize, out: &mut Vec<u8>| {
        for l in &base_lines[*pos..h.start] {
            out.extend_from_slice(l);
        }
        for l in &h.lines {
            out.extend_from_slice(l);
        }
        *pos = h.end;
    };
    while i < o.len() || j < t.len() {
        match (o.get(i), t.get(j)) {
            (Some(a), Some(b)) if touches(a, b) => {
                if a != b {
                    return TextMerge::Overlap;
                }
                apply(a, &mut pos, &mut out);
                i += 1;
                j += 1;
            }
            (Some(a), Some(b)) if a.start < b.start => {
                apply(a, &mut pos, &mut out);
                i += 1;
            }
            (Some(_), Some(b)) => {
                apply(b, &mut pos, &mut out);
                j += 1;
            }
            (Some(a), None) => {
                apply(a, &mut pos, &mut out);
                i += 1;
            }
            (None, Some(b)) => {
                apply(b, &mut pos, &mut out);
                j += 1;
            }
            (None, None) => unreachable!(),
        }
    }
    for l in &base_lines[pos..] {
        out.extend_from_slice(l);
    }
    // Hunks replace whole lines, and a line without a line end is always
    // the last one of its side, so lines are never joined.
    TextMerge::Clean(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clean(base: &str, ours: &str, theirs: &str) -> String {
        match merge_text(base.as_bytes(), ours.as_bytes(), theirs.as_bytes()) {
            TextMerge::Clean(b) => String::from_utf8(b).unwrap(),
            TextMerge::Overlap => panic!("unexpected overlap"),
        }
    }

    fn overlap(base: &str, ours: &str, theirs: &str) -> bool {
        merge_text(base.as_bytes(), ours.as_bytes(), theirs.as_bytes()) == TextMerge::Overlap
    }

    #[test]
    fn separate_edits_merge() {
        let base = "a\nb\nc\nd\ne\n";
        assert_eq!(
            clean(base, "A\nb\nc\nd\ne\n", "a\nb\nc\nd\nE\n"),
            "A\nb\nc\nd\nE\n"
        );
        assert_eq!(
            clean(base, "a\nb\nx\nc\nd\ne\n", "a\nb\nc\nd\ne\nz\n"),
            "a\nb\nx\nc\nd\ne\nz\n"
        );
        assert_eq!(
            clean(base, "b\nc\nd\ne\n", "a\nb\nc\nD\ne\n"),
            "b\nc\nD\ne\n"
        );
    }

    #[test]
    fn same_line_edits_overlap() {
        assert!(overlap("a\nb\nc\n", "a\nX\nc\n", "a\nY\nc\n"));
    }

    #[test]
    fn adjacent_edits_overlap() {
        assert!(overlap("a\nb\nc\nd\n", "a\nB\nc\nd\n", "a\nb\nC\nd\n"));
    }

    #[test]
    fn insertions_at_one_place_overlap() {
        assert!(overlap("a\nb\n", "a\nx\nb\n", "a\ny\nb\n"));
    }

    #[test]
    fn identical_changes_merge_once() {
        assert_eq!(
            clean("a\nb\nc\nd\ne\n", "a\nB\nc\nd\nE\n", "a\nB\nc\nd\ne\n"),
            "a\nB\nc\nd\nE\n"
        );
    }

    #[test]
    fn line_ends_are_kept() {
        let base = "a\r\nb\r\nc\r\nd\r\ne";
        assert_eq!(
            clean(base, "A\r\nb\r\nc\r\nd\r\ne", "a\r\nb\r\nc\r\nd\r\nE"),
            "A\r\nb\r\nc\r\nd\r\nE"
        );
    }

    #[test]
    fn non_utf8_overlaps() {
        assert_eq!(
            merge_text(b"a\nb\nc\n", b"\xff\nb\nc\n", b"a\nb\nC\n"),
            TextMerge::Overlap
        );
    }

    #[test]
    fn empty_base() {
        assert!(overlap("", "a\n", "b\n"));
        assert_eq!(clean("", "a\n", ""), "a\n");
    }
}
