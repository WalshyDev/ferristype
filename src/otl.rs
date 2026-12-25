//! Writes the OpenType layout tables (GSUB, GPOS, GDEF) from a small in-memory model of lookups.

use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, HashMap};
use std::hash::{Hash, Hasher};

use crate::bytes::{Put, Table, TooFar};
use crate::set;
use crate::set::{Glyph, Set};

/// The index of a lookup in its [`Gsub`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Lookup(usize);

/// A sequence of glyphs to find, and the lookups to run where it matches.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Rule {
    /// Glyphs before the match, nearest first.
    back: Vec<Set>,
    input: Vec<Set>,
    ahead: Vec<Set>,
    actions: Vec<(usize, Lookup)>,
    consumes: bool,
}

impl Rule {
    pub fn new(input: impl IntoIterator<Item = Set>) -> Self {
        Self {
            input: input.into_iter().collect(),
            ..Self::default()
        }
    }

    pub fn back(mut self, back: impl IntoIterator<Item = Set>) -> Self {
        self.back.extend(back);
        self
    }

    pub fn ahead(mut self, ahead: impl IntoIterator<Item = Set>) -> Self {
        self.ahead.extend(ahead);
        self
    }

    /// Runs a lookup at a position of the input, after the ones that are there already.
    pub fn run(mut self, position: usize, lookup: Lookup) -> Self {
        assert!(position < self.input.len(), "no position {position} in the input");
        self.actions.push((position, lookup));
        self
    }

    pub fn run_all(self, position: usize, lookups: impl IntoIterator<Item = Lookup>) -> Self {
        lookups
            .into_iter()
            .fold(self, |rule, lookup| rule.run(position, lookup))
    }

    /// Goes on after the last glyph of the input, instead of after the last one that a lookup runs at.
    pub fn consume(mut self) -> Self {
        self.consumes = true;
        self
    }

    /// Matches glyphs after the last one that changes as lookahead. The result is the same, but HarfBuzz moves to the end
    /// of the input after a match, and pays for every glyph on the way.
    fn trimmed(&self) -> Self {
        if self.consumes {
            return self.clone();
        }

        let used = self
            .actions
            .iter()
            .map(|&(position, _)| position + 1)
            .max()
            .unwrap_or(1);
        let mut rule = self.clone();
        let rest = rule.input.split_off(used);
        rule.ahead.splice(0..0, rest);
        rule
    }

    fn sequence(&self) -> impl Iterator<Item = &Set> {
        self.input.iter().chain(&self.back).chain(&self.ahead)
    }
}

/// A rule that matches these sets in a row.
#[macro_export]
macro_rules! rule {
    ($($part:expr),+ $(,)?) => {
        $crate::otl::Rule::new([$($crate::set::Set::from(&$part)),+])
    };
}

/// What some glyphs turn into, if the glyph after them is in the set. Without one, they always do.
pub type BackwardStep = (Option<Set>, BTreeMap<Glyph, Glyph>);

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Kind {
    Declared,
    /// Each glyph turns into any number of others.
    Replace(BTreeMap<Glyph, Vec<Glyph>>),
    /// Every glyph in each range moves by the same distance.
    Shift(Vec<(Set, i32)>),
    /// The first rule that matches runs.
    Rules(Vec<Rule>),
    /// Glyphs that change when they are right before one of a set, from the end of the line backwards.
    Backwards(Vec<BackwardStep>),
}

#[derive(Clone, Debug)]
struct Definition {
    name: String,
    kind: Kind,
    /// When set, the lookup sees only these marks and skips everything else.
    filter: Option<Set>,
}

const IGNORE_BASES: u16 = 0x0002;
const USE_MARK_FILTERING_SET: u16 = 0x0010;
/// Class-based rules are quick to reject, but past this many for each original rule separate subtables are quicker.
const MAX_CLASS_EXPANSION: usize = 8;
/// Before a lookup runs for the first time, the HarfBuzz in Chrome 159 goes through a subtable's list of classes for each of
/// its rules, and does that again for each palette and size on a page. That took 200 ms before the ones where it is more than
/// this many steps left out a class, because it does not look for class 0.
const MAX_SCAN: usize = 300_000;
const EXTENSION: u16 = 7;
/// HarfBuzz runs 64 lookups inside of each other, and leaves out the ones that would be further in. This leaves room for
/// the ones that run themselves.
const MAX_DEPTH: usize = 60;

#[derive(Default)]
pub struct Gsub {
    lookups: Vec<Definition>,
    by_hash: HashMap<u64, Vec<Lookup>>,
    /// The lookups that run on every line, in order. One can be in here many times.
    top: Vec<Lookup>,
    /// A glyph that searches stop at, and what is past it.
    wall: Option<(Glyph, Set)>,
}

