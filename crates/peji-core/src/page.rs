//! Page navigation cursor with clamped 1-based page numbers.
//!
//! The cursor is UI-agnostic so page navigation and range clamping can be
//! tested without a window or a PDF backend.

/// Clamped page navigation state for a paged document.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PageCursor {
    current: usize,
    total: usize,
}

impl PageCursor {
    /// Create a cursor for a document with `total` pages, starting on page 1.
    /// Returns `None` for documents with no pages.
    pub fn new(total: usize) -> Option<Self> {
        (total > 0).then_some(Self { current: 0, total })
    }

    /// Current 1-based page number.
    pub fn current_page(&self) -> usize {
        self.current + 1
    }

    /// Total number of pages.
    pub fn total(&self) -> usize {
        self.total
    }

    /// Whether this document has more than one page.
    pub fn is_multipage(&self) -> bool {
        self.total > 1
    }

    /// Jump to a 1-based page number, clamping values outside `1..=total`.
    /// Returns `true` only when the current page changed.
    pub fn go_to(&mut self, page: usize) -> bool {
        let target = page.clamp(1, self.total) - 1;
        if target == self.current {
            false
        } else {
            self.current = target;
            true
        }
    }

    /// Advance one page. Returns `false` at the last page instead of wrapping.
    pub fn next_page(&mut self) -> bool {
        if self.current + 1 < self.total {
            self.current += 1;
            true
        } else {
            false
        }
    }

    /// Move back one page. Returns `false` at the first page instead of wrapping.
    pub fn previous_page(&mut self) -> bool {
        if self.current > 0 {
            self.current -= 1;
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_empty_documents() {
        assert_eq!(PageCursor::new(0), None);
    }

    #[test]
    fn clamps_page_numbers_to_valid_range() {
        let mut cursor = PageCursor::new(3).expect("three-page document");
        assert_eq!(cursor.current_page(), 1);
        assert_eq!(cursor.total(), 3);

        assert!(cursor.go_to(2));
        assert_eq!(cursor.current_page(), 2);

        assert!(cursor.go_to(999));
        assert_eq!(cursor.current_page(), 3);
        assert!(!cursor.go_to(999));
        assert_eq!(cursor.current_page(), 3);

        assert!(cursor.go_to(0));
        assert_eq!(cursor.current_page(), 1);

        assert!(!cursor.go_to(0));
        assert_eq!(cursor.current_page(), 1);
    }

    #[test]
    fn next_and_previous_stop_at_bounds_without_wrapping() {
        let mut cursor = PageCursor::new(3).expect("three-page document");
        assert!(!cursor.previous_page());
        assert_eq!(cursor.current_page(), 1);

        assert!(cursor.next_page());
        assert!(cursor.next_page());
        assert_eq!(cursor.current_page(), 3);
        assert!(!cursor.next_page());
        assert!(!cursor.next_page());
        assert_eq!(cursor.current_page(), 3);

        assert!(cursor.previous_page());
        assert_eq!(cursor.current_page(), 2);
    }

    #[test]
    fn single_page_cursor_is_not_multipage() {
        let mut cursor = PageCursor::new(1).expect("one-page document");
        assert!(!cursor.is_multipage());
        assert!(!cursor.next_page());
        assert!(!cursor.previous_page());
        assert!(!cursor.go_to(2));
        assert_eq!(cursor.current_page(), 1);
    }
}
