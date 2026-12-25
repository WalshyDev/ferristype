//! Draws the glyphs and writes the font file. The outlines are the ones of JetBrains Mono.

use std::collections::BTreeMap;

use read_fonts::tables::glyf::{
    Anchor, CompositeGlyphFlags, CurvePoint, Glyph as Outline, SimpleGlyphFlags, Transform,
};
use read_fonts::types::GlyphId;
use read_fonts::{FontRef, TableProvider};

use crate::bytes::Put;
use crate::machine::Machine;
use crate::otl::{build_gdef, build_gpos};
use crate::output::{ADVANCE, LINE_HEIGHT};
use crate::set::Glyph;
use crate::sfnt;
use crate::text::{FUEL_BLOCK, Role};

const SOURCE: &[u8] = include_bytes!("../assets/JetBrainsMono-Regular.ttf");
const ASCENT: i16 = 1020;
const DESCENT: i16 = -300;
const OUT_OF_FUEL: &str = "error: out of fuel, add spaces to the end";
/// What a layer has instead of a colour to be drawn in the colour of the text.
const TEXT_COLOUR: u16 = 0xFFFF;

const NAMES: [(u16, &str); 10] = [
    (
        0,
        "Copyright 2020 The JetBrains Mono Project Authors (https://github.com/JetBrains/JetBrainsMono)",
    ),
    (1, "Ferristype"),
    (2, "Regular"),
    (3, "1.000;Ferristype-Regular"),
    (4, "Ferristype"),
    (5, "Version 1.000"),
    (6, "Ferristype-Regular"),
    (10, "Runs the Rust you type in it."),
    (
        13,
        "This Font Software is licensed under the SIL Open Font License, Version 1.1.",
    ),
    (14, "https://openfontlicense.org"),
];

/// Colours that can be read on light backgrounds, and ones for dark backgrounds.
const PALETTES: [[u32; 7]; 2] = [
    [0x8A8178, 0xB4451F, 0x7A3E9D, 0x2F7D4F, 0x1F6FA8, 0x9A6A00, 0xC62828],
    [0x9A9088, 0xFF8A5C, 0xC99BEA, 0x8FD19E, 0x7CC0F0, 0xE8C06A, 0xFF7070],
];
const RED: u16 = 6;

fn colour(role: Role) -> u16 {
    match role {
        Role::Plain => TEXT_COLOUR,
        Role::LineComment | Role::BlockComment => 0,
        Role::Keyword => 1,
        Role::Number | Role::Escape | Role::Hole => 2,
        Role::Text => 3,
        Role::Call => 4,
        Role::Kind => 5,
    }
}

type Bounds = [i16; 4];

/// How big a glyph is, or the biggest ones of a font.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Size {
    points: u16,
    contours: u16,
    parts: u16,
    /// How many glyphs are inside each other.
    depth: u16,
}

impl Size {
    fn most(self, other: Self) -> Self {
        Self {
            points: self.points.max(other.points),
            contours: self.contours.max(other.contours),
            parts: self.parts.max(other.parts),
            depth: self.depth.max(other.depth),
        }
    }
}

/// The lines and curves around each part of a glyph.
type Contours = Vec<Vec<CurvePoint>>;

fn moved(mut contours: Contours, x: i16, y: i16) -> Contours {
    for point in contours.iter_mut().flatten() {
        point.x += x;
        point.y += y;
    }
    contours
}

/// Adds the points in the middle of two others that are not on the curve, which an outline can leave out.
///
/// Chrome on Windows adds up the places of those two in 16 bits to find the middle, so more than 16,384 units to the right
/// it gets a place far to the left, and draws a line to there.
fn with_middles(contours: Contours) -> Contours {
    let with_middles = |contour: Vec<CurvePoint>| {
        let next = contour.iter().cycle().skip(1);
        let points = contour.iter().zip(next).flat_map(|(point, next)| {
            let middle = CurvePoint {
                x: point.x.midpoint(next.x),
                y: point.y.midpoint(next.y),
                on_curve: true,
                ..*point
            };
            let is_left_out = !point.on_curve && !next.on_curve;
            std::iter::once(*point).chain(is_left_out.then_some(middle))
        });
        points.collect()
    };
    contours.into_iter().map(with_middles).collect()
}

