//! Hands out glyph ids, and remembers what each one is for.

use std::ops::Range;

use crate::set::{Glyph, Set};

/// Lookups do not see these in HarfBuzz 14, which is in Firefox: its cache of what a lookup covers says no to them before
/// anything is in it.
const UNSEEN: Range<usize> = 32512..32768;

/// A run of glyphs that each stand for a number, or for one thing in a list.
#[derive(Clone, Copy, Debug)]
pub struct Family {
    first: Glyph,
    len: usize,
}

impl Family {
    pub fn at(self, index: usize) -> Glyph {
        assert!(index < self.len, "{index} is past the end of a family of {}", self.len);
        self.first + index as Glyph
    }

    pub fn len(self) -> usize {
        self.len
    }

    pub fn iter(self) -> impl Iterator<Item = Glyph> + Clone {
        (0..self.len).map(move |index| self.at(index))
    }

    pub fn range(self, range: Range<usize>) -> Set {
        assert!(!range.is_empty(), "no glyphs in {range:?}");
        Set::from(self.at(range.start)..=self.at(range.end - 1))
    }

    /// Some of the glyphs, as a family of their own.
    pub fn part(self, range: Range<usize>) -> Family {
        assert!(
            range.end <= self.len,
            "{range:?} is past the end of a family of {}",
            self.len
        );
        Family {
            first: self.at(range.start),
            len: range.len(),
        }
    }

    /// How far this family's glyphs are from the ones of another.
    pub fn distance_to(self, other: Family) -> i32 {
        i32::from(other.first) - i32::from(self.first)
    }
}

impl From<Family> for Set {
    fn from(family: Family) -> Self {
        family.range(0..family.len)
    }
}

impl From<&Family> for Set {
    fn from(family: &Family) -> Self {
        Self::from(*family)
    }
}

#[derive(Default)]
pub struct Glyphs {
    names: Vec<String>,
    is_mark: Vec<bool>,
}

impl Glyphs {
    fn add(&mut self, name: String, is_mark: bool) -> Glyph {
        let id = Glyph::try_from(self.names.len()).expect("a font has at most 65,535 glyphs");
        self.names.push(name);
        self.is_mark.push(is_mark);
        id
    }

    /// A glyph of the program's own text.
    pub fn base(&mut self, name: impl Into<String>) -> Glyph {
        self.skip_unseen(1);
        self.add(name.into(), false)
    }

    /// A glyph of the machine, which lookups can filter by.
    pub fn mark(&mut self, name: impl Into<String>) -> Glyph {
        self.skip_unseen(1);
        self.add(name.into(), true)
    }

    pub fn marks(&mut self, name: &str, len: usize) -> Family {
        self.skip_unseen(len);
        let first = self.mark(format!("{name}.0"));
        for index in 1..len {
            self.mark(format!("{name}.{index}"));
        }
        Family { first, len }
    }

    pub fn bases(&mut self, name: &str, len: usize) -> Family {
        self.skip_unseen(len);
        let first = self.base(format!("{name}.0"));
        for index in 1..len {
            self.base(format!("{name}.{index}"));
        }
        Family { first, len }
    }

    /// Leaves glyphs out if the next few would otherwise be ones that lookups do not see.
    fn skip_unseen(&mut self, len: usize) {
        let next = self.names.len();
        if next + len <= UNSEEN.start || next >= UNSEEN.end {
            return;
        }

        while self.names.len() < UNSEEN.end {
            self.add("unused".into(), true);
        }
    }

    /// Leaves glyphs out until the one after the next few is at the start of a block of 64.
    ///
    /// HarfBuzz first compares a few bits of a glyph's number to see if a lookup could want it. Blocks that are 64 blocks
    /// apart look the same to it, and everything in a block that nothing wants is skipped at next to no cost.
    pub fn skip_to_block(&mut self, block: usize, after: usize) {
        while (self.names.len() + after) % (64 * 64) != block * 64 {
            self.mark("unused");
        }
    }

    pub fn len(&self) -> usize {
        self.names.len()
    }

    #[cfg(test)]
    pub fn name(&self, glyph: Glyph) -> &str {
        &self.names[usize::from(glyph)]
    }

    pub fn is_mark(&self, glyph: Glyph) -> bool {
        self.is_mark[usize::from(glyph)]
    }
}
