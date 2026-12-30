// SPDX-License-Identifier: AGPL-3.0-or-later
//! Generic run-length primitive shared by the format encoders.
//!
//! This yields maximal `(value, len)` runs over a row of pixels. Each format then re-encodes
//! these runs into its own on-disk token scheme (and is responsible for splitting runs that
//! exceed that format's per-token maximum — see the mslicer ">256 run" gotcha in AGENTS.md).

/// A maximal run of equal pixel values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Run {
    pub value: u8,
    pub len: u32,
}

/// Iterator over maximal runs in a byte slice.
pub struct Runs<'a> {
    row: &'a [u8],
    pos: usize,
}

impl<'a> Iterator for Runs<'a> {
    type Item = Run;

    fn next(&mut self) -> Option<Run> {
        if self.pos >= self.row.len() {
            return None;
        }
        let value = self.row[self.pos];
        let start = self.pos;
        self.pos = start + run_len(&self.row[start..], value);
        Some(Run {
            value,
            len: (self.pos - start) as u32,
        })
    }
}

/// Length of the leading run of `value` in `buf`. Equivalent to
/// `buf.iter().take_while(|&&b| b == value).count()` but it skips long equal stretches (the empty
/// plate background dominates slice layers) without touching each byte individually: 8 at a time,
/// and 64 once a run turns out to be long, which the compiler makes into vector instructions.
#[inline]
pub(crate) fn run_len(buf: &[u8], value: u8) -> usize {
    let splat = (value as u64) * 0x0101_0101_0101_0101;
    let mut i = 0;
    while i + 8 <= buf.len() {
        if i == 8 {
            let (blocks, _) = buf[i..].as_chunks::<64>();
            let differs = |b: &[u8; 64]| b.iter().fold(0, |d, &p| d | (p ^ value)) != 0;
            let same = blocks.iter().position(differs).unwrap_or(blocks.len());
            i += same * 64;
            if i + 8 > buf.len() {
                break;
            }
        }
        // `from_le_bytes` so byte k of the chunk sits at bit 8·k regardless of host endianness,
        // making `trailing_zeros()/8` the index of the first differing byte in memory order.
        let chunk = u64::from_le_bytes(buf[i..i + 8].try_into().unwrap());
        let diff = chunk ^ splat;
        if diff != 0 {
            return i + (diff.trailing_zeros() / 8) as usize;
        }
        i += 8;
    }
    while i < buf.len() && buf[i] == value {
        i += 1;
    }
    i
}

/// Iterate maximal runs over `row`.
pub fn runs(row: &[u8]) -> Runs<'_> {
    Runs { row, pos: 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn basic_runs() {
        let r: Vec<Run> = runs(&[0, 0, 0, 5, 5, 9]).collect();
        assert_eq!(
            r,
            vec![
                Run { value: 0, len: 3 },
                Run { value: 5, len: 2 },
                Run { value: 9, len: 1 },
            ]
        );
        assert_eq!(runs(&[]).count(), 0);
    }

    #[test]
    fn total_length_preserved() {
        let row = [1u8, 1, 2, 2, 2, 0, 0, 7];
        let total: u32 = runs(&row).map(|r| r.len).sum();
        assert_eq!(total as usize, row.len());
    }

    /// A long run ends exactly where it ends, wherever that is within a word or a block.
    #[test]
    fn a_long_run_stops_at_the_first_other_pixel() {
        for len in 0..300 {
            let mut row = vec![7u8; len];
            assert_eq!(run_len(&row, 7), len);
            for end in 0..len {
                row[end] = 6;
                assert_eq!(run_len(&row, 7), end, "of {len}");
                row[end] = 7;
            }
        }
    }

    /// The word-at-a-time scan must yield exactly the byte-by-byte runs for any data, at every
    /// alignment and run length (incl. the `<8`-byte tail and 8-byte boundaries).
    #[test]
    fn fast_scan_matches_naive() {
        fn naive(row: &[u8]) -> Vec<Run> {
            let mut out = Vec::new();
            let mut pos = 0;
            while pos < row.len() {
                let value = row[pos];
                let start = pos;
                while pos < row.len() && row[pos] == value {
                    pos += 1;
                }
                out.push(Run {
                    value,
                    len: (pos - start) as u32,
                });
            }
            out
        }
        // Deterministic LCG so the test needs no rng dependency.
        let mut state: u64 = 0x1234_5678_9abc_def0;
        let mut next = || {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (state >> 33) as u32
        };
        for _ in 0..200 {
            let len = (next() % 600) as usize;
            // Bias toward few distinct values so long runs (the realistic case) appear often.
            let alphabet = 1 + (next() % 4) as u8;
            let row: Vec<u8> = (0..len).map(|_| (next() as u8) % alphabet).collect();
            assert_eq!(runs(&row).collect::<Vec<_>>(), naive(&row), "row = {row:?}");
        }
        // Explicit edge cases: all-equal across the 8-byte boundary, and a single differing tail byte.
        assert_eq!(
            runs(&[7u8; 17]).collect::<Vec<_>>(),
            vec![Run { value: 7, len: 17 }]
        );
        assert_eq!(
            runs(&[0u8, 0, 0, 0, 0, 0, 0, 0, 9]).collect::<Vec<_>>(),
            vec![Run { value: 0, len: 8 }, Run { value: 9, len: 1 }]
        );
    }
}
