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
        while self.pos < self.row.len() && self.row[self.pos] == value {
            self.pos += 1;
        }
        Some(Run {
            value,
            len: (self.pos - start) as u32,
        })
    }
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
}
