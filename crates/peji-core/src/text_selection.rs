//! `DocSpace` text selection, hit-testing, reading-order assembly and spatial
//! coarse filtering. No UI or PDFium dependencies live here.

use std::collections::HashMap;

use core_types::{Affine2D, DocPoint, DocRect, TextSpan, ViewPoint};

const GRID_CELL_SIZE: f64 = 32.0;

/// Convert a view-space point back into `DocSpace` using the inverse of
/// `doc_to_view`. Returns `None` for degenerate matrices.
pub fn view_to_doc(matrix: &Affine2D, point: ViewPoint) -> Option<DocPoint> {
    let det = matrix.m11 * matrix.m22 - matrix.m21 * matrix.m12;
    if !det.is_finite() || det.abs() < 1e-12 {
        return None;
    }
    let dx = point.x - matrix.tx;
    let dy = point.y - matrix.ty;
    Some(DocPoint::new(
        (matrix.m22 * dx - matrix.m21 * dy) / det,
        (-matrix.m12 * dx + matrix.m11 * dy) / det,
    ))
}

/// Reading-order sort + selection state for one document/page.
#[derive(Debug, Default)]
pub struct TextSelection {
    /// Spans sorted into reading order (top-to-bottom lines, left-to-right).
    spans: Vec<TextSpan>,
    grid: SpatialGrid,
    selected_indices: Vec<usize>,
    selected_text: String,
    selection_rect: Option<DocRect>,
}

impl TextSelection {
    pub fn new() -> Self {
        Self::default()
    }

    /// Replace the page's spans, sorting them into reading order and rebuilding
    /// the spatial grid. Clears the current selection.
    pub fn set_spans(&mut self, spans: Vec<TextSpan>) {
        let order = reading_order_indices(&spans);
        let sorted: Vec<TextSpan> = order.into_iter().map(|index| spans[index].clone()).collect();
        let mut grid = SpatialGrid::default();
        for (index, span) in sorted.iter().enumerate() {
            grid.insert(index, span.bbox);
        }
        self.spans = sorted;
        self.grid = grid;
        self.clear();
    }

    /// Remove the current selection while keeping the page's text layer.
    pub fn clear(&mut self) {
        self.selected_indices.clear();
        self.selected_text.clear();
        self.selection_rect = None;
    }

    /// Whether this page contains any extracted text spans.
    pub fn has_text_layer(&self) -> bool {
        !self.spans.is_empty()
    }

    pub fn span_count(&self) -> usize {
        self.spans.len()
    }

    pub fn spans(&self) -> &[TextSpan] {
        &self.spans
    }

    pub fn selected_count(&self) -> usize {
        self.selected_indices.len()
    }

    pub fn selected_text(&self) -> &str {
        &self.selected_text
    }

    pub fn selection_rect(&self) -> Option<DocRect> {
        self.selection_rect
    }

    /// Select all spans whose `DocSpace` bbox intersects the drag rectangle.
    ///
    /// Uses the spatial grid for coarse filtering before testing exact bboxes,
    /// keeping drag updates fast on pages with thousands of characters.
    pub fn select_box(&mut self, anchor: DocPoint, cursor: DocPoint) {
        let rect = normalized_rect(anchor, cursor);
        self.selection_rect = Some(rect);

        let candidates = self.grid.query(rect);
        let mut selected = Vec::new();
        for index in candidates {
            if let Some(span) = self.spans.get(index)
                && rect_hits_bbox(rect, span.bbox)
            {
                selected.push(index);
            }
        }
        selected.sort_unstable();
        selected.dedup();

        let text = assemble_ordered(selected.iter().filter_map(|&index| self.spans.get(index)));
        self.selected_indices = selected;
        self.selected_text = text;
    }

    /// Highlight rectangles in `DocSpace`, merging selected spans on the same
    /// line to keep the overlay compact.
    pub fn selected_boxes(&self) -> Vec<DocRect> {
        let mut boxes = Vec::new();
        let mut current: Option<DocRect> = None;
        for &index in &self.selected_indices {
            let Some(span) = self.spans.get(index) else {
                continue;
            };
            let bbox = span.bbox;
            match current {
                Some(existing) if mergeable(existing, bbox) => {
                    current = Some(union_rect(existing, bbox));
                }
                Some(existing) => {
                    boxes.push(existing);
                    current = Some(bbox);
                }
                None => current = Some(bbox),
            }
        }
        if let Some(existing) = current {
            boxes.push(existing);
        }
        boxes
    }
}

