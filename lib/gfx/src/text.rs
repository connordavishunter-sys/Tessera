//! Text: a font (fontdue's, from TTF or OTF bytes) whose glyphs are
//! rasterised once per size and kept. Glyphs are laid out on whole pixels,
//! with the font's kerning, and blended into the canvas by their coverage.
//! Kerning comes from the font's GPOS table (its `kern` feature's pair
//! adjustments, as modern fonts such as Inter have it), read once for the
//! printable ASCII pairs, else from the old `kern` table (fontdue's).
//! No shaping: one glyph per `char`, left to right, which is what the
//! interface's Latin text and a terminal need.

use alloc::collections::BTreeMap;
use alloc::vec::Vec;

use crate::{Canvas, Rect, Rgb};

/// A line's vertical measures at one size, in pixels.
#[derive(Clone, Copy, Debug)]
pub struct Line {
    /// Above the baseline (positive).
    pub ascent: f32,
    /// Below it (negative).
    pub descent: f32,
    /// From one baseline to the next.
    pub height: f32,
}

/// The characters whose pairs are kerned from GPOS.
const KERNED: core::ops::RangeInclusive<char> = ' '..='~';

pub struct Font {
    font: fontdue::Font,
    /// GPOS kerning, in font units, and the units per em.
    kern: BTreeMap<(char, char), i16>,
    units: f32,
    /// (char, size's bits) -> its metrics and coverage.
    cache: BTreeMap<(u32, u32), (fontdue::Metrics, Vec<u8>)>,
}

impl Font {
    pub fn from_bytes(data: &[u8]) -> Result<Font, &'static str> {
        let font = fontdue::Font::from_bytes(data, fontdue::FontSettings::default())?;
        let face = ttf_parser::Face::parse(data, 0).map_err(|_| "not a font ttf-parser reads")?;
        Ok(Font { font, kern: gpos_kerning(&face), units: face.units_per_em() as f32, cache: BTreeMap::new() })
    }

    /// The adjustment between `a` and `b` at `px` (negative: closer).
    pub fn kern(&self, a: char, b: char, px: f32) -> f32 {
        match self.kern.get(&(a, b)) {
            Some(&k) => k as f32 * px / self.units,
            None if self.kern.is_empty() => self.font.horizontal_kern(a, b, px).unwrap_or(0.0),
            None => 0.0,
        }
    }

    pub fn line(&self, px: f32) -> Line {
        match self.font.horizontal_line_metrics(px) {
            Some(m) => Line { ascent: m.ascent, descent: m.descent, height: m.new_line_size },
            None => Line { ascent: px * 0.8, descent: -px * 0.2, height: px * 1.2 },
        }
    }

    /// How far the pen moves for `c` at `px`.
    pub fn advance(&self, c: char, px: f32) -> f32 {
        self.font.metrics(c, px).advance_width
    }

    /// How wide `s` is at `px`.
    pub fn measure(&self, px: f32, s: &str) -> f32 {
        let mut w = 0.0;
        let mut prev = None;
        for c in s.chars() {
            if let Some(p) = prev {
                w += self.kern(p, c, px);
            }
            w += self.font.metrics(c, px).advance_width;
            prev = Some(c);
        }
        w
    }

    fn glyph(&mut self, c: char, px: f32) -> &(fontdue::Metrics, Vec<u8>) {
        let font = &self.font;
        self.cache.entry((c as u32, px.to_bits())).or_insert_with(|| font.rasterize(c, px))
    }

    /// Draw `s` at `px` with its baseline at `baseline`, starting at `x`,
    /// in `color`; where the next character would go.
    pub fn draw(&mut self, cv: &mut Canvas, px: f32, x: f32, baseline: i32, color: Rgb, s: &str) -> f32 {
        let mut pen = x;
        let mut prev = None;
        let mut drawn = Rect::new(0, 0, 0, 0);
        for c in s.chars() {
            if let Some(p) = prev {
                pen += self.kern(p, c, px);
            }
            prev = Some(c);
            let (m, cover) = self.glyph(c, px);
            let gx = crate::iround(pen) + m.xmin;
            let gy = baseline - m.ymin - m.height as i32;
            for row in 0..m.height {
                for col in 0..m.width {
                    cv.blend(gx + col as i32, gy + row as i32, color, cover[row * m.width + col]);
                }
            }
            drawn = drawn.union(Rect::new(gx, gy, m.width as i32, m.height as i32));
            pen += m.advance_width;
        }
        cv.mark(drawn);
        pen
    }
}

/// The `kern` feature's pair adjustments between the `KERNED` characters:
/// for each pair, the first subtable of each lookup that has it, summed
/// over the lookups.
fn gpos_kerning(face: &ttf_parser::Face) -> BTreeMap<(char, char), i16> {
    use ttf_parser::gpos::{PairAdjustment, PositioningSubtable};
    let mut out = BTreeMap::new();
    let Some(gpos) = face.tables().gpos else { return out };
    let chars: Vec<(char, ttf_parser::GlyphId)> = KERNED.filter_map(|c| Some((c, face.glyph_index(c)?))).collect();
    let mut lookups: Vec<u16> = Vec::new();
    for f in gpos.features {
        if f.tag == ttf_parser::Tag::from_bytes(b"kern") {
            lookups.extend(f.lookup_indices);
        }
    }
    lookups.sort_unstable();
    lookups.dedup();
    for li in lookups {
        let Some(lookup) = gpos.lookups.get(li) else { continue };
        let subtables: Vec<PairAdjustment> = lookup
            .subtables
            .into_iter::<PositioningSubtable>()
            .filter_map(|s| if let PositioningSubtable::Pair(p) = s { Some(p) } else { None })
            .collect();
        for &(a, ga) in &chars {
            for &(b, gb) in &chars {
                let found = subtables.iter().find_map(|p| match p {
                    PairAdjustment::Format1 { coverage, sets } => sets.get(coverage.get(ga)?)?.get(gb),
                    PairAdjustment::Format2 { coverage, classes, matrix } => {
                        coverage.get(ga)?;
                        matrix.get((classes.0.get(ga), classes.1.get(gb)))
                    }
                });
                if let Some((first, _)) = found
                    && first.x_advance != 0
                {
                    *out.entry((a, b)).or_insert(0) += first.x_advance;
                }
            }
        }
    }
    out
}