impl Gsub {
    /// Adds a lookup, or finds the one that does the same.
    fn add(&mut self, name: impl Into<String>, kind: Kind, filter: Option<Set>) -> Lookup {
        let next = Lookup(self.lookups.len());
        if !matches!(kind, Kind::Declared) {
            let mut hasher = DefaultHasher::new();
            (&kind, &filter).hash(&mut hasher);
            let same_hash = self.by_hash.entry(hasher.finish()).or_default();
            let same = same_hash.iter().find(|lookup| {
                let other = &self.lookups[lookup.0];
                other.kind == kind && other.filter == filter
            });
            if let Some(&same) = same {
                return same;
            }

            same_hash.push(next);
        }

        self.lookups.push(Definition {
            name: name.into(),
            kind,
            filter,
        });
        next
    }

    pub fn replace<To: AsRef<[Glyph]>>(
        &mut self,
        name: impl Into<String>,
        entries: impl IntoIterator<Item = (Glyph, To)>,
    ) -> Lookup {
        let entries = entries
            .into_iter()
            .map(|(from, to)| (from, to.as_ref().to_vec()))
            .collect();
        self.add(name, Kind::Replace(entries), None)
    }

    pub fn shift(&mut self, name: impl Into<String>, shifts: Vec<(Set, i32)>) -> Lookup {
        self.add(name, Kind::Shift(shifts), None)
    }

    /// Without a filter, a lookup sees every glyph.
    pub fn rules(&mut self, name: impl Into<String>, filter: Option<Set>, rules: Vec<Rule>) -> Lookup {
        let name = name.into();
        assert!(!rules.is_empty(), "{name} has no rules");
        self.add(name, Kind::Rules(rules), filter)
    }

    pub fn backwards(&mut self, name: impl Into<String>, filter: Option<Set>, steps: Vec<BackwardStep>) -> Lookup {
        self.add(name, Kind::Backwards(steps), filter)
    }

    /// Adds a lookup to be filled in later, so that lookups can call each other.
    pub fn declare(&mut self, name: impl Into<String>) -> Lookup {
        self.add(name, Kind::Declared, None)
    }

    /// Fills in a declared lookup as one that replaces glyphs.
    pub fn define_replace<To: AsRef<[Glyph]>>(
        &mut self,
        lookup: Lookup,
        entries: impl IntoIterator<Item = (Glyph, To)>,
    ) {
        let entries = entries
            .into_iter()
            .map(|(from, to)| (from, to.as_ref().to_vec()))
            .collect();
        self.lookups[lookup.0].kind = Kind::Replace(entries);
    }

    /// Fills in a declared lookup as one that moves glyphs.
    pub fn define_shift(&mut self, lookup: Lookup, set: Set, distance: i32) {
        self.lookups[lookup.0].kind = Kind::Shift(vec![(set, distance)]);
    }

    pub fn define(&mut self, lookup: Lookup, filter: Option<Set>, rules: Vec<Rule>) {
        let definition = &mut self.lookups[lookup.0];
        assert!(
            matches!(definition.kind, Kind::Declared),
            "{} is already defined",
            definition.name
        );

        definition.kind = Kind::Rules(rules);
        definition.filter = filter;
    }

    /// Leaves out everything past some passes, or from one that is given, and says which is the last one.
    #[cfg(test)]
    pub fn keep_passes(&mut self, count: usize, before: Lookup) {
        let first = self.top.iter().position(|&lookup| lookup == before);
        self.top.truncate(count.min(first.unwrap_or(usize::MAX)));
        println!(
            "{} passes, up to {}",
            self.top.len(),
            self.lookups[self.top[self.top.len() - 1].0].name
        );
    }

    /// Lets every filter see a glyph, unless it looks for something past that.
    ///
    /// When more than four rules start with the same glyph, HarfBuzz always looks for the next two glyphs, even if one is
    /// enough. Without a wall after the last one it would go to the end of the line, and pay for every glyph on the way.
    pub fn build_wall(&mut self, wall: Glyph, past: Set) {
        self.wall = Some((wall, past));
    }

    fn seen_through(&self, filter: &Set) -> Set {
        match &self.wall {
            Some((wall, past)) if filter.minus(past).len() == filter.len() => set![*filter, *wall],
            _ => filter.clone(),
        }
    }

    /// Runs a lookup across the whole line, after everything that already does.
    pub fn pass(&mut self, lookup: Lookup) {
        self.top.push(lookup);
    }
}

