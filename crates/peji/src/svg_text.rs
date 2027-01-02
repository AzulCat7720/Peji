//! Selectable SVG text extraction built on `usvg`'s positioned glyph layout.
//!
//! `usvg` resolves `<text>`/`<tspan>` layout, `text-anchor`, font fallback and
//! ancestor transforms before turning text into paths. We read that same
//! layout (`Text::layouted`) and emit one [`TextSpan`] per positioned glyph in
//! `DocSpace` (the SVG canvas coordinate space), so SVG selection reuses the
//! exact same `peji_core::TextSelection` pipeline as PDF.
//!
//! Glyph boxes come from font metrics (`head`/`hhea`/`hmtx` tables) mapped
//! through the layout transform and the text node's `abs_transform`. This keeps
//! translation, scale, rotation and `text-anchor` alignment aligned with the
//! rendered glyphs without depending on UI code.
//!
//! Deliberately degraded as unselectable (never guessed with misplaced
//! highlights):
//! * `textPath` chunks (an entire `<text>` node containing one is skipped)
//! * stroke-only text (`fill="none"` with a stroke)
//! * invisible text spans and glyphs whose font metrics cannot be read

use std::collections::HashMap;

use core_types::{Affine2D, DocPoint, DocRect, TextDirection, TextSpan};
use resvg::tiny_skia::Transform;
use resvg::usvg::{self, FontKey, Node, Text, TextFlow, WritingMode};

/// Result of extracting selectable text from one parsed SVG tree.
#[derive(Debug, Default)]
pub struct SvgTextLayer {
    /// Selectable glyph spans in `DocSpace`.
    pub spans: Vec<TextSpan>,
    /// Whether the tree contains any `<text>` node at all.
    pub has_text_nodes: bool,
    /// Whether text was skipped because its layout/paint is not reliably
    /// selectable (textPath, stroke-only text, missing font metrics, ...).
    pub has_unselectable_text: bool,
}

struct ParsedFont {
    data: usvg::FontData,
    ascender: f32,
    descender: f32,
    number_of_hmetrics: u16,
    hmtx_offset: usize,
    hmtx_length: usize,
}

impl ParsedFont {
    fn parse(data: usvg::FontData) -> Option<Self> {
        let bytes = data.as_bytes();
        let directory = table_directory_offset(bytes, data.index)?;
        let head = find_table(bytes, directory, *b"head")?;
        let hhea = find_table(bytes, directory, *b"hhea")?;
        let hmtx = find_table(bytes, directory, *b"hmtx")?;

        let units_per_em = read_u16(bytes, head.offset.checked_add(18)?)?;
        if units_per_em == 0 {
            return None;
        }
        let ascender = read_i16(bytes, hhea.offset.checked_add(4)?)?;
        let descender = read_i16(bytes, hhea.offset.checked_add(6)?)?;
        let number_of_hmetrics = read_u16(bytes, hhea.offset.checked_add(34)?)?;
        if number_of_hmetrics == 0 || ascender <= descender {
            return None;
        }

        let parsed = Self {
            data,
            ascender: f32::from(ascender),
            descender: f32::from(descender),
            number_of_hmetrics,
            hmtx_offset: hmtx.offset,
            hmtx_length: hmtx.length,
        };
        // Validate that the first hmtx record is readable.
        parsed.advance_units(0)?;
        Some(parsed)
    }

    fn advance_units(&self, glyph_id: u32) -> Option<f32> {
        let index = glyph_id.min(u32::from(self.number_of_hmetrics).saturating_sub(1));
        let record = usize::try_from(index).ok()?.checked_mul(4)?;
        if record.checked_add(2)? > self.hmtx_length {
            return None;
        }
        let offset = self.hmtx_offset.checked_add(record)?;
        read_u16(self.data.as_bytes(), offset).map(f32::from)
    }
}

#[derive(Clone, Copy)]
struct TableRecord {
    offset: usize,
    length: usize,
}

