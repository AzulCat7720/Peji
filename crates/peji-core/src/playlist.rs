//! Directory playlist state: Tier 1 filtering, natural sorting and bounded
//! previous/next navigation.
//!
//! The UI shell only reads directory entries from the filesystem; all
//! filtering, ordering and boundary behaviour lives here so it can be tested
//! without a window or filesystem.

use std::cmp::Ordering;
use std::path::{Path, PathBuf};

/// Extensions supported by the Tier 1 viewer (raster + static vector SVG/SVGZ
/// + PDF), matched case-insensitively.
pub const TIER1_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "webp", "svg", "svgz", "pdf"];

/// Returns `true` when `path` has a Tier 1 extension, ignoring ASCII case.
pub fn is_tier1_path(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            TIER1_EXTENSIONS
                .iter()
                .any(|supported| supported.eq_ignore_ascii_case(extension))
        })
}

/// Natural, case-insensitive comparison: digit runs compare by numeric value,
/// with the original strings used only as a deterministic tie-breaker.
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let a_chars: Vec<char> = a.chars().collect();
    let b_chars: Vec<char> = b.chars().collect();
    let (mut i, mut j) = (0, 0);

    while i < a_chars.len() && j < b_chars.len() {
        if a_chars[i].is_ascii_digit() && b_chars[j].is_ascii_digit() {
            let start_a = i;
            while i < a_chars.len() && a_chars[i].is_ascii_digit() {
                i += 1;
            }
            let start_b = j;
            while j < b_chars.len() && b_chars[j].is_ascii_digit() {
                j += 1;
            }

            let digits_a = &a_chars[start_a..i];
            let digits_b = &b_chars[start_b..j];
            let value_a = strip_leading_zeros(digits_a);
            let value_b = strip_leading_zeros(digits_b);

            let ordering = value_a
                .len()
                .cmp(&value_b.len())
                .then_with(|| value_a.cmp(value_b));
            if ordering != Ordering::Equal {
                return ordering;
            }
            let ordering = digits_a.len().cmp(&digits_b.len());
            if ordering != Ordering::Equal {
                return ordering;
            }
        } else {
            let ordering = a_chars[i]
                .to_ascii_lowercase()
                .cmp(&b_chars[j].to_ascii_lowercase());
            if ordering != Ordering::Equal {
                return ordering;
            }
            i += 1;
            j += 1;
        }
    }

    a_chars
        .len()
        .cmp(&b_chars.len())
        .then_with(|| a_chars.cmp(&b_chars))
}

fn strip_leading_zeros(digits: &[char]) -> &[char] {
    let start = digits
        .iter()
        .position(|&digit| digit != '0')
        .unwrap_or(digits.len());
    &digits[start..]
}

fn path_cmp(a: &Path, b: &Path) -> Ordering {
    let name_a = a.file_name().map_or_else(
        || a.to_string_lossy().into_owned(),
        |name| name.to_string_lossy().into_owned(),
    );
    let name_b = b.file_name().map_or_else(
        || b.to_string_lossy().into_owned(),
        |name| name.to_string_lossy().into_owned(),
    );
    natural_cmp(&name_a, &name_b).then_with(|| a.cmp(b))
}

/// Ordered list of Tier 1 images in one directory plus the current position.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Playlist {
    files: Vec<PathBuf>,
    current: Option<usize>,
}

impl Playlist {
    /// Build a playlist from directory entries.
    ///
    /// Non-Tier-1 paths are dropped, the rest are naturally sorted by file
    /// name, and `current_path` selects the active entry. When `current_path`
    /// is not present it is added (if Tier 1) so the opened image always stays
    /// addressable, then the first entry is selected.
    pub fn new(
        entries: impl IntoIterator<Item = PathBuf>,
        current_path: Option<&Path>,
    ) -> Self {
        let mut files: Vec<PathBuf> = entries
            .into_iter()
            .filter(|path| is_tier1_path(path))
            .collect();
        files.sort_by(|a, b| path_cmp(a, b));
        files.dedup();

        if let Some(current) = current_path
            && is_tier1_path(current)
            && !files.iter().any(|path| path == current)
        {
            files.push(current.to_path_buf());
            files.sort_by(|a, b| path_cmp(a, b));
        }

        let current = if files.is_empty() {
            None
        } else {
            Some(
                current_path
                    .and_then(|wanted| files.iter().position(|path| path == wanted))
                    .unwrap_or(0),
            )
        };

        Self { files, current }
    }