#[cfg(test)]
pub struct Stats {
    pub lookups: usize,
    pub subtables: usize,
    pub filters: usize,
    /// How much of the 64 KiB that lookup headers must fit in is used.
    pub header_bytes: usize,
}

pub struct Built {
    pub gsub: Vec<u8>,
    pub mark_sets: Vec<Set>,
    pub lookup_names: Vec<String>,
    #[cfg(test)]
    pub stats: Stats,
}

pub fn coverage(set: &Set) -> Vec<u8> {
    let mut bytes = Vec::new();

    if set.ranges().len() * 3 < set.len() {
        bytes.u16(2).u16(set.ranges().len() as u16);
        let mut index = 0;
        for &(first, last) in set.ranges() {
            bytes.u16(first).u16(last).u16(index);
            index += last - first + 1;
        }
    } else {
        bytes.u16(1).u16(set.len() as u16).u16s(set.iter());
    }

    bytes
}

fn class_ranges(classes: &BTreeMap<Glyph, u16>) -> Vec<(Glyph, Glyph, u16)> {
    let mut ranges: Vec<(Glyph, Glyph, u16)> = Vec::new();
    for (&glyph, &class) in classes {
        match ranges.last_mut() {
            Some((_, last, value)) if *last + 1 == glyph && *value == class => *last = glyph,
            _ => ranges.push((glyph, glyph, class)),
        }
    }
    ranges
}

/// How many glyphs are between the first and the last one.
fn class_span(classes: &BTreeMap<Glyph, u16>) -> usize {
    match (classes.keys().next(), classes.keys().next_back()) {
        (Some(first), Some(last)) => usize::from(last - first) + 1,
        _ => 0,
    }
}

/// How many entries [`class_def`] writes.
fn class_def_len(classes: &BTreeMap<Glyph, u16>) -> usize {
    let (span, ranges) = (class_span(classes), class_ranges(classes).len());
    if span < ranges * 3 { span } else { ranges }
}

pub fn class_def(classes: &BTreeMap<Glyph, u16>) -> Vec<u8> {
    let ranges = class_ranges(classes);
    let first = classes.keys().next().copied().unwrap_or(0);
    let span = class_span(classes);
    let mut bytes = Vec::new();
    if span < ranges.len() * 3 {
        bytes.u16(1).u16(first).u16(span as u16);
        bytes.u16s((first..first + span as u16).map(|glyph| classes.get(&glyph).copied().unwrap_or(0)));
    } else {
        bytes.u16(2).u16(ranges.len() as u16);
        for (first, last, class) in ranges {
            bytes.u16(first).u16(last).u16(class);
        }
    }

    bytes
}

struct Encoded {
    kind: u16,
    subtables: Vec<Vec<u8>>,
}

/// What encoding a lookup needs to know about the rest of the font.
struct Font {
    index_of: HashMap<Lookup, u16>,
    glyphs: usize,
    /// Everything that the lookups with some rules can see, if they all have a filter.
    visible: HashMap<Vec<Rule>, Set>,
}

fn put_actions(bytes: &mut Vec<u8>, rule: &Rule, font: &Font) {
    for (position, lookup) in &rule.actions {
        bytes.u16(*position as u16).u16(font.index_of[lookup]);
    }
}

fn encode_replace(entries: &BTreeMap<Glyph, Vec<Glyph>>) -> Encoded {
    let is_single = entries.values().all(|to| to.len() == 1);
    let mut subtables = Vec::new();

    // offsets limit how much fits in one subtable
    let mut parts: Vec<Vec<(&Glyph, &Vec<Glyph>)>> = vec![Vec::new()];
    let mut size = 0;
    for entry in entries {
        // the coverage, the offset, and the sequence itself
        size += if is_single { 0 } else { 8 + 2 * entry.1.len() };
        if size > 60_000 {
            parts.push(Vec::new());
            size = 0;
        }
        parts.last_mut().expect("there is always a part").push(entry);
    }
    for part in parts {
        let mut table = Table::default();
        table.bytes.u16(if is_single { 2 } else { 1 });
        table
            .offset_last(coverage(&part.iter().map(|(from, _)| **from).collect()))
            .bytes
            .u16(part.len() as u16);
        for (_, to) in part {
            if is_single {
                table.bytes.u16(to[0]);
            } else {
                let mut sequence = Vec::new();
                sequence.u16(to.len() as u16).u16s(to.iter().copied());
                table.offset(sequence);
            }
        }
        subtables.push(table.finish().expect("replacements are in small enough parts"));
    }

    Encoded {
        kind: if is_single { 1 } else { 2 },
        subtables,
    }
}

