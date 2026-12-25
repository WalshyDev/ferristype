//! Sets of glyphs, kept as sorted ranges.

use std::ops::RangeInclusive;
use std::rc::Rc;

use crate::glyphs::Family;

pub type Glyph = u16;

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Set(Rc<Vec<(Glyph, Glyph)>>);

impl Set {
    fn from_ranges(mut ranges: Vec<(Glyph, Glyph)>) -> Self {
        ranges.sort_unstable();
        let mut merged: Vec<(Glyph, Glyph)> = Vec::with_capacity(ranges.len());

        for (first, last) in ranges {
            match merged.last_mut() {
                Some(previous) if u32::from(first) <= u32::from(previous.1) + 1 => previous.1 = previous.1.max(last),
                _ => merged.push((first, last)),
            }
        }

        Self(Rc::new(merged))
    }

    pub fn ranges(&self) -> &[(Glyph, Glyph)] {
        &self.0
    }

    pub fn iter(&self) -> impl Iterator<Item = Glyph> + '_ {
        self.0.iter().flat_map(|&(first, last)| first..=last)
    }

    pub fn len(&self) -> usize {
        self.0.iter().map(|&(first, last)| usize::from(last - first) + 1).sum()
    }

    pub fn contains(&self, glyph: Glyph) -> bool {
        self.0.iter().any(|&(first, last)| (first..=last).contains(&glyph))
    }

    pub fn minus(&self, other: &Set) -> Self {
        self.iter().filter(|&glyph| !other.contains(glyph)).collect()
    }

    /// Everything in any of these sets.
    pub fn all<'a>(sets: impl IntoIterator<Item = &'a Set>) -> Self {
        Self::from_ranges(sets.into_iter().flat_map(|set| set.0.iter().copied()).collect())
    }
}

impl From<Glyph> for Set {
    fn from(glyph: Glyph) -> Self {
        Self::from_ranges(vec![(glyph, glyph)])
    }
}

impl From<&Set> for Set {
    fn from(set: &Set) -> Self {
        set.clone()
    }
}

impl From<&&Family> for Set {
    fn from(family: &&Family) -> Self {
        Self::from(**family)
    }
}

impl From<&&Set> for Set {
    fn from(set: &&Set) -> Self {
        (*set).clone()
    }
}

impl From<&Glyph> for Set {
    fn from(glyph: &Glyph) -> Self {
        Self::from(*glyph)
    }
}

impl From<&RangeInclusive<Glyph>> for Set {
    fn from(range: &RangeInclusive<Glyph>) -> Self {
        Self::from(range.clone())
    }
}

impl From<RangeInclusive<Glyph>> for Set {
    fn from(range: RangeInclusive<Glyph>) -> Self {
        Self::from_ranges(vec![(*range.start(), *range.end())])
    }
}

impl From<&[Glyph]> for Set {
    fn from(glyphs: &[Glyph]) -> Self {
        glyphs.iter().copied().collect()
    }
}

impl From<&Vec<Glyph>> for Set {
    fn from(glyphs: &Vec<Glyph>) -> Self {
        glyphs.iter().copied().collect()
    }
}

impl FromIterator<Glyph> for Set {
    fn from_iter<I: IntoIterator<Item = Glyph>>(glyphs: I) -> Self {
        Self::from_ranges(glyphs.into_iter().map(|glyph| (glyph, glyph)).collect())
    }
}

/// A set out of anything that can be one: `set![glyph, other_set, 5..=9]`.
#[macro_export]
macro_rules! set {
    ($($part:expr),* $(,)?) => {
        $crate::set::Set::all(&[$($crate::set::Set::from(&$part)),*])
    };
}
