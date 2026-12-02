// SPDX-License-Identifier: MPL-2.0

//! One visual list, with typed native/local positions. The local group is not
//! represented by a fake native SearchHit and its heading is never actionable.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ResultRow {
    Native(usize),
    DirectoryHeading,
    Directory(usize),
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct ResultRows {
    pub native: usize,
    pub directory: Option<usize>,
}

impl ResultRows {
    pub fn len(self) -> usize {
        self.native + self.directory.map_or(0, |count| count + 1)
    }

    pub fn row(self, index: usize) -> Option<ResultRow> {
        if index < self.native {
            return Some(ResultRow::Native(index));
        }
        let local_count = self.directory?;
        let local_index = index - self.native;
        if local_index == 0 {
            Some(ResultRow::DirectoryHeading)
        } else if local_index <= local_count {
            Some(ResultRow::Directory(local_index - 1))
        } else {
            None
        }
    }

    pub fn actionable(self, index: usize) -> bool {
        matches!(
            self.row(index),
            Some(ResultRow::Native(_) | ResultRow::Directory(_))
        )
    }

    pub fn first(self) -> Option<usize> {
        if self.native > 0 {
            Some(0)
        } else if self.directory.is_some_and(|count| count > 0) {
            Some(1)
        } else {
            None
        }
    }

    pub fn step(self, current: usize, delta: isize) -> Option<usize> {
        let mut index = if self.actionable(current) {
            current
        } else {
            return self.first();
        };
        for _ in 0..delta.unsigned_abs() {
            let mut next = index;
            loop {
                next = if delta < 0 {
                    next.checked_sub(1)?
                } else {
                    next.checked_add(1)?
                };
                if next >= self.len() {
                    return Some(index);
                }
                if self.actionable(next) {
                    index = next;
                    break;
                }
            }
        }
        Some(index)
    }
}

#[cfg(test)]
mod tests;