fn encode_shift(shifts: &[(Set, i32)]) -> Encoded {
    let subtables = shifts
        .iter()
        .map(|(set, distance)| {
            let mut table = Table::default();
            table.bytes.u16(1);
            table.offset(coverage(set)).bytes.u16(*distance as u16);
            table.finish().expect("one offset always fits")
        })
        .collect();

    Encoded { kind: 1, subtables }
}

fn encode_backwards(steps: &[BackwardStep]) -> Encoded {
    let subtables = steps
        .iter()
        .map(|(ahead, entries)| {
            let mut table = Table::default();
            table.bytes.u16(1);
            table.offset(coverage(&entries.keys().copied().collect())).bytes.u16(0);
            table.bytes.u16(u16::from(ahead.is_some()));
            if let Some(ahead) = ahead {
                table.offset(coverage(ahead));
            }
            table.bytes.u16(entries.len() as u16).u16s(entries.values().copied());
            table.finish().expect("one step fits in a subtable")
        })
        .collect();

    Encoded { kind: 8, subtables }
}

fn single_rule_subtable(rule: &Rule, is_chained: bool, font: &Font) -> Vec<u8> {
    let mut table = Table::default();
    table.bytes.u16(3);

    if is_chained {
        for sets in [&rule.back, &rule.input, &rule.ahead] {
            table.bytes.u16(sets.len() as u16);
            for set in sets {
                table.offset(coverage(set));
            }
        }
        table.bytes.u16(rule.actions.len() as u16);
    } else {
        table.bytes.u16(rule.input.len() as u16).u16(rule.actions.len() as u16);
        for set in &rule.input {
            table.offset(coverage(set));
        }
    }
    put_actions(&mut table.bytes, rule, font);

    table.finish().expect("one rule fits in a subtable")
}

/// Overlapping sets, split into classes that do not overlap.
struct Classes<'a> {
    classes: BTreeMap<Glyph, u16>,
    count: u16,
    of: HashMap<&'a Set, Vec<u16>>,
}

impl<'a> Classes<'a> {
    fn new(sets: impl Iterator<Item = &'a Set>) -> Self {
        let mut set_ids: HashMap<&Set, usize> = HashMap::new();
        let mut in_order = Vec::new();
        for set in sets {
            let next = set_ids.len();
            set_ids.entry(set).or_insert_with(|| {
                in_order.push(set);
                next
            });
        }
        let mut signatures: BTreeMap<Glyph, Vec<usize>> = BTreeMap::new();
        for (set, &id) in &set_ids {
            for glyph in set.iter() {
                signatures.entry(glyph).or_default().push(id);
            }
        }

        let mut class_ids: HashMap<Vec<usize>, u16> = HashMap::new();
        let mut classes = BTreeMap::new();
        let mut classes_of: Vec<Vec<u16>> = vec![Vec::new(); set_ids.len()];
        // classes get their numbers in the order that rules use them, so that tables that do the same with other glyphs have
        // the same bytes, which compresses to nothing
        for glyph in in_order.into_iter().flat_map(Set::iter) {
            let Some(mut signature) = signatures.remove(&glyph) else {
                continue;
            };
            signature.sort_unstable();
            let next = class_ids.len() as u16 + 1;
            let class = *class_ids.entry(signature).or_insert_with_key(|signature| {
                for &id in signature {
                    classes_of[id].push(next);
                }
                next
            });
            classes.insert(glyph, class);
        }

        let of = set_ids
            .into_iter()
            .map(|(set, id)| (set, std::mem::take(&mut classes_of[id])))
            .collect();
        Self {
            classes,
            count: class_ids.len() as u16,
            of,
        }
    }

    /// Moves the biggest class that no rule starts with to class 0, which is for everything that is not in the list. The
    /// other glyphs that can be there get a class that no rule has.
    fn leave_one_out(&mut self, rules: &[Rule], visible: &Set) {
        let mut sizes: BTreeMap<u16, usize> = BTreeMap::new();
        for &class in self.classes.values() {
            *sizes.entry(class).or_default() += 1;
        }
        for rule in rules {
            for class in self.of(&rule.input[0]) {
                sizes.remove(class);
            }
        }
        let Some((left_out, _)) = sizes.into_iter().max_by_key(|&(_, size)| size) else {
            return;
        };

        self.count += 1;
        for glyph in visible.iter() {
            self.classes.entry(glyph).or_insert(self.count);
        }
        self.classes.retain(|_, class| *class != left_out);
        for class in self.of.values_mut().flatten().filter(|class| **class == left_out) {
            *class = 0;
        }
    }

    fn of(&self, set: &Set) -> &[u16] {
        &self.of[set]
    }
}