/// Writes an outline without hints, which are for the glyph numbers and tables of the source.
fn outline(contours: &Contours) -> Vec<u8> {
    let points: Vec<&CurvePoint> = contours.iter().flatten().collect();
    if points.is_empty() {
        return Vec::new();
    }

    let across = || points.iter().map(|point| point.x);
    let up = || points.iter().map(|point| point.y);
    let bounds = [across().min(), up().min(), across().max(), up().max()];
    let mut bytes = Vec::new();
    bytes.u16(contours.len() as u16);
    for side in bounds {
        bytes.i16(side.expect("there are points"));
    }
    let mut end = 0;
    for contour in contours {
        end += contour.len();
        bytes.u16(end as u16 - 1);
    }
    bytes.u16(0);

    let (across, across_flags) = steps(across(), SimpleGlyphFlags::X_SHORT_VECTOR, X_SAME);
    let (up, up_flags) = steps(up(), SimpleGlyphFlags::Y_SHORT_VECTOR, Y_SAME);
    for (point, (across, up)) in points.iter().zip(across_flags.into_iter().zip(up_flags)) {
        let on_curve = if point.on_curve {
            SimpleGlyphFlags::ON_CURVE_POINT
        } else {
            SimpleGlyphFlags::empty()
        };
        bytes.push((on_curve | across | up).bits());
    }
    bytes.extend(across);
    bytes.extend(up);
    bytes
}

const X_SAME: SimpleGlyphFlags = SimpleGlyphFlags::X_IS_SAME_OR_POSITIVE_X_SHORT_VECTOR;
const Y_SAME: SimpleGlyphFlags = SimpleGlyphFlags::Y_IS_SAME_OR_POSITIVE_Y_SHORT_VECTOR;

/// How far it is from each point to the next one, and the flags that say how that is written.
fn steps(
    places: impl Iterator<Item = i16>,
    short: SimpleGlyphFlags,
    same: SimpleGlyphFlags,
) -> (Vec<u8>, Vec<SimpleGlyphFlags>) {
    let mut bytes = Vec::new();
    let mut last = 0;
    let flags = places.map(|place| {
        let step = place - last;
        last = place;
        if step == 0 {
            return same;
        }

        let Ok(size) = u8::try_from(step.unsigned_abs()) else {
            bytes.i16(step);
            return SimpleGlyphFlags::empty();
        };

        bytes.push(size);
        if step > 0 { short | same } else { short }
    });
    let flags = flags.collect();
    (bytes, flags)
}

/// The outline of each glyph, and how much room it takes.
struct Outlines<'a> {
    source: FontRef<'a>,
    data: Vec<Vec<u8>>,
}

