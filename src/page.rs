use std::ops::Range;

pub(crate) const PAGE_SIZE: usize = 25;

/// A clamped browser page. The range applies to bindings before task reads.
pub(crate) struct Page {
    pub number: usize,
    pub pages: usize,
    pub total: usize,
    pub range: Range<usize>,
}

impl Page {
    pub fn new(total: usize, requested: usize) -> Self {
        let pages = total.div_ceil(PAGE_SIZE).max(1);
        let number = requested.clamp(1, pages);
        let start = (number - 1) * PAGE_SIZE;
        let end = start.saturating_add(PAGE_SIZE).min(total);
        Self {
            number,
            pages,
            total,
            range: start..end,
        }
    }
}