fn table_directory_offset(bytes: &[u8], face_index: u32) -> Option<usize> {
    if bytes.len() < 12 {
        return None;
    }
    if &bytes[..4] == b"ttcf" {
        let num_fonts = read_u32(bytes, 8)?;
        if face_index >= num_fonts {
            return None;
        }
        let position = 12usize.checked_add(usize::try_from(face_index).ok()?.checked_mul(4)?)?;
        let offset = read_u32(bytes, position)? as usize;
        offset.checked_add(12).filter(|end| *end <= bytes.len())?;
        Some(offset)
    } else {
        Some(0)
    }
}

fn find_table(bytes: &[u8], directory: usize, tag: [u8; 4]) -> Option<TableRecord> {
    let num_tables = usize::from(read_u16(bytes, directory.checked_add(4)?)?);
    for index in 0..num_tables {
        let record = directory
            .checked_add(12)?
            .checked_add(index.checked_mul(16)?)?;
        if record.checked_add(16)? > bytes.len() {
            return None;
        }
        if bytes[record..record + 4] == tag {
            let offset = read_u32(bytes, record.checked_add(8)?)? as usize;
            let length = read_u32(bytes, record.checked_add(12)?)? as usize;
            offset
                .checked_add(length)
                .filter(|end| *end <= bytes.len())?;
            return Some(TableRecord { offset, length });
        }
    }
    None
}

fn read_u16(bytes: &[u8], offset: usize) -> Option<u16> {
    let slice = bytes.get(offset..offset.checked_add(2)?)?;
    Some(u16::from_be_bytes([slice[0], slice[1]]))
}

fn read_i16(bytes: &[u8], offset: usize) -> Option<i16> {
    read_u16(bytes, offset).map(|value| value as i16)
}