/// Adds the glyphs that HarfBuzz 14, which is in Firefox, mixes up with these ones.
///
/// It remembers which glyphs a class-based subtable covers, but by 15 bits of their number. After it has seen that a glyph
/// is not covered, it takes the one 32,768 below that for not covered either. No rule starts with the ones that this adds.
fn with_twins(covered: &Set, glyphs: usize) -> Set {
    let twins = covered.iter().filter_map(|glyph| glyph.checked_add(1 << 15));
    let twins: Set = twins.filter(|&twin| usize::from(twin) < glyphs).collect();
    set![*covered, twins]
}

/// Packs many rules into one class-based subtable, so that the first glyph picks which ones to try. Overlapping sets are
/// split into disjoint classes first, so a rule becomes one entry for each combination. Returns nothing when that is too
/// many to be worth it, or does not fit.
fn class_subtable(
    rules: &[Rule],
    is_chained: bool,
    is_shared: bool,
    visible: Option<&Set>,
    font: &Font,
) -> Option<Vec<u8>> {
    let own = |sets: fn(&Rule) -> &Vec<Set>| Classes::new(rules.iter().flat_map(sets));
    let mut sides: Vec<Classes> = if is_shared {
        vec![Classes::new(rules.iter().flat_map(Rule::sequence))]
    } else {
        vec![own(|rule| &rule.back), own(|rule| &rule.input), own(|rule| &rule.ahead)]
    };
    if let (false, [side], Some(visible)) = (is_chained, sides.as_mut_slice(), visible)
        && rules.len() * class_def_len(&side.classes) > MAX_SCAN
    {
        side.leave_one_out(rules, visible);
    }
    let [back_side, input_side, ahead_side] = if is_shared { [0; 3] } else { [0, 1, 2] };
    let sequence = |rule: &Rule| -> Vec<Vec<u16>> {
        let parts = [
            (&rule.input, input_side),
            (&rule.back, back_side),
            (&rule.ahead, ahead_side),
        ];
        parts
            .into_iter()
            .flat_map(|(sets, side)| sets.iter().map(move |set| (set, side)))
            .map(|(set, side)| sides[side].of(set).to_vec())
            .collect()
    };

    let combinations = |rule: &Rule| sequence(rule).iter().map(Vec::len).fold(1, usize::saturating_mul);
    let expanded = rules.iter().map(combinations).fold(0, usize::saturating_add);
    if expanded > MAX_CLASS_EXPANSION * rules.len().max(8) {
        return None;
    }

    let mut by_first: BTreeMap<u16, Vec<Vec<u8>>> = BTreeMap::new();
    for rule in rules {
        let mut combinations: Vec<Vec<u16>> = vec![Vec::new()];
        for classes in sequence(rule) {
            combinations = combinations
                .iter()
                .flat_map(|prefix| classes.iter().map(move |&class| [prefix.as_slice(), &[class]].concat()))
                .collect();
        }

        for combination in combinations {
            let (input, rest) = combination.split_at(rule.input.len());
            let (back, ahead) = rest.split_at(rule.back.len());
            let mut bytes = Vec::new();
            if is_chained {
                bytes.u16(back.len() as u16).u16s(back.iter().copied());
                bytes.u16(input.len() as u16).u16s(input[1..].iter().copied());
                bytes.u16(ahead.len() as u16).u16s(ahead.iter().copied());
                bytes.u16(rule.actions.len() as u16);
            } else {
                bytes
                    .u16(input.len() as u16)
                    .u16(rule.actions.len() as u16)
                    .u16s(input[1..].iter().copied());
            }
            put_actions(&mut bytes, rule, font);
            by_first.entry(input[0]).or_default().push(bytes);
        }
    }

    let firsts = Set::all(rules.iter().map(|rule| &rule.input[0]));
    let encode = || -> Result<Vec<u8>, TooFar> {
        let mut table = Table::default();
        table.bytes.u16(2);
        table.offset_last(coverage(&with_twins(&firsts, font.glyphs)));
        for side in if is_chained {
            vec![back_side, input_side, ahead_side]
        } else {
            vec![0]
        } {
            table.offset_last(class_def(&sides[side].classes));
        }
        let count = sides[input_side].count;
        table.bytes.u16(count + 1);
        for class in 0..=count {
            let Some(entries) = by_first.get(&class) else {
                table.bytes.u16(0);
                continue;
            };
            let mut rule_set = Table::default();
            rule_set.bytes.u16(entries.len() as u16);
            for entry in entries {
                rule_set.offset(entry.clone());
            }
            table.offset(rule_set.finish()?);
        }
        table.finish()
    };

    encode().ok()
}