impl Outlines<'_> {
    /// The outline of a glyph of the source, which can be made of other glyphs.
    fn contours(&self, id: GlyphId) -> Contours {
        let loca = self.source.loca(None).expect("the source has outlines");
        let glyf = self.source.glyf().expect("the source has outlines");
        match loca.get_glyf(id, &glyf).expect("a glyph of the source") {
            None => Vec::new(),
            Some(Outline::Simple(simple)) => {
                let mut points = simple.points();
                let mut start = 0;
                let contours = simple.end_pts_of_contours().iter().map(|end| {
                    let count = usize::from(end.get()) + 1 - start;
                    start += count;
                    points.by_ref().take(count).collect()
                });
                contours.collect()
            }
            Some(Outline::Composite(composite)) => {
                let parts = composite.components().flat_map(|part| {
                    let Anchor::Offset { x, y } = part.anchor else {
                        panic!("the source puts parts of glyphs on points");
                    };
                    assert_eq!(
                        part.transform,
                        Transform::default(),
                        "the source only moves parts of glyphs"
                    );
                    moved(self.contours(part.glyph), x, y)
                });
                parts.collect()
            }
        }
    }

    fn bounds(&self, glyph: Glyph) -> Option<Bounds> {
        let data = &self.data[usize::from(glyph)];
        (!data.is_empty()).then(|| [1, 2, 3, 4].map(|at| i16::from_be_bytes([data[2 * at], data[2 * at + 1]])))
    }

    fn size(&self, glyph: Glyph) -> Size {
        let data = &self.data[usize::from(glyph)];
        let word = |at: usize| u16::from_be_bytes([data[at], data[at + 1]]);
        if data.is_empty() {
            return Size::default();
        }

        let contours = word(0);
        if contours as i16 >= 0 {
            return Size {
                points: if contours == 0 {
                    0
                } else {
                    word(8 + 2 * usize::from(contours)) + 1
                },
                contours,
                ..Size::default()
            };
        }

        let inside = self.size(word(12));
        Size {
            parts: 1,
            depth: inside.depth + 1,
            ..inside
        }
    }

    /// The biggest glyphs with an outline of their own, and the biggest ones made of others. These have to be right: Windows
    /// draws nothing at all with a font that asks for too much room.
    fn most(&self) -> (Size, Size) {
        let sizes = (0..self.data.len() as Glyph).map(|glyph| self.size(glyph));
        let (simple, composite): (Vec<Size>, Vec<Size>) = sizes.partition(|size| size.parts == 0);
        let most = |sizes: Vec<Size>| sizes.into_iter().fold(Size::default(), Size::most);
        (most(simple), most(composite))
    }

    /// An outline that is the same as the one of another glyph.
    fn same(&self, glyph: Glyph) -> Vec<u8> {
        let Some(bounds) = self.bounds(glyph) else {
            return Vec::new();
        };

        let mut bytes = Vec::new();
        bytes.i16(-1);
        for side in bounds {
            bytes.i16(side);
        }
        let flags = CompositeGlyphFlags::ARG_1_AND_2_ARE_WORDS | CompositeGlyphFlags::ARGS_ARE_XY_VALUES;
        bytes.u16(flags.bits()).u16(glyph).i16(0).i16(0);
        bytes
    }
}

/// Colours glyphs, each as one layer: the glyph with the shape, and the colour. A layer cannot be the coloured glyph itself,
/// because Firefox on macOS then ignores the palette that a page asks for.
fn colour_table(coloured: &BTreeMap<Glyph, (Glyph, u16)>) -> Vec<u8> {
    let count = coloured.len() as u16;
    let header = 14;
    let mut bytes = Vec::new();
    bytes
        .u16(0)
        .u16(count)
        .u32(header)
        .u32(header + 6 * u32::from(count))
        .u16(count);
    for (layer, glyph) in coloured.keys().enumerate() {
        bytes.u16(*glyph).u16(layer as u16).u16(1);
    }
    for (shape, colour) in coloured.values() {
        bytes.u16(*shape).u16(*colour);
    }
    bytes
}

fn palette_table() -> Vec<u8> {
    let (palettes, colours) = (PALETTES.len() as u16, PALETTES[0].len() as u16);
    let header = 12 + 2 * u32::from(palettes) + 12;
    let mut bytes = Vec::new();
    bytes
        .u16(1)
        .u16(colours)
        .u16(palettes)
        .u16(palettes * colours)
        .u32(header);
    bytes.u16s((0..palettes).map(|index| index * colours));
    bytes.u32(header + 4 * u32::from(palettes * colours)).u32(0).u32(0);
    for colour in PALETTES.as_flattened() {
        bytes.extend([*colour as u8, (colour >> 8) as u8, (colour >> 16) as u8, 0xFF]);
    }
    // the first is for light backgrounds, and the second for dark ones
    bytes.u32(1).u32(2);
    bytes
}

/// The usual instructions of a font without any others: they turn on drop-out control, which changes nothing here.
///
/// Without instructions, Chrome uses its automatic hinter for fonts with colors. That goes through every rule in the font to
/// find out what script each glyph is from, again for each size and palette, which took it 150 ms each time.
const SMOOTH: [u8; 7] = [0xB8, 0x01, 0xFF, 0x85, 0xB0, 0x04, 0x8D];

