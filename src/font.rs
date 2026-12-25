//! Draws the glyphs and writes the font file. The outlines are the ones of JetBrains Mono.

use std::collections::BTreeMap;
use std::ops::Range;

use read_fonts::tables::glyf::CompositeGlyphFlags;
use read_fonts::types::GlyphId;
use read_fonts::{FontRef, TableProvider};

use crate::bytes::Put;
use crate::cells::Panic;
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

/// The glyphs that an outline is made of, and where in it they are.
fn parts(data: &[u8]) -> Vec<(Range<usize>, Glyph)> {
    let word = |at: usize| u16::from_be_bytes([data[at], data[at + 1]]);
    let mut parts = Vec::new();
    let mut at = 10;
    loop {
        let flags = CompositeGlyphFlags::from_bits_truncate(word(at));
        let has = |flag| flags.contains(flag);
        let places = if has(CompositeGlyphFlags::ARG_1_AND_2_ARE_WORDS) {
            4
        } else {
            2
        };
        let scale = if has(CompositeGlyphFlags::WE_HAVE_A_SCALE) {
            2
        } else if has(CompositeGlyphFlags::WE_HAVE_AN_X_AND_Y_SCALE) {
            4
        } else if has(CompositeGlyphFlags::WE_HAVE_A_TWO_BY_TWO) {
            8
        } else {
            0
        };
        let end = at + 4 + places + scale;
        parts.push((at..end, word(at + 2)));
        if !has(CompositeGlyphFlags::MORE_COMPONENTS) {
            return parts;
        }

        at = end;
    }
}

/// The outline of each glyph, and how much room it takes.
struct Outlines<'a> {
    source: FontRef<'a>,
    data: Vec<Vec<u8>>,
    /// Where glyphs of the source went that others are made of.
    taken: BTreeMap<u32, Glyph>,
}

