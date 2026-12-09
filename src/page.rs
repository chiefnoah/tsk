use std::ops::Range;

pub(crate) const PAGE_SIZE: usize = 25;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub(crate) struct PageNumber(pub(crate) usize);

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub(crate) struct EntryCount(pub(crate) usize);

/// A clamped range within the result set for a browser page.
pub(crate) struct Page {
    pub number: PageNumber,
    pub pages: PageNumber,
    pub total: EntryCount,
    pub range: Range<usize>,
}

impl Page {
    pub fn new(total: EntryCount, requested: PageNumber) -> Self {
        let pages = total.0.div_ceil(PAGE_SIZE).max(1);
        let number = requested.0.clamp(1, pages);
        let start = (number - 1) * PAGE_SIZE;
        let end = start.saturating_add(PAGE_SIZE).min(total.0);
        Self {
            number: PageNumber(number),
            pages: PageNumber(pages),
            total,
            range: start..end,
        }
    }
}