fn read_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    let slice = bytes.get(offset..offset.checked_add(4)?)?;
    Some(u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

/// Extract selectable glyph spans from a parsed SVG tree into `DocSpace`.
pub fn extract_svg_text(tree: &usvg::Tree) -> SvgTextLayer {
    let mut layer = SvgTextLayer {
        has_text_nodes: tree.has_text_nodes(),
        ..SvgTextLayer::default()
    };
    let mut fonts: HashMap<FontKey, Option<ParsedFont>> = HashMap::new();
    collect_group(tree, tree.root(), &mut fonts, &mut layer);
    layer
}

fn collect_group(
    tree: &usvg::Tree,
    group: &usvg::Group,
    fonts: &mut HashMap<FontKey, Option<ParsedFont>>,
    layer: &mut SvgTextLayer,
) {
    for node in group.children() {
        match node {
            Node::Group(child) => collect_group(tree, child, fonts, layer),
            Node::Text(text) => collect_text(tree, text, fonts, layer),
            Node::Image(image) => {
                if let usvg::ImageKind::SVG(nested) = image.kind()
                    && nested.has_text_nodes()
                {
                    // Text inside an embedded SVG <image> is subject to the
                    // image's own placement; do not guess its boxes.
                    layer.has_unselectable_text = true;
                }
            }
            Node::Path(_) => {}
        }
    }
}

fn collect_text(
    tree: &usvg::Tree,
    text: &Text,
    fonts: &mut HashMap<FontKey, Option<ParsedFont>>,
    layer: &mut SvgTextLayer,
) {
    if text
        .chunks()
        .iter()
        .any(|chunk| matches!(chunk.text_flow(), TextFlow::Path(_)))
    {
        // `textPath` layout follows an arbitrary curve; its glyph boxes are
        // deliberately not approximated. Skip the whole text element so no
        // partial or misplaced highlight can appear.
        layer.has_unselectable_text = true;
        return;
    }

    let direction = match text.writing_mode() {
        WritingMode::LeftToRight => TextDirection::Ltr,
        WritingMode::TopToBottom => TextDirection::Vertical,
    };
    let abs_transform = text.abs_transform();

    for span in text.layouted() {
        if !span.visible || span.positioned_glyphs.is_empty() {
            continue;
        }
        if span.fill.is_none() {
            // Stroke-only (outline) text: metrics boxes do not cover the
            // stroke geometry reliably, so degrade instead of mis-highlighting.
            layer.has_unselectable_text = true;
            continue;
        }

        for glyph in &span.positioned_glyphs {
            if glyph.text.is_empty() {
                continue;
            }
            let metrics = fonts
                .entry(glyph.font)
                .or_insert_with(|| tree.font(glyph.font).cloned().and_then(ParsedFont::parse));
            let Some(metrics) = metrics else {
                layer.has_unselectable_text = true;
                continue;
            };
            let Some(advance) = metrics.advance_units(glyph.id.0) else {
                layer.has_unselectable_text = true;
                continue;
            };

            let glyph_transform = abs_transform.pre_concat(glyph.outline_transform());
            let corners = [
                (0.0_f32, metrics.ascender),
                (advance, metrics.ascender),
                (advance, metrics.descender),
                (0.0_f32, metrics.descender),
            ];
            let mut polygon = Vec::with_capacity(4);
            let mut min_x = f64::INFINITY;
            let mut min_y = f64::INFINITY;
            let mut max_x = f64::NEG_INFINITY;
            let mut max_y = f64::NEG_INFINITY;
            for (x, y) in corners {
                let transformed = map_point(glyph_transform, x, y);
                min_x = min_x.min(transformed.x);
                min_y = min_y.min(transformed.y);
                max_x = max_x.max(transformed.x);
                max_y = max_y.max(transformed.y);
                polygon.push(transformed);
            }
            if !min_x.is_finite() || !min_y.is_finite() || !max_x.is_finite() || !max_y.is_finite()
            {
                continue;
            }
            let width = max_x - min_x;
            let height = max_y - min_y;
            if width <= 0.0 || height <= 0.0 {
                continue;
            }

            layer.spans.push(TextSpan {
                text: glyph.text.clone(),
                bbox: DocRect::new(min_x, min_y, width, height),
                polygon,
                matrix: Affine2D::identity(),
                direction,
                confidence: 1.0,
            });
        }
    }
}

fn map_point(transform: Transform, x: f32, y: f32) -> DocPoint {
    // tiny-skia uses the column-vector convention:
    // x' = sx*x + kx*y + tx, y' = ky*x + sy*y + ty.
    DocPoint::new(
        f64::from(transform.sx * x + transform.kx * y + transform.tx),
        f64::from(transform.ky * x + transform.sy * y + transform.ty),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use peji_core::TextSelection;

    fn parse_with_latin_font(svg: &str) -> usvg::Tree {
        let mut database = usvg::fontdb::Database::new();
        database.load_font_data(epaint_default_fonts::HACK_REGULAR.to_vec());
        let family = database
            .faces()
            .next()
            .and_then(|face| face.families.first())
            .map(|(name, _)| name.clone())
            .expect("embedded test font should have a family name");
        database.set_serif_family(family.clone());
        database.set_sans_serif_family(family.clone());
        database.set_cursive_family(family.clone());
        database.set_fantasy_family(family.clone());
        database.set_monospace_family(family.clone());
        let resolver = usvg::FontdbResolver::new(move || database);
        let options = usvg::Options {
            font_family: family,
            ..usvg::Options::default()
        };
        let resolvers = usvg::Resolvers {
            font: &resolver,
            ..usvg::Resolvers::default()
        };
        usvg::Tree::from_str(svg, &options, &resolvers).expect("test SVG should parse")
    }

    fn select_all(tree: &usvg::Tree) -> String {
        let layer = extract_svg_text(tree);
        let mut selection = TextSelection::new();
        selection.set_spans(layer.spans);
        selection.select_box(
            DocPoint::new(-10_000.0, -10_000.0),
            DocPoint::new(10_000.0, 10_000.0),
        );
        selection.selected_text().to_owned()
    }

    fn union_bbox(spans: &[TextSpan]) -> DocRect {
        let mut x0 = f64::INFINITY;
        let mut y0 = f64::INFINITY;
        let mut x1 = f64::NEG_INFINITY;
        let mut y1 = f64::NEG_INFINITY;
        for span in spans {
            x0 = x0.min(span.bbox.x);
            y0 = y0.min(span.bbox.y);
            x1 = x1.max(span.bbox.x + span.bbox.width);
            y1 = y1.max(span.bbox.y + span.bbox.height);
        }
        DocRect::new(x0, y0, x1 - x0, y1 - y0)
    }

    #[test]
    fn tspan_segments_assemble_into_one_text() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="400" height="120">
            <text x="10" y="40" font-family="Hack" font-size="20">Hello <tspan fill="#c00">beautiful</tspan> world</text>
            <text x="10" y="80" font-family="Hack" font-size="20">L1<tspan x="10" dy="24">L2</tspan></text>
        </svg>"##;
        let tree = parse_with_latin_font(svg);
        assert_eq!(select_all(&tree), "Hello beautiful world\nL1\nL2");
    }

    #[test]
    fn transform_translate_scale_maps_glyph_boxes_to_docspace() {
        let reference = r#"<svg xmlns="http://www.w3.org/2000/svg" width="300" height="200">
            <text x="10" y="20" font-family="Hack" font-size="10">Hi</text>
        </svg>"#;
        let transformed = r#"<svg xmlns="http://www.w3.org/2000/svg" width="300" height="200">
            <g transform="translate(100 50) scale(2)">
                <text x="10" y="20" font-family="Hack" font-size="10">Hi</text>
            </g>
        </svg>"#;

        let ref_layer = extract_svg_text(&parse_with_latin_font(reference));
        let got_layer = extract_svg_text(&parse_with_latin_font(transformed));
        assert!(!ref_layer.spans.is_empty());
        assert_eq!(ref_layer.spans.len(), got_layer.spans.len());

        let ref_box = union_bbox(&ref_layer.spans);
        let got_box = union_bbox(&got_layer.spans);
        let expect_x = 100.0 + ref_box.x * 2.0;
        let expect_y = 50.0 + ref_box.y * 2.0;
        assert!((got_box.x - expect_x).abs() < 1e-3, "{got_box:?}");
        assert!((got_box.y - expect_y).abs() < 1e-3, "{got_box:?}");
        assert!((got_box.width - ref_box.width * 2.0).abs() < 1e-3);
        assert!((got_box.height - ref_box.height * 2.0).abs() < 1e-3);
    }

    #[test]
    fn text_anchor_aligns_start_middle_and_end_around_anchor_point() {
        let anchor_x = 200.0;
        let mut boxes = Vec::new();
        for (anchor, svg_anchor) in [
            ("start", ""),
            ("middle", r#" text-anchor="middle""#),
            ("end", r#" text-anchor="end""#),
        ] {
            let svg = format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" width="400" height="80">
                    <text x="{anchor_x}" y="40" font-family="Hack" font-size="20"{svg_anchor}>MMMM</text>
                </svg>"#
            );
            let layer = extract_svg_text(&parse_with_latin_font(&svg));
            assert!(
                !layer.spans.is_empty(),
                "anchor {anchor} should produce spans"
            );
            boxes.push((anchor, union_bbox(&layer.spans)));
        }

        let (_, start) = boxes[0];
        let (_, middle) = boxes[1];
        let (_, end) = boxes[2];
        assert!((start.x - anchor_x).abs() < 1e-3, "start: {start:?}");
        assert!(
            ((middle.x + middle.width / 2.0) - anchor_x).abs() < 1e-3,
            "middle: {middle:?}"
        );
        assert!(
            ((end.x + end.width) - anchor_x).abs() < 1e-3,
            "end: {end:?}"
        );
    }

    #[test]
    fn rotated_text_boxes_and_selection_hit_in_docspace() {
        let reference = r#"<svg xmlns="http://www.w3.org/2000/svg" width="200" height="200">
            <text x="0" y="0" font-family="Hack" font-size="20">AB</text>
        </svg>"#;
        let rotated = r#"<svg xmlns="http://www.w3.org/2000/svg" width="200" height="200">
            <text x="0" y="0" font-family="Hack" font-size="20" transform="rotate(90 0 0)">AB</text>
        </svg>"#;

        let ref_layer = extract_svg_text(&parse_with_latin_font(reference));
        let ref_box = union_bbox(&ref_layer.spans);
        let rot_layer = extract_svg_text(&parse_with_latin_font(rotated));
        let rot_box = union_bbox(&rot_layer.spans);
        // rotate(90) maps (x, y) -> (-y, x).
        assert!(
            (rot_box.x - (-(ref_box.y + ref_box.height))).abs() < 1e-3,
            "{rot_box:?}"
        );
        assert!((rot_box.y - ref_box.x).abs() < 1e-3, "{rot_box:?}");
        assert!((rot_box.width - ref_box.height).abs() < 1e-3, "{rot_box:?}");
        assert!((rot_box.height - ref_box.width).abs() < 1e-3, "{rot_box:?}");
        // Rotated boxes still carry a rotated quad polygon.
        let first_polygon = &rot_layer.spans[0].polygon;
        assert_eq!(first_polygon.len(), 4);
        assert!(
            (first_polygon[1].x - first_polygon[0].x).abs() > 1e-3
                || (first_polygon[1].y - first_polygon[0].y).abs() > 1e-3
        );

        let first_center = {
            let bbox = rot_layer.spans[0].bbox;
            DocPoint::new(bbox.x + bbox.width / 2.0, bbox.y + bbox.height / 2.0)
        };
        let mut selection = TextSelection::new();
        selection.set_spans(rot_layer.spans);
        selection.select_box(first_center, first_center);
        assert_eq!(selection.selected_text(), "A");

        let top_left = DocPoint::new(rot_box.x - 1.0, rot_box.y - 1.0);
        let bottom_right = DocPoint::new(
            rot_box.x + rot_box.width + 1.0,
            rot_box.y + rot_box.height + 1.0,
        );
        selection.select_box(top_left, bottom_right);
        assert_eq!(selection.selected_count(), 2);
        assert!(selection.selected_text().contains('A'));
        assert!(selection.selected_text().contains('B'));

        // A common tilted rotation still assembles as one left-to-right line.
        let tilted = r#"<svg xmlns="http://www.w3.org/2000/svg" width="200" height="200">
            <text x="40" y="40" font-family="Hack" font-size="20" transform="rotate(30 40 40)">AB</text>
        </svg>"#;
        let tilted_layer = extract_svg_text(&parse_with_latin_font(tilted));
        let tilted_box = union_bbox(&tilted_layer.spans);
        let mut tilted_selection = TextSelection::new();
        tilted_selection.set_spans(tilted_layer.spans);
        tilted_selection.select_box(
            DocPoint::new(tilted_box.x - 1.0, tilted_box.y - 1.0),
            DocPoint::new(
                tilted_box.x + tilted_box.width + 1.0,
                tilted_box.y + tilted_box.height + 1.0,
            ),
        );
        assert_eq!(tilted_selection.selected_text(), "AB");
    }

    #[test]
    fn text_path_and_stroke_only_text_degrade_to_unselectable() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="400" height="160">
            <defs><path id="curve" d="M 10 100 L 300 100"/></defs>
            <text x="10" y="30" font-family="Hack" font-size="20">Normal</text>
            <text font-family="Hack" font-size="20"><textPath href="#curve">On a path</textPath></text>
            <text x="10" y="140" font-family="Hack" font-size="20" fill="none" stroke="black">Outline</text>
        </svg>"##;
        let layer = extract_svg_text(&parse_with_latin_font(svg));
        assert!(layer.has_text_nodes);
        assert!(layer.has_unselectable_text);
        assert!(!layer.spans.is_empty());
        let mut selection = TextSelection::new();
        selection.set_spans(layer.spans);
        selection.select_box(
            DocPoint::new(-10_000.0, -10_000.0),
            DocPoint::new(10_000.0, 10_000.0),
        );
        assert_eq!(selection.selected_text(), "Normal");
    }

    #[test]
    fn graphics_only_svg_has_no_text_nodes_or_spans() {
        let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100">
            <rect width="100" height="100" fill="red"/>
        </svg>"#;
        let layer = extract_svg_text(&parse_with_latin_font(svg));
        assert!(!layer.has_text_nodes);
        assert!(!layer.has_unselectable_text);
        assert!(layer.spans.is_empty());
    }
}