    pub fn files(&self) -> &[PathBuf] {
        &self.files
    }

    pub fn len(&self) -> usize {
        self.files.len()
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    /// Zero-based index of the current image.
    pub fn current_index(&self) -> Option<usize> {
        self.current
    }

    /// Current image path, if the playlist is non-empty.
    pub fn current_path(&self) -> Option<&Path> {
        self.current.and_then(|index| self.files.get(index)).map(PathBuf::as_path)
    }

    /// One-based `(index, total)` pair for UI counters such as `3 / 12`.
    pub fn position(&self) -> Option<(usize, usize)> {
        self.current
            .map(|index| (index + 1, self.files.len()))
    }

    /// Jump to a 1-based file index, clamping out-of-range values to the
    /// first/last entry. Returns the selected zero-based index, or `None` when
    /// the playlist is empty.
    pub fn go_to(&mut self, one_based: usize) -> Option<usize> {
        if self.files.is_empty() {
            self.current = None;
            return None;
        }
        let clamped = one_based.clamp(1, self.files.len());
        self.current = Some(clamped - 1);
        self.current
    }

    /// Advance to the next image. Stops at the end instead of wrapping.
    /// Returns `true` only when the current index changed.
    pub fn next_image(&mut self) -> bool {
        let Some(index) = self.current else {
            return false;
        };
        if index + 1 < self.files.len() {
            self.current = Some(index + 1);
            true
        } else {
            false
        }
    }

    /// Move to the previous image. Stops at the start instead of wrapping.
    /// Returns `true` only when the current index changed.
    pub fn previous_image(&mut self) -> bool {
        let Some(index) = self.current else {
            return false;
        };
        if index > 0 {
            self.current = Some(index - 1);
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(names: &[&str]) -> Vec<PathBuf> {
        names.iter().map(PathBuf::from).collect()
    }

    #[test]
    fn filters_tier1_extensions_case_insensitively() {
        let entries = paths(&[
            "a.png", "b.PNG", "c.jpg", "d.JPEG", "e.webp", "f.WebP", "g.gif", "h.txt", "i.svg",
            "j.SVGZ", "k.pdf", "l.PDF",
        ]);
        let playlist = Playlist::new(entries, Some(Path::new("a.png")));
        let names: Vec<String> = playlist
            .files()
            .iter()
            .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            names,
            [
                "a.png", "b.PNG", "c.jpg", "d.JPEG", "e.webp", "f.WebP", "i.svg", "j.SVGZ",
                "k.pdf", "l.PDF"
            ]
        );
    }

    #[test]
    fn navigates_to_svg_svgz_and_pdf_neighbors_in_same_directory() {
        let entries = paths(&["a.png", "b.svg", "c.svgz", "d.pdf", "e.jpg"]);
        let mut playlist = Playlist::new(entries, Some(Path::new("a.png")));

        assert!(playlist.next_image());
        assert_eq!(playlist.current_path(), Some(Path::new("b.svg")));
        assert!(playlist.next_image());
        assert_eq!(playlist.current_path(), Some(Path::new("c.svgz")));
        assert!(playlist.next_image());
        assert_eq!(playlist.current_path(), Some(Path::new("d.pdf")));
        assert!(playlist.previous_image());
        assert_eq!(playlist.current_path(), Some(Path::new("c.svgz")));
    }

    #[test]
    fn sorts_filenames_naturally() {
        let entries = paths(&[
            "img10.png",
            "img2.png",
            "img1.png",
            "img02.png",
            "IMG3.png",
        ]);
        let playlist = Playlist::new(entries, None);
        let names: Vec<String> = playlist
            .files()
            .iter()
            .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            names,
            ["img1.png", "img2.png", "img02.png", "IMG3.png", "img10.png"]
        );
    }

    #[test]
    fn natural_compare_orders_numbers_by_value() {
        assert_eq!(natural_cmp("page2.png", "page10.png"), Ordering::Less);
        assert_eq!(natural_cmp("page10.png", "page2.png"), Ordering::Greater);
        assert_eq!(natural_cmp("page2.png", "page2.png"), Ordering::Equal);
        assert_eq!(natural_cmp("a9b", "a10a"), Ordering::Less);
    }

    #[test]
    fn locates_current_path_and_reports_one_based_position() {
        let entries = paths(&["page10.png", "page2.png", "page1.png"]);
        let playlist = Playlist::new(entries, Some(Path::new("page2.png")));

        assert_eq!(playlist.len(), 3);
        assert_eq!(playlist.current_index(), Some(1));
        assert_eq!(playlist.position(), Some((2, 3)));
        assert_eq!(playlist.current_path(), Some(Path::new("page2.png")));
    }

    #[test]
    fn includes_current_path_when_missing_from_entries() {
        let entries = paths(&["page2.png", "page10.png"]);
        let playlist = Playlist::new(entries, Some(Path::new("page1.png")));

        assert_eq!(playlist.len(), 3);
        assert_eq!(playlist.position(), Some((1, 3)));
        assert_eq!(playlist.current_path(), Some(Path::new("page1.png")));
    }

    #[test]
    fn go_to_clamps_out_of_range_indices() {
        let entries = paths(&["a.png", "b.png", "c.png"]);
        let mut playlist = Playlist::new(entries, Some(Path::new("a.png")));
        assert_eq!(playlist.go_to(2), Some(1));
        assert_eq!(playlist.current_path(), Some(Path::new("b.png")));
        assert_eq!(playlist.go_to(0), Some(0));
        assert_eq!(playlist.current_path(), Some(Path::new("a.png")));
        assert_eq!(playlist.go_to(999), Some(2));
        assert_eq!(playlist.current_path(), Some(Path::new("c.png")));

        let mut empty = Playlist::default();
        assert_eq!(empty.go_to(3), None);
    }

    #[test]
    fn next_stops_at_last_entry_without_wrapping() {
        let entries = paths(&["a.png", "b.png", "c.png"]);
        let mut playlist = Playlist::new(entries, Some(Path::new("a.png")));

        assert!(playlist.next_image());
        assert_eq!(playlist.current_path(), Some(Path::new("b.png")));
        assert!(playlist.next_image());
        assert_eq!(playlist.position(), Some((3, 3)));

        assert!(!playlist.next_image());
        assert!(!playlist.next_image());
        assert_eq!(playlist.position(), Some((3, 3)));
        assert_eq!(playlist.current_path(), Some(Path::new("c.png")));
    }

    #[test]
    fn previous_stops_at_first_entry_without_wrapping() {
        let entries = paths(&["a.png", "b.png", "c.png"]);
        let mut playlist = Playlist::new(entries, Some(Path::new("c.png")));

        assert!(playlist.previous_image());
        assert_eq!(playlist.current_path(), Some(Path::new("b.png")));
        assert!(playlist.previous_image());
        assert_eq!(playlist.position(), Some((1, 3)));

        assert!(!playlist.previous_image());
        assert!(!playlist.previous_image());
        assert_eq!(playlist.position(), Some((1, 3)));
        assert_eq!(playlist.current_path(), Some(Path::new("a.png")));
    }

    #[test]
    fn single_image_playlist_stays_put_at_both_ends() {
        let mut playlist = Playlist::new(paths(&["only.jpg"]), Some(Path::new("only.jpg")));

        assert_eq!(playlist.position(), Some((1, 1)));
        assert!(!playlist.next_image());
        assert!(!playlist.previous_image());
        assert_eq!(playlist.position(), Some((1, 1)));
    }

    #[test]
    fn empty_playlist_has_no_position_and_cannot_move() {
        let mut playlist = Playlist::new(paths(&[]), None);

        assert!(playlist.is_empty());
        assert_eq!(playlist.current_index(), None);
        assert_eq!(playlist.current_path(), None);
        assert_eq!(playlist.position(), None);
        assert!(!playlist.next_image());
        assert!(!playlist.previous_image());
    }
}