fn metrics_tables(
    bounds: Bounds,
    glyphs: usize,
    wide: usize,
    (simple, composite): (Size, Size),
) -> BTreeMap<[u8; 4], Vec<u8>> {
    let mut head = Vec::new();
    head.u32(0x10000)
        .u32(0x10000)
        .u32(0)
        .u32(0x5F0F_3CF5)
        .u16(0x000B)
        .u16(1000);
    head.u32(0).u32(0).u32(0).u32(0);
    for side in bounds {
        head.i16(side);
    }
    head.u16s([0, 8, 2, 1, 0]);

    let mut hhea = Vec::new();
    hhea.u32(0x10000)
        .i16(ASCENT)
        .i16(DESCENT)
        .i16(0)
        .u16(FUEL_BLOCK as u16 * ADVANCE as u16);
    hhea.i16(bounds[0])
        .i16(0)
        .i16(bounds[2])
        .u16s([1, 0, 0, 0, 0, 0, 0, 0])
        .u16(wide as u16 + 1);

    let mut maxp = Vec::new();
    maxp.u32(0x10000)
        .u16(glyphs as u16)
        .u16s([simple.points, simple.contours, composite.points, composite.contours]);
    maxp.u16s([2, 0, 0, 0, 0, 1, 0, composite.parts, composite.depth]);

    let mut os2 = Vec::new();
    os2.u16(4)
        .i16(ADVANCE)
        .u16s([400, 5, 0, 650, 600, 0, 75, 650, 600, 0, 350, 50, 320, 0]);
    os2.extend([2, 0, 0, 9, 0, 0, 0, 0, 0, 0]);
    os2.u32(3).u32(0).u32(0).u32(0);
    os2.extend(b"NONE");
    os2.u16s([0x0040, 0x20, 0xFFFF])
        .i16(ASCENT)
        .i16(DESCENT)
        .i16(0)
        .u16(ASCENT as u16)
        .u16(-DESCENT as u16);
    os2.u32(1).u32(0).u16s([550, 730, 0, 0x20, 1]);

    let mut post = Vec::new();
    post.u32(0x0003_0000)
        .u32(0)
        .i16(-100)
        .i16(50)
        .u32(1)
        .u32(0)
        .u32(0)
        .u32(0)
        .u32(0);

    BTreeMap::from([
        (*b"head", head),
        (*b"hhea", hhea),
        (*b"maxp", maxp),
        (*b"OS/2", os2),
        (*b"post", post),
        (*b"prep", SMOOTH.to_vec()),
    ])
}

pub struct Built {
    pub ttf: Vec<u8>,
    pub lookup_names: Vec<String>,
}

