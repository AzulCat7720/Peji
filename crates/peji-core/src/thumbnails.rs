//! In-memory thumbnail cache and visible-range math for the thumbnail strip.
//!
//! No image decoding or UI types live here: the UI shell supplies values for
//! the generic cache and uses the range helpers to avoid generating thumbnails
//! for an entire large directory.

use std::collections::{HashMap, VecDeque};
use std::hash::Hash;
use std::ops::Range;

/// Directories larger than this only request thumbnails near the visible area.
pub const LARGE_DIRECTORY_THRESHOLD: usize = 500;

/// Small LRU cache with a bounded number of entries.
#[derive(Debug)]
pub struct ThumbnailCache<K, V> {
    capacity: usize,
    map: HashMap<K, V>,
    order: VecDeque<K>,
}

impl<K, V> Default for ThumbnailCache<K, V>
where
    K: Eq + Hash + Clone,
{
    fn default() -> Self {
        Self::new(0)
    }
}

impl<K, V> ThumbnailCache<K, V>
where
    K: Eq + Hash + Clone,
{
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity,
            map: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    pub fn contains_key(&self, key: &K) -> bool {
        self.map.contains_key(key)
    }

    /// Look up a value and mark it as most recently used.
    pub fn get(&mut self, key: &K) -> Option<&V> {
        if !self.map.contains_key(key) {
            return None;
        }
        if let Some(position) = self.order.iter().position(|existing| existing == key)
            && let Some(existing) = self.order.remove(position)
        {
            self.order.push_back(existing);
        }
        self.map.get(key)
    }

    /// Insert or replace a value, marking it as most recently used. Values
    /// evicted due to capacity (or a zero capacity) are dropped immediately.
    pub fn insert(&mut self, key: K, value: V) {
        if self.capacity == 0 {
            return;
        }
        if self.map.contains_key(&key) {
            if let Some(position) = self.order.iter().position(|existing| existing == &key)
                && let Some(existing) = self.order.remove(position)
            {
                self.order.push_back(existing);
            }
        } else {
            self.order.push_back(key.clone());
        }
        self.map.insert(key, value);
        self.trim_to_capacity();
    }

    pub fn set_capacity(&mut self, capacity: usize) {
        self.capacity = capacity;
        self.trim_to_capacity();
    }

    pub fn clear(&mut self) {
        self.map.clear();
        self.order.clear();
    }

    fn trim_to_capacity(&mut self) {
        while self.map.len() > self.capacity {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            self.map.remove(&oldest);
        }
    }
}

/// Compute the index range that should be painted/loaded for the visible
/// horizontal viewport. `scroll_x` and `viewport_width` are in the same units
/// as `item_pitch` (logical points), and `overscan` adds nearby items on both
/// sides so scrolling reveals them without waiting for a spinner.
pub fn visible_thumbnail_range(
    total: usize,
    scroll_x: f32,
    viewport_width: f32,
    item_pitch: f32,
    overscan: usize,
) -> Range<usize> {
    if total == 0 || !item_pitch.is_finite() || item_pitch <= 0.0 {
        return 0..0;
    }
    let scroll = if scroll_x.is_finite() {
        scroll_x.max(0.0)
    } else {
        0.0
    };
    let width = if viewport_width.is_finite() {
        viewport_width.max(0.0)
    } else {
        0.0
    };
    let start = (scroll / item_pitch).floor() as usize;
    let mut end = ((scroll + width) / item_pitch).ceil() as usize;
    if width > 0.0 {
        end = end.max(start.saturating_add(1));
    }
    let start = start.saturating_sub(overscan).min(total);
    let end = end.saturating_add(overscan).min(total);
    if start >= end { start..start } else { start..end }
}

/// Decide which thumbnails to request. Small directories that fit both the
/// large-directory threshold and the cache prefetch everything eagerly; large
/// or over-capacity directories request only the visible neighborhood so
/// scrolling incrementally loads new thumbnails.
pub fn thumbnail_load_range(
    total: usize,
    scroll_x: f32,
    viewport_width: f32,
    item_pitch: f32,
    overscan: usize,
    prefetch_all_limit: usize,
) -> Range<usize> {
    if total == 0 {
        return 0..0;
    }
    if total <= LARGE_DIRECTORY_THRESHOLD && total <= prefetch_all_limit {
        0..total
    } else {
        visible_thumbnail_range(total, scroll_x, viewport_width, item_pitch, overscan)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_evicts_least_recently_used_entries() {
        let mut cache = ThumbnailCache::new(2);
        cache.insert("a", 1);
        cache.insert("b", 2);
        assert_eq!(cache.len(), 2);
        // Touching "a" makes "b" the least recently used.
        assert_eq!(cache.get(&"a"), Some(&1));
        cache.insert("c", 3);
        assert_eq!(cache.len(), 2);
        assert_eq!(cache.get(&"b"), None);
        assert_eq!(cache.get(&"a"), Some(&1));
        assert_eq!(cache.get(&"c"), Some(&3));
    }

    #[test]
    fn cache_replacing_existing_key_does_not_evict_others_early() {
        let mut cache = ThumbnailCache::new(2);
        cache.insert("a", 1);
        cache.insert("b", 2);
        cache.insert("a", 10);
        assert_eq!(cache.len(), 2);
        assert_eq!(cache.get(&"a"), Some(&10));
        assert_eq!(cache.get(&"b"), Some(&2));
    }

    #[test]
    fn cache_resize_evicts_oldest_and_zero_capacity_drops_inserts() {
        let mut cache = ThumbnailCache::new(3);
        cache.insert("a", 1);
        cache.insert("b", 2);
        cache.insert("c", 3);
        cache.get(&"a");
        cache.get(&"b");
        cache.set_capacity(2);
        assert_eq!(cache.len(), 2);
        assert_eq!(cache.get(&"c"), None);
        assert_eq!(cache.get(&"a"), Some(&1));
        assert_eq!(cache.get(&"b"), Some(&2));

        cache.set_capacity(0);
        assert!(cache.is_empty());
        cache.insert("d", 4);
        assert!(cache.is_empty());
    }

    #[test]
    fn visible_range_tracks_scroll_and_overscan() {
        // pitch 50, viewport 600 -> 12 fully/partially visible items
        assert_eq!(visible_thumbnail_range(1000, 0.0, 600.0, 50.0, 2), 0..14);
        assert_eq!(
            visible_thumbnail_range(1000, 1000.0, 600.0, 50.0, 2),
            18..34
        );
        // Clamps at the end of the directory.
        let end = visible_thumbnail_range(1000, 49_900.0, 600.0, 50.0, 4);
        assert_eq!(end.end, 1000);
        assert!(end.start < end.end);
        assert!(visible_thumbnail_range(0, 0.0, 600.0, 50.0, 4).is_empty());
    }

    #[test]
    fn large_directory_load_range_is_visible_neighborhood_not_whole_playlist() {
        let range = thumbnail_load_range(1000, 1000.0, 600.0, 50.0, 2, 200);
        assert_eq!(range, 18..34);
        assert!(range.len() < 20);

        // Small directory fitting the prefetch budget is requested eagerly.
        assert_eq!(thumbnail_load_range(20, 0.0, 600.0, 50.0, 2, 200), 0..20);
        // Over-capacity directory falls back to the visible neighborhood.
        assert_eq!(
            thumbnail_load_range(300, 0.0, 600.0, 50.0, 2, 200),
            0..14
        );
    }
}