/// Assemble arbitrary spans into reading-order text.
pub fn assemble_text_in_reading_order(spans: &[TextSpan]) -> String {
    let order = reading_order_indices(spans);
    assemble_ordered(order.into_iter().filter_map(|index| spans.get(index)))
}

fn assemble_ordered<'a>(spans: impl Iterator<Item = &'a TextSpan>) -> String {
    let mut out = String::new();
    let mut previous: Option<&TextSpan> = None;

    for span in spans {
        if span.text.is_empty() {
            continue;
        }
        if let Some(previous) = previous {
            if same_line(previous, span) {
                if needs_space(previous, span) {
                    out.push(' ');
                }
            } else {
                out.push('\n');
            }
        }
        out.push_str(&span.text);
        previous = Some(span);
    }

    out
}

fn reading_order_indices(spans: &[TextSpan]) -> Vec<usize> {
    let mut indices: Vec<usize> = (0..spans.len()).collect();
    indices.sort_by(|&a, &b| {
        let a_span = &spans[a];
        let b_span = &spans[b];
        center_y(a_span)
            .partial_cmp(&center_y(b_span))
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| {
                a_span
                    .bbox
                    .x
                    .partial_cmp(&b_span.bbox.x)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
    });

    let mut lines: Vec<Vec<usize>> = Vec::new();
    for index in indices {
        let Some(line) = lines.last_mut() else {
            lines.push(vec![index]);
            continue;
        };
        let representative = line[0];
        if same_line(&spans[representative], &spans[index]) {
            line.push(index);
        } else {
            lines.push(vec![index]);
        }
    }

    let mut ordered = Vec::with_capacity(spans.len());
    for mut line in lines {
        line.sort_by(|&a, &b| {
            spans[a]
                .bbox
                .x
                .partial_cmp(&spans[b].bbox.x)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        ordered.extend(line);
    }
    ordered
}

fn center_y(span: &TextSpan) -> f64 {
    span.bbox.y + span.bbox.height / 2.0
}

fn same_line(a: &TextSpan, b: &TextSpan) -> bool {
    let a_top = a.bbox.y;
    let a_bottom = a.bbox.y + a.bbox.height;
    let b_top = b.bbox.y;
    let b_bottom = b.bbox.y + b.bbox.height;
    let overlap = (a_bottom.min(b_bottom) - a_top.max(b_top)).max(0.0);
    let min_height = a.bbox.height.min(b.bbox.height).max(1e-6);
    overlap >= min_height * 0.5
}

fn needs_space(previous: &TextSpan, current: &TextSpan) -> bool {
    let Some(last) = previous.text.chars().last() else {
        return false;
    };
    let Some(first) = current.text.chars().next() else {
        return false;
    };
    if last.is_whitespace() || first.is_whitespace() {
        return false;
    }
    if is_cjk(last) && is_cjk(first) {
        return false;
    }
    let gap = current.bbox.x - (previous.bbox.x + previous.bbox.width);
    let reference_height = previous
        .bbox
        .height
        .max(current.bbox.height)
        .max(1.0);
    // PDFium char boxes are glyph-tight: gaps inside Latin words can be up to
    // ~0.25x glyph height, while a real space is around 0.35x. CJK pairs above
    // bypass this geometric heuristic entirely so Chinese gets no extra spaces.
    gap > reference_height * 0.32
}

fn is_cjk(ch: char) -> bool {
    matches!(
        ch as u32,
        0x3000..=0x303F
            | 0x3040..=0x30FF
            | 0x31F0..=0x31FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xAC00..=0xD7AF
            | 0xF900..=0xFAFF
            | 0xFF00..=0xFFEF
    )
}

fn normalized_rect(anchor: DocPoint, cursor: DocPoint) -> DocRect {
    let x0 = anchor.x.min(cursor.x);
    let y0 = anchor.y.min(cursor.y);
    DocRect::new(
        x0,
        y0,
        (anchor.x - cursor.x).abs(),
        (anchor.y - cursor.y).abs(),
    )
}

fn rect_hits_bbox(rect: DocRect, bbox: DocRect) -> bool {
    let rect_right = rect.x + rect.width;
    let rect_bottom = rect.y + rect.height;
    let bbox_right = bbox.x + bbox.width;
    let bbox_bottom = bbox.y + bbox.height;

    if rect.width <= 0.0 || rect.height <= 0.0 {
        return rect.x >= bbox.x
            && rect.x <= bbox_right
            && rect.y >= bbox.y
            && rect.y <= bbox_bottom;
    }

    rect.x < bbox_right && rect_right > bbox.x && rect.y < bbox_bottom && rect_bottom > bbox.y
}

fn mergeable(a: DocRect, b: DocRect) -> bool {
    let a_bottom = a.y + a.height;
    let b_bottom = b.y + b.height;
    let vertical_overlap = (a_bottom.min(b_bottom) - a.y.max(b.y)).max(0.0);
    let min_height = a.height.min(b.height).max(1e-6);
    if vertical_overlap < min_height * 0.5 {
        return false;
    }
    let gap = (b.x - (a.x + a.width)).max(a.x - (b.x + b.width));
    gap <= a.height.max(b.height).max(1.0) * 2.0
}

fn union_rect(a: DocRect, b: DocRect) -> DocRect {
    let x0 = a.x.min(b.x);
    let y0 = a.y.min(b.y);
    let x1 = (a.x + a.width).max(b.x + b.width);
    let y1 = (a.y + a.height).max(b.y + b.height);
    DocRect::new(x0, y0, x1 - x0, y1 - y0)
}

#[derive(Debug, Default)]
struct SpatialGrid {
    cells: HashMap<(i32, i32), Vec<usize>>,
    bounds: Option<(i32, i32, i32, i32)>,
}

impl SpatialGrid {
    fn insert(&mut self, index: usize, rect: DocRect) {
        let x0 = cell_coord(rect.x);
        let x1 = cell_coord(rect.x + rect.width);
        let y0 = cell_coord(rect.y);
        let y1 = cell_coord(rect.y + rect.height);
        match &mut self.bounds {
            Some((bx0, by0, bx1, by1)) => {
                *bx0 = (*bx0).min(x0);
                *by0 = (*by0).min(y0);
                *bx1 = (*bx1).max(x1);
                *by1 = (*by1).max(y1);
            }
            None => self.bounds = Some((x0, y0, x1, y1)),
        }
        for x in x0..=x1 {
            for y in y0..=y1 {
                self.cells.entry((x, y)).or_default().push(index);
            }
        }
    }

    fn query(&self, rect: DocRect) -> Vec<usize> {
        let Some((bx0, by0, bx1, by1)) = self.bounds else {
            return Vec::new();
        };
        let x0 = cell_coord(rect.x).clamp(bx0, bx1);
        let x1 = cell_coord(rect.x + rect.width).clamp(bx0, bx1);
        let y0 = cell_coord(rect.y).clamp(by0, by1);
        let y1 = cell_coord(rect.y + rect.height).clamp(by0, by1);
        let mut matches = Vec::new();
        for x in x0..=x1 {
            for y in y0..=y1 {
                if let Some(indices) = self.cells.get(&(x, y)) {
                    matches.extend(indices.iter().copied());
                }
            }
        }
        matches.sort_unstable();
        matches.dedup();
        matches
    }
}

fn cell_coord(value: f64) -> i32 {
    if !value.is_finite() {
        return 0;
    }
    (value / GRID_CELL_SIZE)
        .floor()
        .clamp(-1_000_000.0, 1_000_000.0) as i32
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Viewport;
    use core_types::{DocSize, TextDirection};

    fn span(text: &str, x: f64, y: f64, width: f64, height: f64) -> TextSpan {
        let bbox = DocRect::new(x, y, width, height);
        TextSpan {
            text: text.to_string(),
            bbox,
            polygon: vec![
                DocPoint::new(bbox.x, bbox.y),
                DocPoint::new(bbox.x + bbox.width, bbox.y),
                DocPoint::new(bbox.x + bbox.width, bbox.y + bbox.height),
                DocPoint::new(bbox.x, bbox.y + bbox.height),
            ],
            matrix: Affine2D::identity(),
            direction: TextDirection::Ltr,
            confidence: 1.0,
        }
    }

    fn char_spans_line(text: &str, x: f64, y: f64, height: f64, widths: &[f64]) -> Vec<TextSpan> {
        let mut cursor = x;
        let mut spans = Vec::new();
        for (ch, _) in text.chars().zip(widths.iter()) {
            let width = *widths.get(spans.len()).unwrap_or(&height);
            spans.push(span(&ch.to_string(), cursor, y, width, height));
            cursor += width;
        }
        spans
    }

    #[test]
    fn reading_order_joins_mixed_chinese_and_english() {
        let mut spans = Vec::new();
        // Line 1: "Hello 世界" (gap before 世界 is wider than 0.25 * height)
        spans.extend(char_spans_line(
            "Hello",
            10.0,
            10.0,
            12.0,
            &[8.0, 7.0, 3.0, 3.0, 7.0],
        ));
        spans.push(span("世", 48.0, 10.0, 12.0, 12.0));
        spans.push(span("界", 65.0, 10.0, 12.0, 12.0)); // deliberate gap, still CJK
        // Line 2: "中文 Peji"
        spans.push(span("中", 10.0, 34.0, 12.0, 12.0));
        spans.push(span("文", 22.0, 34.0, 12.0, 12.0));
        spans.extend(char_spans_line(
            "Peji",
            46.0,
            34.0,
            12.0,
            &[8.0, 7.0, 3.0, 3.0],
        ));

        // Shuffle to ensure ordering is geometry-based, not input order.
        spans.reverse();
        assert_eq!(
            assemble_text_in_reading_order(&spans),
            "Hello 世界\n中文 Peji"
        );
    }

    #[test]
    fn selection_hits_only_intersecting_boxes_and_clears() {
        let mut selection = TextSelection::new();
        selection.set_spans(vec![
            span("A", 0.0, 0.0, 10.0, 10.0),
            span("B", 20.0, 0.0, 10.0, 10.0),
            span("C", 0.0, 30.0, 10.0, 10.0),
        ]);

        selection.select_box(DocPoint::new(8.0, 5.0), DocPoint::new(18.0, 5.0));
        assert_eq!(selection.selected_text(), "A");
        assert_eq!(selection.selected_count(), 1);

        selection.select_box(DocPoint::new(15.0, 35.0), DocPoint::new(5.0, 5.0));
        assert_eq!(selection.selected_text(), "A\nC");
        assert_eq!(selection.selected_count(), 2);

        selection.select_box(DocPoint::new(100.0, 100.0), DocPoint::new(120.0, 120.0));
        assert_eq!(selection.selected_text(), "");
        assert_eq!(selection.selected_count(), 0);

        selection.clear();
        assert_eq!(selection.selected_text(), "");
        assert!(selection.selection_rect().is_none());
    }

    #[test]
    fn selected_boxes_merge_within_a_line() {
        let mut selection = TextSelection::new();
        selection.set_spans(vec![
            span("H", 0.0, 0.0, 8.0, 12.0),
            span("i", 8.0, 0.0, 4.0, 12.0),
            span("X", 100.0, 50.0, 8.0, 12.0),
        ]);
        selection.select_box(DocPoint::new(-1.0, -1.0), DocPoint::new(50.0, 20.0));
        let boxes = selection.selected_boxes();
        assert_eq!(boxes, vec![DocRect::new(0.0, 0.0, 12.0, 12.0)]);
    }

    #[test]
    fn rotated_view_pointer_maps_back_to_the_correct_docspace_hit() {
        let doc_size = DocSize::new(200.0, 100.0);
        let view_size = DocSize::new(100.0, 100.0);
        let mut viewport = Viewport::new();
        assert!(viewport.fit(doc_size, view_size));
        assert!(viewport.rotate(90.0));
        let output = viewport.output(doc_size, view_size);

        let mut selection = TextSelection::new();
        selection.set_spans(vec![
            span("A", 10.0, 10.0, 20.0, 12.0),
            span("B", 10.0, 60.0, 20.0, 12.0),
        ]);

        let center_a = DocPoint::new(20.0, 16.0);
        let view_point = output.doc_to_view.doc_to_view(center_a);
        let recovered = view_to_doc(&output.doc_to_view, view_point)
            .expect("rotated doc_to_view must be invertible");
        assert!((recovered.x - center_a.x).abs() < 1e-9);
        assert!((recovered.y - center_a.y).abs() < 1e-9);

        selection.select_box(recovered, DocPoint::new(20.0, 16.0));
        assert_eq!(selection.selected_text(), "A");
    }

    #[test]
    fn view_to_doc_rejects_degenerate_matrix() {
        let matrix = Affine2D::scale(0.0, 0.0);
        assert!(view_to_doc(&matrix, ViewPoint::new(1.0, 2.0)).is_none());
    }
}