impl Outlines<'_> {
    fn raw(&self, id: u32) -> Vec<u8> {
        let loca = self.source.loca(None).expect("the source has outlines");
        let glyf = self.source.glyf().expect("the source has outlines");
        let start = loca.get_raw(id as usize).expect("a glyph of the source") as usize;
        let end = loca.get_raw(id as usize + 1).expect("a glyph of the source") as usize;
        glyf.offset_data().as_bytes()[start..end].to_vec()
    }

    /// Copies an outline without its hints, which are for the glyph numbers and tables of the source.
    fn copy(&mut self, id: u32) -> Vec<u8> {
        let raw = self.raw(id);
        if raw.is_empty() {
            return raw;
        }

        let word = |at: usize| u16::from_be_bytes([raw[at], raw[at + 1]]);
        let contours = word(0) as i16;
        if contours >= 0 {
            let hints = 10 + 2 * contours as usize;
            let after = hints + 2 + usize::from(word(hints));
            return [&raw[..hints], &[0, 0], &raw[after..]].concat();
        }

        let mut bytes = raw[..10].to_vec();
        for (range, part) in parts(&raw) {
            let flags = CompositeGlyphFlags::from_bits_truncate(word(range.start));
            bytes
                .u16((flags - CompositeGlyphFlags::WE_HAVE_INSTRUCTIONS).bits())
                .u16(self.take(u32::from(part)));
            bytes.extend(&raw[range.start + 4..range.end]);
        }
        bytes
    }

    /// Adds a glyph of the source that others are made of.
    fn take(&mut self, id: u32) -> Glyph {
        if let Some(&glyph) = self.taken.get(&id) {
            return glyph;
        }

        let bytes = self.copy(id);
        let glyph = Glyph::try_from(self.data.len()).expect("there is room for parts of glyphs");
        self.data.push(bytes);
        self.taken.insert(id, glyph);
        glyph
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

        let mut size = Size::default();
        for (_, part) in parts(data) {
            let inside = self.size(part);
            size.points += inside.points;
            size.contours += inside.contours;
            size.parts += 1;
            size.depth = size.depth.max(inside.depth + 1);
        }
        size
    }

    /// The biggest glyphs with an outline of their own, and the biggest ones made of others. These have to be right: Windows
    /// draws nothing at all with a font that asks for too much room.
    fn most(&self) -> (Size, Size) {
        let sizes = (0..self.data.len() as Glyph).map(|glyph| self.size(glyph));
        let (simple, composite): (Vec<Size>, Vec<Size>) = sizes.partition(|size| size.parts == 0);
        let most = |sizes: Vec<Size>| sizes.into_iter().fold(Size::default(), Size::most);
        (most(simple), most(composite))
    }

    /// An outline made of others, each moved to its place.
    fn row(&self, parts: &[(Glyph, i16, i16)]) -> Vec<u8> {
        let parts: Vec<_> = parts
            .iter()
            .filter_map(|part| Some((*part, self.bounds(part.0)?)))
            .collect();
        if parts.is_empty() {
            return Vec::new();
        }

        let mut bytes = Vec::new();
        bytes.i16(-1);
        let places = parts
            .iter()
            .map(|((_, x, y), bounds)| [bounds[0] + x, bounds[1] + y, bounds[2] + x, bounds[3] + y]);
        let around = places.reduce(|one, other| {
            [
                one[0].min(other[0]),
                one[1].min(other[1]),
                one[2].max(other[2]),
                one[3].max(other[3]),
            ]
        });
        for side in around.expect("there are parts") {
            bytes.i16(side);
        }
        let flags = CompositeGlyphFlags::ARG_1_AND_2_ARE_WORDS | CompositeGlyphFlags::ARGS_ARE_XY_VALUES;
        for (index, ((glyph, x, y), _)) in parts.iter().enumerate() {
            let is_last = index + 1 == parts.len();
            let more = if is_last {
                CompositeGlyphFlags::empty()
            } else {
                CompositeGlyphFlags::MORE_COMPONENTS
            };
            bytes.u16((flags | more).bits()).u16(*glyph).i16(*x).i16(*y);
        }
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
    let id_of = |character: char| charmap.map_codepoint(character).unwrap_or(GlyphId::new(0)).to_u32();
    let mut outlines = Outlines {
        source: source.clone(),
        data: vec![Vec::new(); machine_glyphs],
        taken: BTreeMap::new(),
    };

    // plain characters have the outlines, and the rest are made of those
    let plain = text.family(Role::Plain);
    outlines.data[0] = outlines.copy(0);
    for (character, glyph) in text.list().iter().zip(plain.iter()) {
        outlines.data[usize::from(glyph)] = outlines.copy(id_of(*character));
    }
    let mut coloured = BTreeMap::new();
    let mut draw = |glyph: Glyph, parts: &[(Glyph, i16, i16)], colour: u16| {
        outlines.data[usize::from(glyph)] = outlines.row(parts);
        if colour == TEXT_COLOUR || outlines.data[usize::from(glyph)].is_empty() {
            return;
        }

        let shape = if let [(plain, 0, 0)] = parts {
            *plain
        } else {
            outlines.data.push(outlines.data[usize::from(glyph)].clone());
            (outlines.data.len() - 1) as Glyph
        };
        coloured.insert(glyph, (shape, colour));
    };
    for role in Role::ALL.into_iter().filter(|&role| role != Role::Plain) {
        for (from, to) in plain.iter().zip(text.family(role).iter()) {
            draw(to, &[(from, 0, 0)], colour(role));
        }
    }
    for (glyph, character, role) in text.lookalikes() {
        draw(glyph, &[(text.glyph(Role::Plain, character), 0, 0)], colour(role));
    }
    for (from, to) in plain.iter().zip(output.characters.iter()) {
        draw(to, &[(from, 0, 0)], TEXT_COLOUR);
    }
    let row = |message: &str, y: i16| -> Vec<(Glyph, i16, i16)> {
        let letters = message.chars().enumerate();
        let place = |index: usize| i16::try_from(index * ADVANCE as usize).expect("messages are up to 54 characters");
        letters
            .map(|(index, letter)| (text.glyph(Role::Plain, letter), place(index), y))
            .collect()
    };
    for ((_, message), glyph) in Panic::ALL.iter().zip(output.messages.iter()) {
        draw(glyph, &row(message, 0), RED);
    }
    // this has to show when there is nothing left to put it in its place with
    draw(lexer.out_of_fuel, &row(OUT_OF_FUEL, -LINE_HEIGHT), RED);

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