/// The sides of chained rules can share their classes or have their own. The smaller way is also the quicker one.
fn encode_rules(rules: &[Rule], font: &Font) -> Encoded {
    let visible = font.visible.get(rules);
    let rules: Vec<Rule> = rules.iter().map(Rule::trimmed).collect();
    let is_chained = rules.iter().any(|rule| !rule.back.is_empty() || !rule.ahead.is_empty());
    let shared = pack_rules(&rules, is_chained, true, visible, font);
    let subtables = if is_chained {
        let own = pack_rules(&rules, is_chained, false, visible, font);
        let size = |subtables: &[Vec<u8>]| subtables.iter().map(Vec::len).sum::<usize>();
        if size(&own) < size(&shared) { own } else { shared }
    } else {
        shared
    };

    Encoded {
        kind: if is_chained { 6 } else { 5 },
        subtables,
    }
}

fn pack_rules(rules: &[Rule], is_chained: bool, is_shared: bool, visible: Option<&Set>, font: &Font) -> Vec<Vec<u8>> {
    let pack = |part: &[Rule]| match part {
        [rule] => Some(single_rule_subtable(rule, is_chained, font)),
        _ => class_subtable(part, is_chained, is_shared, visible, font),
    };

    // One broad rule can keep a whole list from packing. HarfBuzz tries the subtables one by one, so each one takes as
    // many of the rules that are left as it can.
    let mut subtables = Vec::new();
    let mut rest = rules;
    while !rest.is_empty() {
        let mut count = 1;
        let mut packed = None;
        let mut too_many = rest.len() + 1;
        let mut attempt = rest.len();
        while attempt > count {
            match pack(&rest[..attempt]) {
                Some(bytes) => {
                    count = attempt;
                    packed = Some(bytes);
                }
                None => too_many = attempt,
            }
            attempt = count.midpoint(too_many);
        }
        subtables.push(packed.unwrap_or_else(|| pack(&rest[..1]).expect("one rule always packs")));
        rest = &rest[count..];
    }
    subtables
}

fn encode(definition: &Definition, font: &Font) -> Encoded {
    match &definition.kind {
        Kind::Declared => panic!("{} was never defined", definition.name),
        Kind::Replace(entries) => encode_replace(entries),
        Kind::Shift(shifts) => encode_shift(shifts),
        Kind::Rules(rules) => encode_rules(rules, font),
        Kind::Backwards(steps) => encode_backwards(steps),
    }
}

/// Collects things that are written once however often they are used.
struct Unique<T> {
    items: Vec<T>,
    ids: HashMap<T, usize>,
}

impl<T: Clone + Eq + std::hash::Hash> Unique<T> {
    fn new() -> Self {
        Self {
            items: Vec::new(),
            ids: HashMap::new(),
        }
    }

    fn id(&mut self, item: T) -> usize {
        if let Some(&id) = self.ids.get(&item) {
            return id;
        }

        let id = self.items.len();
        self.items.push(item.clone());
        self.ids.insert(item, id);
        id
    }
}