pub fn build(machine: &Machine) -> Built {
    let Machine {
        glyphs,
        text,
        output,
        lexer,
        ..
    } = machine;
    let machine_glyphs = glyphs.len();
    let source = FontRef::new(SOURCE).expect("the source is a font");
    let charmap = source.cmap().expect("the source has characters");
    let id_of = |character: char| charmap.map_codepoint(character).unwrap_or(GlyphId::new(0));
    let mut outlines = Outlines {
        source: source.clone(),
        data: vec![Vec::new(); machine_glyphs],
    };

    // plain characters have the outlines, and the rest use those
    let plain = text.family(Role::Plain);
    outlines.data[0] = outline(&outlines.contours(GlyphId::new(0)));
    for (character, glyph) in text.list().iter().zip(plain.iter()) {
        outlines.data[usize::from(glyph)] = outline(&outlines.contours(id_of(*character)));
    }
    let mut coloured = BTreeMap::new();
    let mut draw = |glyph: Glyph, shape: Glyph, colour: u16| {
        outlines.data[usize::from(glyph)] = outlines.same(shape);
        if colour != TEXT_COLOUR && !outlines.data[usize::from(glyph)].is_empty() {
            coloured.insert(glyph, (shape, colour));
        }
    };
    for role in Role::ALL.into_iter().filter(|&role| role != Role::Plain) {
        for (from, to) in plain.iter().zip(text.family(role).iter()) {
            draw(to, from, colour(role));
        }
    }
    for (glyph, character, role) in text.lookalikes() {
        draw(glyph, text.glyph(Role::Plain, character), colour(role));
    }
    for (from, to) in plain.iter().zip(output.characters.iter()) {
        draw(to, from, TEXT_COLOUR);
    }
    for (from, to) in plain.iter().zip(output.letters.iter()) {
        draw(to, from, RED);
    }

    // this has to show when there is nothing left to put it in its place with, so it is one glyph that is there already
    let letters = OUT_OF_FUEL.chars().enumerate().flat_map(|(index, letter)| {
        let x = i16::try_from(index * ADVANCE as usize).expect("the message is short");
        moved(outlines.contours(id_of(letter)), x, -LINE_HEIGHT)
    });
    let message = outline(&with_middles(letters.collect()));
    let shape = Glyph::try_from(outlines.data.len()).expect("there is room for one more");
    outlines.data.push(message);
    outlines.data[usize::from(lexer.out_of_fuel)] = outlines.same(shape);
    coloured.insert(lexer.out_of_fuel, (shape, RED));

    let count = outlines.data.len();
    let mut glyf = Vec::new();
    let mut loca = Vec::new();
    for data in &outlines.data {
        loca.u32(glyf.len() as u32);
        glyf.extend(data);
        glyf.resize(glyf.len().next_multiple_of(4), 0);
    }
    loca.u32(glyf.len() as u32);

    let every_bounds = (0..count as Glyph).filter_map(|glyph| outlines.bounds(glyph));
    let bounds = every_bounds.reduce(|one, other| {
        [
            one[0].min(other[0]),
            one[1].min(other[1]),
            one[2].max(other[2]),
            one[3].max(other[3]),
        ]
    });
    // only text takes space, and all of it comes first
    let wide = (0..machine_glyphs as Glyph)
        .take_while(|&glyph| !glyphs.is_mark(glyph))
        .count();
    let side = |glyph: usize| outlines.bounds(glyph as Glyph).map_or(0, |bounds| bounds[0]);
    let mut hmtx = Vec::new();
    for glyph in 0..wide {
        let cells = if glyph == usize::from(text.fuel_block) {
            FUEL_BLOCK
        } else {
            1
        };
        hmtx.u16(cells as u16 * ADVANCE as u16).i16(side(glyph));
    }
    hmtx.u16(0).i16(side(wide));
    for glyph in wide + 1..count {
        hmtx.i16(side(glyph));
    }

    let (filters, attachments) = output.attachments(&text.bases());
    let built = machine.gsub.build(b"ccmp", filters, count);
    let classes = (0..count)
        .map(|glyph| {
            (
                glyph as Glyph,
                if glyph < machine_glyphs && glyphs.is_mark(glyph as Glyph) {
                    3
                } else {
                    1
                },
            )
        })
        .collect();
    let mut characters: BTreeMap<u32, Glyph> = machine
        .characters()
        .into_iter()
        .map(|(character, glyph)| (character.into(), glyph))
        .collect();
    // pages like to turn some spaces into this
    characters.insert(0xA0, text.glyph(Role::Plain, ' '));

    let mut tables = metrics_tables(bounds.expect("some glyphs can be seen"), count, wide, outlines.most());
    tables.extend([
        (*b"GDEF", build_gdef(&classes, &built.mark_sets)),
        (*b"GPOS", build_gpos(&attachments)),
        (*b"GSUB", built.gsub),
        (*b"COLR", colour_table(&coloured)),
        (*b"CPAL", palette_table()),
        (*b"cmap", sfnt::cmap(&characters)),
        (*b"glyf", glyf),
        (*b"hmtx", hmtx),
        (*b"loca", loca),
        (*b"name", sfnt::name(&NAMES)),
    ]);
    Built {
        ttf: sfnt::font(&tables),
        lookup_names: built.lookup_names,
    }
}
