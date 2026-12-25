//! Fonts for tests, where text can be made of any glyph of the machine.

use std::collections::BTreeMap;

use shaper::{Budget, Font};

use crate::bytes::Put;
use crate::cells::{SPECIALS, TOP_ZERO, Value};
use crate::glyphs::Glyphs;
use crate::otl::{Gsub, build_gdef};
use crate::set::Glyph;
use crate::sfnt;

/// The characters from here on are the glyphs in order.
const FIRST: u32 = 0x10_0000;

pub struct Bench {
    font: Font,
    names: Vec<String>,
    pub lookup_names: Vec<String>,
}

impl Bench {
    pub fn new(glyphs: &Glyphs, gsub: &Gsub) -> Self {
        Self::with_text(glyphs, gsub, &[])
    }

    /// Also has some characters of its own.
    pub fn with_text(glyphs: &Glyphs, gsub: &Gsub, text: &[(char, Glyph)]) -> Self {
        let count = glyphs.len();
        let built = gsub.build(b"ccmp", Vec::new(), count);
        let stats = &built.stats;
        println!(
            "{count} glyphs, {} lookups, {} subtables, {} filters, {} header bytes, {} KiB",
            stats.lookups,
            stats.subtables,
            stats.filters,
            stats.header_bytes,
            built.gsub.len() / 1024
        );

        if std::env::var("LOOKUPS").is_ok() {
            let mut by_kind: BTreeMap<String, usize> = BTreeMap::new();
            for name in &built.lookup_names {
                *by_kind
                    .entry(name.chars().filter(|character| !character.is_ascii_digit()).collect())
                    .or_default() += 1;
            }
            let mut rows: Vec<_> = by_kind.into_iter().collect();
            rows.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
            println!("{:?}", &rows[..60.min(rows.len())]);
        }

        let mut head = Vec::new();
        head.u32(0x10000)
            .u32(0)
            .u32(0)
            .u32(0x5F0F_3CF5)
            .u16(0)
            .u16(1000)
            .u32(0)
            .u32(0)
            .u32(0)
            .u32(0);
        head.u16s([0, 0, 0, 0, 0, 8, 2, 0, 0]);
        let mut hhea = Vec::new();
        hhea.u32(0x10000).u16s([800, 0, 0, 600]).u16s([0; 11]).u16(1);
        let mut maxp = Vec::new();
        maxp.u32(0x5000).u16(count as u16);
        let mut hmtx = Vec::new();
        hmtx.u16(600).u16s(std::iter::repeat_n(0, count));

        let classes = (0..count as Glyph)
            .map(|glyph| (glyph, if glyphs.is_mark(glyph) { 3 } else { 1 }))
            .collect();
        let machine = (0..count as u32).map(|glyph| (FIRST + glyph, glyph as Glyph));
        let characters = machine
            .chain(text.iter().map(|&(character, glyph)| (character.into(), glyph)))
            .collect();
        let tables = BTreeMap::from([
            (*b"GDEF", build_gdef(&classes, &built.mark_sets)),
            (*b"GSUB", built.gsub),
            (*b"cmap", sfnt::cmap(&characters)),
            (*b"head", head),
            (*b"hhea", hhea),
            (*b"hmtx", hmtx),
            (*b"maxp", maxp),
        ]);

        Self {
            font: Font::new(&sfnt::font(&tables)),
            names: (0..count as Glyph).map(|glyph| glyphs.name(glyph).to_owned()).collect(),
            lookup_names: built.lookup_names,
        }
    }

    pub fn run(&self, line: &[Glyph]) -> (Vec<Glyph>, i32) {
        let text: String = line
            .iter()
            .map(|&glyph| char::from_u32(FIRST + u32::from(glyph)).expect("private"))
            .collect();
        self.run_text(&text)
    }

    pub fn run_text(&self, text: &str) -> (Vec<Glyph>, i32) {
        let shaped = self.font.shape(text, Budget::Unlimited);
        (
            shaped.glyphs.iter().map(|glyph| glyph.id as Glyph).collect(),
            shaped.operations,
        )
    }

    /// Prints where the last line's operations went, by lookup.
    pub fn profile(&self) {
        let mut by_name: BTreeMap<&str, (i32, i32)> = BTreeMap::new();
        for cost in shaper::costs() {
            let entry = by_name
                .entry(self.lookup_names.get(cost.lookup).map_or("positioning", String::as_str))
                .or_default();
            *entry = (entry.0 + cost.operations, entry.1 + cost.calls);
        }
        let mut rows: Vec<_> = by_name.into_iter().collect();
        rows.sort_by_key(|(_, (operations, _))| -operations);
        for (name, (operations, calls)) in rows.into_iter().take(80) {
            println!("{operations:>8} in {calls:>5} calls of {name}");
        }
    }

    pub fn show(&self, line: &[Glyph]) -> String {
        line.iter()
            .map(|&glyph| format!("[{}]", self.names[usize::from(glyph)]))
            .collect()
    }
}

/// What a value is, without where it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shown {
    Number(i64),
    Special(usize),
}

impl Value {
    pub fn encode(&self, shown: Shown) -> Vec<Glyph> {
        match shown {
            Shown::Special(special) => vec![self.special(special)],
            Shown::Number(number @ 0..1000) => vec![self.small.at(number as usize)],
            Shown::Number(number) => {
                let group = |size: i64| (number.div_euclid(size) % 1000 + 1000) as usize % 1000;
                vec![
                    self.top
                        .at((TOP_ZERO as i64 + number.div_euclid(1_000_000_000)) as usize),
                    self.groups[2].at(group(1_000_000)),
                    self.groups[1].at(group(1000)),
                    self.groups[0].at(group(1)),
                ]
            }
        }
    }

    pub fn decode(&self, glyphs: &[Glyph]) -> Option<Shown> {
        let index = |family: crate::glyphs::Family, glyph: Glyph| family.iter().position(|other| other == glyph);
        match glyphs {
            [small] => match index(self.small, *small)? {
                number @ 0..1000 => Some(Shown::Number(number as i64)),
                special => special
                    .checked_sub(self.specials)
                    .filter(|special| *special < SPECIALS)
                    .map(Shown::Special),
            },
            [top, upper, middle, low] => {
                let mut number = index(self.top, *top)? as i64 - TOP_ZERO as i64;
                for (family, glyph) in [(self.groups[2], upper), (self.groups[1], middle), (self.groups[0], low)] {
                    number = number * 1000 + index(family, *glyph).filter(|group| *group < 1000)? as i64;
                }
                (!(0..1000).contains(&number)).then_some(Shown::Number(number))
            }
            _ => None,
        }
    }
}

/// Random numbers that are the same every time.
pub struct Random(pub u64);

impl Random {
    pub fn below(&mut self, limit: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) % limit
    }

    /// Numbers of every size, with more of the ones where something special happens.
    pub fn number(&mut self) -> i32 {
        const EDGES: [i32; 16] = [
            0,
            1,
            -1,
            2,
            10,
            99,
            100,
            999,
            1000,
            1001,
            -999,
            -1000,
            46340,
            i32::MAX,
            i32::MIN,
            i32::MIN + 1,
        ];
        let number = match self.below(5) {
            0 => return EDGES[self.below(16) as usize],
            1 => self.below(1000) as i32,
            2 => self.below(100_000) as i32,
            3 => (self.below(4000) * 1_000_000 + self.below(3)) as i64 as i32,
            _ => self.below(1 << 32) as u32 as i32,
        };
        if self.below(3) == 0 {
            number.wrapping_neg()
        } else {
            number
        }
    }
}