fn layout_table(feature: &[u8; 4], lookups: usize, lookup_list: &[u8]) -> Vec<u8> {
    let mut language = Vec::new();
    language.u16(0).u16(0xFFFF).u16(1).u16(0);
    let mut script = Table::default();
    script.offset(language).bytes.u16(0);
    let script = script.finish().expect("a script is small");
    let mut scripts = Table::default();
    scripts.bytes.u16(2);
    for tag in [b"DFLT", b"latn"] {
        scripts.bytes.extend(tag);
        scripts.offset(script.clone());
    }
    let scripts = scripts.finish().expect("scripts are small");

    let mut features = Vec::new();
    features.u16(1);
    features.extend(feature);
    features.u16(8).u16(0).u16(lookups as u16).u16s(0..lookups as u16);

    let header = 10;
    let mut bytes = Vec::new();
    bytes.u16(1).u16(0).u16(header).u16(header + scripts.len() as u16);
    bytes.u16(header + (scripts.len() + features.len()) as u16);
    bytes.extend(scripts);
    bytes.extend(features);
    bytes.extend(lookup_list);
    bytes
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct Header {
    kind: u16,
    subtables: Vec<usize>,
    mark_set: Option<usize>,
}

/// Lays out lookups with 32-bit offsets to their subtables, which can then be shared and be anywhere. Lookups that are the
/// same share their header too, so running one again costs two bytes.
fn lookup_list(headers: &[Header], subtables: &[(u16, Vec<u8>)]) -> (Vec<u8>, usize) {
    let mut unique = Unique::new();
    let ids: Vec<usize> = headers.iter().map(|header| unique.id(header.clone())).collect();

    let mut at = 2 + 2 * headers.len();
    let mut starts = Vec::new();
    for header in &unique.items {
        starts.push(u16::try_from(at).expect("too many lookups"));
        at += 6 + 2 * header.subtables.len() + if header.mark_set.is_some() { 2 } else { 0 };
    }

    let mut list = Vec::new();
    list.u16(headers.len() as u16);
    list.u16s(ids.into_iter().map(|id| starts[id]));

    let extensions = at;
    for header in &unique.items {
        let start = list.len();
        let flag = if header.mark_set.is_some() {
            IGNORE_BASES | USE_MARK_FILTERING_SET
        } else {
            0
        };
        list.u16(EXTENSION).u16(flag).u16(header.subtables.len() as u16);
        for id in &header.subtables {
            list.u16(u16::try_from(extensions + 8 * id - start).expect("too many subtables"));
        }
        if let Some(mark_set) = header.mark_set {
            list.u16(mark_set as u16);
        }
    }

    let mut data = extensions + 8 * subtables.len();
    for (id, (kind, bytes)) in subtables.iter().enumerate() {
        list.u16(1).u16(*kind).u32((data - extensions - 8 * id) as u32);
        data += bytes.len();
    }
    for (_, bytes) in subtables {
        list.extend(bytes);
    }

    (list, extensions + 8 * subtables.len())
}

impl Gsub {
    /// The lookups that something uses. The ones that run on every line come first and keep their order.
    fn reachable(&self) -> Vec<Lookup> {
        let mut found = self.top.clone();
        let mut seen: std::collections::HashSet<Lookup> = found.iter().copied().collect();
        let mut at = 0;
        while at < found.len() {
            if let Kind::Rules(rules) = &self.lookups[found[at].0].kind {
                for (_, called) in rules.iter().flat_map(|rule| &rule.actions) {
                    if seen.insert(*called) {
                        found.push(*called);
                    }
                }
            }
            at += 1;
        }
        found
    }

    /// How many lookups run inside of each other at most, for each lookup that something uses.
    fn depths(&self) -> HashMap<Lookup, usize> {
        fn depth(gsub: &Gsub, lookup: Lookup, known: &mut HashMap<Lookup, usize>) -> usize {
            if let Some(&depth) = known.get(&lookup) {
                return depth;
            }

            let Kind::Rules(rules) = &gsub.lookups[lookup.0].kind else {
                return 0;
            };
            // some run themselves again, but never more than once
            known.insert(lookup, 0);
            let called = rules.iter().flat_map(|rule| &rule.actions);
            let deepest = called.map(|&(_, called)| 1 + depth(gsub, called, known)).max();
            let deepest = deepest.unwrap_or(0);
            known.insert(lookup, deepest);
            deepest
        }

        let mut known = HashMap::new();
        for &lookup in &self.top {
            depth(self, lookup, &mut known);
        }
        known
    }

    fn visible(&self, order: &[Lookup]) -> HashMap<Vec<Rule>, Set> {
        let mut filters: HashMap<&Vec<Rule>, Vec<Option<&Set>>> = HashMap::new();
        for lookup in order {
            let definition = &self.lookups[lookup.0];
            if let Kind::Rules(rules) = &definition.kind {
                filters.entry(rules).or_default().push(definition.filter.as_ref());
            }
        }

        filters
            .into_iter()
            .filter_map(|(rules, filters)| {
                let filters: Vec<&Set> = filters.into_iter().collect::<Option<_>>()?;
                let wall = self.wall.as_ref().map(|(wall, _)| Set::from(wall));
                Some((rules.clone(), Set::all(filters.into_iter().chain(&wall))))
            })
            .collect()
    }

    pub fn build(&self, feature: &[u8; 4], mark_sets: Vec<Set>, glyphs: usize) -> Built {
        let order = self.reachable();
        for (lookup, depth) in self.depths() {
            let name = &self.lookups[lookup.0].name;
            assert!(depth <= MAX_DEPTH, "{name} runs {depth} lookups inside of each other");
        }

        let mut index_of: HashMap<Lookup, u16> = HashMap::new();
        for (index, &lookup) in order.iter().enumerate() {
            index_of.entry(lookup).or_insert(index as u16);
        }
        let font = Font {
            index_of,
            glyphs,
            visible: self.visible(&order),
        };

        let mut filters = Unique::new();
        for set in mark_sets {
            filters.id(set);
        }
        let mut subtables = Unique::new();
        let mut encoded: HashMap<Lookup, (u16, Vec<usize>)> = HashMap::new();
        // the same rules are often there with different filters, and packing them is slow
        let mut packed: HashMap<&Vec<Rule>, (u16, Vec<usize>)> = HashMap::new();
        let mut headers = Vec::new();
        for lookup in &order {
            let definition = &self.lookups[lookup.0];
            let mut encode_it = || {
                let Encoded { kind, subtables: parts } = encode(definition, &font);
                let ids = parts.into_iter().map(|bytes| subtables.id((kind, bytes))).collect();
                (kind, ids)
            };
            let (kind, ids) = encoded.entry(*lookup).or_insert_with(|| match &definition.kind {
                Kind::Rules(rules) => packed.entry(rules).or_insert_with(encode_it).clone(),
                _ => encode_it(),
            });
            headers.push(Header {
                kind: *kind,
                subtables: ids.clone(),
                mark_set: definition
                    .filter
                    .as_ref()
                    .map(|filter| filters.id(self.seen_through(filter))),
            });
        }
        debug_assert!(headers.iter().all(|header| header.kind != EXTENSION));

        let list = lookup_list(&headers, &subtables.items);
        Built {
            gsub: layout_table(feature, self.top.len(), &list.0),
            lookup_names: order.iter().map(|lookup| self.lookups[lookup.0].name.clone()).collect(),
            #[cfg(test)]
            stats: Stats {
                lookups: headers.len(),
                subtables: subtables.items.len(),
                filters: filters.items.len(),
                header_bytes: list.1,
            },
            mark_sets: filters.items,
        }
    }
}

pub fn build_gdef(classes: &BTreeMap<Glyph, u16>, mark_sets: &[Set]) -> Vec<u8> {
    let glyph_classes = class_def(classes);
    let header = 14;
    let mut sets = Vec::new();
    sets.u16(1).u16(mark_sets.len() as u16);
    let mut at = 4 + 4 * mark_sets.len();
    let coverages: Vec<_> = mark_sets.iter().map(coverage).collect();
    for coverage in &coverages {
        sets.u32(at as u32);
        at += coverage.len();
    }
    sets.extend(coverages.concat());

    let mut bytes = Vec::new();
    bytes.u16(1).u16(2).u16(header).u16(0).u16(0).u16(0);
    bytes.u16(u16::try_from(usize::from(header) + glyph_classes.len()).expect("glyph classes are mostly ranges"));
    bytes.extend(glyph_classes);
    bytes.extend(sets);
    bytes
}

/// Where a glyph puts the origin of the glyph that hangs off it.
pub type Anchor = (i16, i16);

/// Glyphs that hang off the nearest glyph before them that is in `filter`, or off the nearest one that is not a mark.
pub struct Attachment {
    pub glyphs: Set,
    pub to: Vec<(Glyph, Anchor)>,
    /// An index into the mark sets that went into [`Gsub::build`].
    pub filter: Option<usize>,
}

pub fn build_gpos(attachments: &[Attachment]) -> Vec<u8> {
    let anchor = |(x, y): Anchor| {
        let mut bytes = Vec::new();
        bytes.u16(1).i16(x).i16(y);
        bytes
    };

    let mut subtables = Vec::new();
    let mut headers = Vec::new();
    for attachment in attachments {
        let mut to = attachment.to.clone();
        to.sort_unstable();
        let mut marks = Table::default();
        marks.bytes.u16(attachment.glyphs.len() as u16);
        for _ in attachment.glyphs.iter() {
            marks.bytes.u16(0);
            marks.offset(anchor((0, 0)));
        }
        let mut targets = Table::default();
        targets.bytes.u16(to.len() as u16);
        for &(_, position) in &to {
            targets.offset(anchor(position));
        }

        let mut table = Table::default();
        table.bytes.u16(1);
        table.offset(coverage(&attachment.glyphs));
        table.offset(coverage(&to.iter().map(|&(glyph, _)| glyph).collect()));
        table.bytes.u16(1);
        table.offset(marks.finish().expect("anchors are shared"));
        table.offset(targets.finish().expect("anchors are shared"));
        let kind = if attachment.filter.is_some() { 6 } else { 4 };
        headers.push(Header {
            kind,
            subtables: vec![subtables.len()],
            mark_set: attachment.filter,
        });
        subtables.push((kind, table.finish().expect("attachments are small")));
    }

    // GPOS numbers its extension type differently
    let (mut list, _) = lookup_list(&headers, &subtables);
    for index in 0..headers.len() {
        let at = usize::from(u16::from_be_bytes([list[2 + 2 * index], list[3 + 2 * index]]));
        list[at..at + 2].copy_from_slice(&9u16.to_be_bytes());
    }
    layout_table(b"mkmk", headers.len(), &list)
}
