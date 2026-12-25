//! Turns what a program printed into characters, and puts them in lines under the program.
//!
//! Everything printed is at the end of the line of text, newest line first. The characters are marks: each hangs off the
//! one before it, so they take no space. HarfBuzz does not let a mark hang off anything further away than the last
//! character of the program, so the first one hangs off that, and goes back to the start in steps.
//!
//! Strings are still where they were typed. Printing one leaves a reference, which gets as many slots as the string has
//! characters. Then every character of the string goes into the first free slot of each reference. That adds no glyphs,
//! which matters because lookups lose their place when they add glyphs far ahead of where they are.
//!
//! The rest of the program can be between a string and the output, and HarfBuzz charges for all of it on every trip. So
//! each string that was printed is first copied to a stage right before the output, and goes to its references from there.

use crate::cells::{Cells, FALSE, Panic, STRING, STRINGS, TOP_ZERO, TRUE, UNIT, panic_index};
use crate::glyphs::{Family, Glyphs};
use crate::lexer::Lexer;
use crate::machine::SWEEPS;
use crate::otl::{Attachment, Gsub, Lookup, Rule};
use crate::set::{Glyph, Set};
use crate::text::{FUEL_BLOCK, Role, Text};
use crate::vm::{MAX_LINES, Mark, Vm, WIDEST_PAD};
use crate::{rule, set};
use std::collections::BTreeMap;

/// The longest part of a string that can be printed.
pub const LONGEST: usize = 62;
/// How many lines the biggest step down is.
const DROPS: usize = 24;
/// How many characters the biggest step to the left is. More does not fit in 16 bits.
const LEFTS: usize = FUEL_BLOCK;
/// How many spaces in a row there can be in a program before its output is not in the right place in Safari.
const SPACES: usize = 8;
/// How many of those steps a program can be long.
const BLOCKS: usize = 320;
/// Up to this many references to a string get a character with one search.
const FEW: usize = 4;
/// When there are more, this many get one before looking for the rest, which is one lookup deeper. HarfBuzz gives up on the
/// whole line past 64 deep, so this has to be enough for as many references as there can be.
const AT_ONCE: [usize; 3] = [48, 12, FEW + 1];
const DEEPEST: usize = 64;
/// HarfBuzz ends a rule that adds this many glyphs, and with that the sweep.
const MOST_PER_SWEEP: usize = 64;
const _: () = assert!(
    SWEEPS * MOST_PER_SWEEP / AT_ONCE[0] + 2 + 3 + 5 < DEEPEST,
    "programs can print a string too often"
);
/// How many blocks of text are counted at once.
const BLOCKS_AT_ONCE: [usize; 2] = [8, 1];
pub const LINE_HEIGHT: i16 = 1320;
pub const ADVANCE: i16 = 600;

pub struct Output {
    /// Printed characters, in the order of the characters of the text.
    pub characters: Family,
    /// The same characters in messages.
    pub letters: Family,
    pub line: Glyph,
    pub drops: Family,
    /// Steps to the left, by how many characters.
    pub lefts: Family,
    /// Comes after everything printed, so that nothing searches the spaces after the program.
    pub stop: Glyph,
    /// Glyphs that `Cells::add` has to work on.
    pub addable: Set,
}

struct Builder<'a> {
    gsub: &'a mut Gsub,
    cells: &'a Cells,
    vm: &'a Vm,
    lexer: &'a Lexer,
    text: &'a Text,
    output: Output,
    /// What characters and messages are until they are in their place. If the fuel runs out before that, these show
    /// nothing. Messages are in the order of [`Panic::ALL`].
    hidden: Family,
    hidden_messages: Family,
    sized: Family,
    lengths: Family,
    front: Family,
    slot: Family,
    stage: Stage,
    /// How many blocks of characters there were so far, and how many characters are left after those.
    blocks: Family,
    rest: Family,
    far_left: Family,
}

/// Where strings are on the way to the output.
#[derive(Clone, Copy)]
struct Stage {
    /// Comes after everything on the stage.
    end: Glyph,
    /// A string on the stage, before and after it is known how long it is.
    taken: Family,
    sized: Family,
    /// The same as in the output, and what comes before them.
    start: Family,
    front: Family,
    slot: Family,
    characters: Family,
    /// Takes the place of a piece of the program that is on the stage, while its length is known and after that.
    found: Glyph,
    wanted: Family,
}

impl Stage {
    fn new(glyphs: &mut Glyphs, characters: usize) -> Self {
        Self {
            end: glyphs.mark("end of stage"),
            taken: glyphs.marks("string on stage", STRINGS),
            sized: glyphs.marks("sized on stage", STRINGS * (LONGEST + 1)),
            start: glyphs.marks("start on stage", STRINGS),
            front: glyphs.marks("next slot on stage", STRINGS),
            slot: glyphs.marks("slot on stage", STRINGS),
            characters: glyphs.marks("on stage", characters),
            found: glyphs.mark("piece on stage"),
            wanted: glyphs.marks("wanted piece", STRINGS),
        }
    }

    fn all(&self) -> Set {
        set![
            self.end,
            self.taken,
            self.sized,
            self.start,
            self.front,
            self.slot,
            self.characters,
            self.found,
            self.wanted
        ]
    }
}

impl Output {
    /// The glyph after all output, which has to be in the memory from the start.
    pub fn stop(glyphs: &mut Glyphs) -> Glyph {
        glyphs.mark("stop")
    }

    pub fn new(
        glyphs: &mut Glyphs,
        gsub: &mut Gsub,
        cells: &Cells,
        vm: &Vm,
        lexer: &Lexer,
        text: &Text,
        stop: Glyph,
    ) -> Self {
        let machine = (0..glyphs.len() as Glyph)
            .filter(|&glyph| glyphs.is_mark(glyph))
            .collect();
        let output = Self {
            characters: glyphs.marks("printed", text.list().len()),
            letters: glyphs.marks("letter of message", text.list().len()),
            line: vm.line,
            drops: glyphs.marks("down", DROPS + 1),
            lefts: glyphs.marks("left", LEFTS + 1),
            stop,
            addable: Set::default(),
        };
        let mut builder = Builder {
            gsub,
            cells,
            vm,
            lexer,
            text,
            output,
            hidden: glyphs.marks("hidden", text.list().len()),
            hidden_messages: glyphs.marks("hidden message", Panic::ALL.len()),
            sized: glyphs.marks("sized", STRINGS * (LONGEST + 1)),
            lengths: glyphs.marks("length", LONGEST + 1),
            front: glyphs.marks("next slot", STRINGS),
            slot: glyphs.marks("slot", STRINGS),
            stage: Stage::new(glyphs, text.list().len()),
            blocks: glyphs.marks("block of text", BLOCKS + 1),
            rest: glyphs.marks("rest of text", LEFTS + 1),
            far_left: glyphs.marks("far left", BLOCKS + 1),
        };
        builder.clean_up(&machine);
        builder.messages();
        builder.lines();
        builder.sizes();
        builder.strings();
        builder.values();
        builder.start_of_text();

        let addable = set![
            builder.blocks,
            builder.rest,
            builder.far_left,
            builder.lengths,
            builder.lexer.pieces,
            builder.hidden,
            builder.stage.taken,
            builder.stage.characters,
            builder.stage.wanted
        ];
        Self {
            addable,
            ..builder.output
        }
    }

    /// Lines hang off the lines before them, and characters off the ones before them. Also gives the filters for these.
    pub fn attachments(&self, text: &Set) -> (Vec<Set>, Vec<Attachment>) {
        let shown = set![self.characters, self.letters];
        let filters = vec![set![self.lefts, self.drops, self.line], set![shown, self.line]];
        let first = Attachment {
            glyphs: self.lefts.into(),
            to: text.iter().map(|glyph| (glyph, (0, 0))).collect(),
            filter: None,
        };
        let drops = self
            .drops
            .iter()
            .enumerate()
            .map(|(lines, drop)| (drop, (0, -LINE_HEIGHT * lines as i16)));
        let lefts = self
            .lefts
            .iter()
            .enumerate()
            .map(|(count, left)| (left, (-ADVANCE * count as i16, 0)));
        let lines = Attachment {
            glyphs: set![self.lefts, self.drops, self.line],
            to: drops.chain(lefts).chain([(self.line, (0, LINE_HEIGHT))]).collect(),
            filter: Some(0),
        };
        let characters = Attachment {
            to: shown
                .iter()
                .map(|glyph| (glyph, (ADVANCE, 0)))
                .chain([(self.line, (0, 0))])
                .collect(),
            glyphs: shown,
            filter: Some(1),
        };
        (filters, vec![first, lines, characters])
    }
}

impl Builder<'_> {
    fn pass(&mut self, name: &str, filter: Option<Set>, rules: Vec<Rule>) {
        let lookup = self.gsub.rules(name, filter, rules);
        self.gsub.pass(lookup);
    }

    fn change(&mut self, name: &str, entries: Vec<(Glyph, Vec<Glyph>)>) {
        let lookup = self.gsub.replace(name, entries);
        self.gsub.pass(lookup);
    }

    fn references(&self) -> Family {
        let out = self.cells.out;
        out.small.part(out.specials + STRING..out.specials + STRING + STRINGS)
    }

    /// Takes the program and its memory away, because skipping glyphs is not free.
    fn clean_up(&mut self, machine: &Set) {
        let panics: Set = self.cells.panics.into();
        let (lines, halted) = (Set::from(self.vm.lines), Set::from(self.vm.halted));
        let time = self.cells.panics.at(panic_index(Panic::Time));
        let out_of_time = self.gsub.replace(
            "out of time",
            lines.iter().map(|glyph| (glyph, [time, glyph])).collect::<Vec<_>>(),
        );
        let done = set![panics, halted];
        let rules = vec![rule![lines].back([done.clone()]), rule![lines].run(0, out_of_time)];
        self.pass("out of time", Some(set![done, lines]), rules);

        let kept = [self.output.stop, self.vm.minus, self.vm.cursor, self.output.line];
        let kept: Set = kept.into_iter().collect();
        let kept = set![
            kept,
            self.vm.marks,
            panics,
            lines,
            self.lexer.pieces,
            self.cells.out.all()
        ];
        let gone = machine.minus(&kept);
        self.change("clean up", gone.iter().map(|glyph| (glyph, vec![])).collect());
    }

    /// Errors go on a line of their own.
    fn messages(&mut self) {
        let (lines, cursor, line) = (self.vm.lines, self.vm.cursor, self.output.line);
        let delete = self.cells.delete;
        let mut rules = Vec::new();
        let mut on_new_line = Vec::new();
        for (panic, message) in self.cells.panics.iter().zip(self.hidden_messages.iter()) {
            let here = self.gsub.replace("message", [(cursor, [message, cursor])]);
            rules.push(rule![panic, lines, cursor].run(2, here).run(0, delete));
            let entries = (0..MAX_LINES - 1).map(|count| (lines.at(count), [lines.at(count + 1), message, line]));
            let below = self.gsub.replace("message below", entries.collect::<Vec<_>>());
            on_new_line.push(rule![panic, lines].run(1, below).run(0, delete));
        }
        rules.extend(on_new_line);
        self.pass("messages", None, rules);
    }

    fn lines(&mut self) {
        let (lines, cursor, line) = (self.vm.lines, self.vm.cursor, self.output.line);
        let drops = self.output.drops;
        let down = |count: usize| {
            let mut steps = vec![drops.at(DROPS); count / DROPS];
            steps.extend((!count.is_multiple_of(DROPS)).then(|| drops.at(count % DROPS)));
            steps
        };
        let stage = [self.stage.end];
        let whole = (0..MAX_LINES).map(|count| (lines.at(count), [&stage, down(count).as_slice()].concat()));
        let whole: Vec<_> = whole.collect();
        let open = (0..MAX_LINES).map(|count| {
            let steps = down(count + 1);
            (lines.at(count), [&stage, steps.as_slice(), &[line]].concat())
        });
        let open: Vec<_> = open.collect();
        let whole = self.gsub.replace("down to last line", whole);
        let open = self.gsub.replace("down to open line", open);
        self.pass(
            "lines",
            None,
            vec![rule![lines, cursor].run(0, whole), rule![lines].run(0, open)],
        );
    }

    /// Lookups that do something to every reference to a string, for each string. Each entry has the glyph to start
    /// from, what it looks like at a reference that is done, whether that one is followed by a slot, and what to do.
    ///
    /// What happens to a few references does not depend on the string, because the filter only shows its own. So that is
    /// one big table for all of them, and only going on after those needs one for each string.
    fn at_references(&mut self, name: &str, wanted: Family, entries: &[(Set, Set, bool, Vec<Lookup>)]) -> Vec<Lookup> {
        let any: Set = wanted.into();
        let stop = Set::from(self.output.stop);
        let row = |first: &[Set], count: usize| {
            let row = first.iter().cloned().chain(std::iter::repeat_n(any.clone(), count));
            Rule::new(row)
        };
        let after = |done: &Set, is_followed: bool| {
            let slot = is_followed.then(|| any.clone());
            std::iter::once(done.clone()).chain(slot).collect::<Vec<_>>()
        };

        // HarfBuzz goes to the first two references once more before it tries more than four rules, so these are apart
        let [mut few, mut many] = [Vec::new(), Vec::new()];
        for (start, done, is_followed, actions) in entries {
            for first in [vec![start.clone()], after(done, *is_followed)] {
                let rule = |count: usize| {
                    let positions = (first.len()..first.len() + count).rev();
                    positions.fold(row(&first, count), |rule, position| {
                        rule.run_all(position, actions.iter().copied())
                    })
                };
                few.extend((1..=FEW).map(|count| rule(count).ahead([stop.clone()])));
                many.extend(AT_ONCE.map(rule));
            }
        }

        let starts = Set::all(entries.iter().map(|(start, ..)| start));
        let done = Set::all(entries.iter().map(|(_, done, ..)| done));
        let is_followed = entries.iter().any(|(_, _, is_followed, _)| *is_followed);
        let firsts = [vec![starts], after(&done, is_followed)];
        (0..STRINGS)
            .map(|string| {
                let filter = set![wanted.at(string), stop];
                let mut at = |which: &str, rules: &[Rule]| {
                    self.gsub
                        .rules(format!("{name} at {which}"), Some(filter.clone()), rules.to_vec())
                };
                let [few, many] = [at("few", &few), at("many", &many)];
                let rest = || firsts.iter().map(|first| rule![first[0]].run(0, few));
                // this runs itself, and there is no room for another lookup in between
                let more = self.gsub.declare(format!("{name} at more"));
                // slots that follow the ones that are done have moved nothing, so the last one is still where it was
                let rules = firsts.iter().flat_map(|first| {
                    AT_ONCE.map(|count| row(first, count).run(0, many).run(first.len() + count - 1, more))
                });
                self.gsub
                    .define(more, Some(filter.clone()), rules.chain(rest()).collect());

                // most strings are printed a few times, and then one look at the output is enough to know
                let rules = firsts
                    .iter()
                    .map(|first| row(first, FEW + 1).run(0, more))
                    .chain(rest());
                self.gsub.rules(name, Some(filter), rules.collect())
            })
            .collect()
    }

    /// Rules that start at a piece of a string in the program, for every length it can have.
    fn at_pieces(&self, pieces: Family, mut rule: impl FnMut(Rule, usize, usize) -> Rule) -> Vec<Rule> {
        let inside = set![self.text.all(Role::Text), self.text.all(Role::Escape)];
        let mut rules = Vec::new();
        for length in (1..=LONGEST).rev() {
            for (string, piece) in pieces.iter().enumerate() {
                let row = std::iter::once(piece.into()).chain(std::iter::repeat_n(inside.clone(), length));
                rules.push(rule(Rule::new(row), string, length));
            }
        }
        rules
    }

    /// Gives each reference to a string as many slots as the string has characters.
    fn sizes(&mut self) {
        let (references, pieces) = (self.references(), self.lexer.pieces);
        let (sized, lengths, stage) = (self.sized, self.lengths, self.stage);
        let row = |family: Family, length: usize| family.part(length * STRINGS..(length + 1) * STRINGS);
        let size: Vec<Lookup> = (0..=LONGEST)
            .map(|length| {
                let shifts = [
                    (references, row(sized, length)),
                    (stage.taken, row(stage.sized, length)),
                ];
                let shifts = shifts.map(|(from, to)| (from.into(), from.distance_to(to)));
                self.gsub.shift("size", shifts.into())
            })
            .collect();

        // only strings that were printed go on the stage
        let space = self.insert_before("space on stage", stage.end, stage.taken.at(0));
        let found = lengths.iter().map(|glyph| (glyph, [stage.found]));
        let found = self.gsub.replace("found", found.collect::<Vec<_>>());
        let to_stage: Vec<Lookup> = (0..STRINGS)
            .map(|string| {
                let reference = references.at(string);
                let number = (string > 0).then(|| self.cells.add[string]);
                let rules = (1..=LONGEST).map(|length| {
                    rule![lengths.at(length), stage.end, reference]
                        .run(1, space)
                        .run_all(1, number)
                        .run(1, size[length])
                        .run(0, found)
                });
                let filter = set![stage.end, reference];
                self.gsub.rules("to stage", Some(filter), rules.collect())
            })
            .collect();

        let measured = pieces.iter().map(|piece| (piece, [lengths.at(0)]));
        let to_length = self.gsub.replace("measured", measured.collect::<Vec<_>>());
        let back = lengths.iter().map(|glyph| (glyph, [pieces.at(0)]));
        let back = back.chain([(stage.found, [stage.wanted.at(0)])]);
        let back = self.gsub.replace("not measured", back.collect::<Vec<_>>());
        let rules = self.at_pieces(pieces, |rule, string, length| {
            rule.run(0, to_length)
                .run(0, self.cells.add[length])
                .run(0, to_stage[string])
                .run(0, back)
                .run_all(0, (string > 0).then(|| self.cells.add[string]))
        });
        self.pass("measure strings", None, rules);

        let entries: Vec<_> = (1..=LONGEST)
            .map(|length| {
                let [start, done] = [stage.sized, sized].map(|family| Set::from(row(family, length)));
                (start, done, false, vec![size[length]])
            })
            .collect();
        let give = self.at_references("sizes", references, &entries);
        let rules = give.iter().enumerate().map(|(string, &give)| {
            let start: Set = (1..=LONGEST)
                .map(|length| row(stage.sized, length).at(string))
                .collect();
            rule![start].run(0, give)
        });
        let rules = rules.collect();
        self.pass("sizes of references", None, rules);
        self.marks();

        let mut slots = Vec::new();
        for length in 1..=LONGEST {
            for string in 0..STRINGS {
                let slots_of = |front: Family, slot: Family| [vec![front.at(string)], vec![slot.at(string); length]];
                slots.push((row(sized, length).at(string), slots_of(self.front, self.slot).concat()));
                let on_stage = slots_of(stage.front, stage.slot).concat();
                slots.push((
                    row(stage.sized, length).at(string),
                    [&[stage.start.at(string)], on_stage.as_slice()].concat(),
                ));
            }
        }
        self.change("slots", slots);
    }

    fn insert_before(&mut self, name: &str, at: Glyph, inserted: Glyph) -> Lookup {
        self.gsub.replace(name, [(at, [inserted, at])])
    }

    /// The glyph for a character of the output.
    fn character(&self, character: char) -> Glyph {
        let index = self.text.list().iter().position(|&other| other == character);
        self.hidden.at(index.expect("a character that can be printed"))
    }

    /// Every way a number can look, and how many digits that is.
    fn numbers_by_length(&self) -> Vec<(Vec<Set>, usize)> {
        let out = self.cells.out;
        let [low, middle, upper] = out.groups;
        let small = [(0..10, 1), (10..100, 2), (100..1000, 3)];
        let digits = [(1..10, 1), (10..100, 2), (100..1000, 3)];
        let small = small.map(|(values, length)| (vec![out.small.range(values)], length));
        let zero = Set::from(out.top.at(TOP_ZERO));
        let with_middle = digits.clone().map(|(values, length)| {
            let row = [zero.clone(), upper.at(0).into(), middle.range(values), low.into()];
            (row.to_vec(), length + 3)
        });
        let with_upper = digits.map(|(values, length)| {
            let row = [zero.clone(), upper.range(values), middle.into(), low.into()];
            (row.to_vec(), length + 6)
        });
        let above_zero = out.top.range(TOP_ZERO + 1..out.top.len());
        let longest = (vec![above_zero, upper.into(), middle.into(), low.into()], 10);

        small
            .into_iter()
            .chain(with_middle)
            .chain(with_upper)
            .chain([longest])
            .collect()
    }

    /// Strings and other values that are not numbers, by how many characters they have.
    fn texts_by_length(&self) -> Vec<(Set, usize)> {
        let out = self.cells.out;
        (1..WIDEST_PAD)
            .map(|length| {
                let sized = self.sized.range(length * STRINGS..(length + 1) * STRINGS);
                let words = [(TRUE, 4), (FALSE, 5), (UNIT, 2)].into_iter();
                let words = words.filter(|&(_, other)| other == length);
                let words: Set = words.map(|(special, _)| out.special(special)).collect();
                (set![sized, words], length)
            })
            .collect()
    }

    /// Puts spaces, zeros and quotes around values, now that it is known how long each string is.
    fn marks(&mut self) {
        let marks = self.vm.marks;
        let minus = self.vm.minus;
        let mark = |mark: Mark| Set::from(marks.at(mark.index()));
        let [space, zero, quote] = [' ', '0', '"'].map(|character| self.character(character));
        let spaces: Vec<Lookup> = (0..WIDEST_PAD)
            .map(|count| {
                let entries = marks.iter().map(|mark| (mark, vec![space; count]));
                self.gsub.replace("spaces", entries.collect::<Vec<_>>())
            })
            .collect();
        let zeros: Vec<Lookup> = (0..WIDEST_PAD)
            .map(|count| {
                let entries = marks.iter().map(|mark| (mark, vec![zero; count]));
                let minus = (minus, [vec![minus], vec![zero; count]].concat());
                self.gsub.replace("zeros", entries.chain([minus]).collect::<Vec<_>>())
            })
            .collect();
        let numbers = self.numbers_by_length();
        let texts = self.texts_by_length();
        let to_quote = self.gsub.replace(
            "quote",
            [Mark::QuoteBefore, Mark::QuoteAfter].map(|mark| (marks.at(mark.index()), [quote])),
        );

        let mut rules = Vec::new();
        for missing in 0..WIDEST_PAD {
            let wide = |kinds: &[fn(usize) -> Mark], length: usize| -> Option<Set> {
                let width = length + missing;
                (width <= WIDEST_PAD).then(|| kinds.iter().map(|kind| marks.at(kind(width).index())).collect())
            };
            for (number, length) in &numbers {
                let from_end = || number.iter().rev().cloned();
                if let Some(before) = wide(&[Mark::PadLeft, Mark::PadNumber], length + 1) {
                    let row = [before, minus.into()].into_iter().chain(number.iter().cloned());
                    rules.push(Rule::new(row).run(0, spaces[missing]));
                }
                if let Some(before) = wide(&[Mark::PadZeros], length + 1) {
                    let row = [before, minus.into()].into_iter().chain(number.iter().cloned());
                    rules.push(Rule::new(row).run(1, zeros[missing]));
                }
                if let Some(after) = wide(&[Mark::PadRight], length + 1) {
                    let before = from_end().chain([minus.into()]);
                    rules.push(rule![after].back(before).run(0, spaces[missing]));
                }
                if let Some(before) = wide(&[Mark::PadLeft, Mark::PadNumber], *length) {
                    let row = std::iter::once(before).chain(number.iter().cloned());
                    rules.push(Rule::new(row).run(0, spaces[missing]));
                }
                if let Some(before) = wide(&[Mark::PadZeros], *length) {
                    let row = std::iter::once(before).chain(number.iter().cloned());
                    rules.push(Rule::new(row).run(0, zeros[missing]));
                }
                if let Some(after) = wide(&[Mark::PadRight], *length) {
                    rules.push(rule![after].back(from_end()).run(0, spaces[missing]));
                }
            }
            for (text, length) in &texts {
                if let Some(before) = wide(&[Mark::PadLeft], *length) {
                    rules.push(rule![before, text].run(0, spaces[missing]));
                }
                if let Some(after) = wide(&[Mark::PadRight, Mark::PadText], *length) {
                    rules.push(rule![after].back([text.clone()]).run(0, spaces[missing]));
                }
            }
        }
        let strings = Set::from(self.sized);
        rules.push(rule![mark(Mark::QuoteBefore)].ahead([strings.clone()]).run(0, to_quote));
        rules.push(rule![mark(Mark::QuoteAfter)].back([strings]).run(0, to_quote));
        // there is one after the last item too
        let ends = set![mark(Mark::Close(false)), mark(Mark::Close(true))];
        rules.push(rule![mark(Mark::Separator)].ahead([ends]).run(0, self.cells.delete));
        self.pass("marks", None, rules);
    }

    fn strings(&mut self) {
        let (front, slot, stage) = (self.front, self.slot, self.stage);
        self.characters_to_stage();

        let printed = self.hidden;
        let to_front = self
            .gsub
            .shift("next slot", vec![(slot.into(), slot.distance_to(front))]);
        // the adders are there anyway, and lookups are what the font has the least room for
        let blank = self.gsub.replace(
            "fill slot",
            front.iter().map(|glyph| (glyph, [printed.at(0)])).collect::<Vec<_>>(),
        );
        let fill = rule![front, slot].run(1, to_front).run(0, blank);
        let fill = self.gsub.rules("fill", None, vec![fill]);
        let entries: Vec<_> = stage
            .characters
            .iter()
            .zip(printed.iter())
            .enumerate()
            .map(|(index, (from, to))| {
                let add = (index > 0).then(|| self.cells.add[index]);
                let actions = std::iter::once(fill).chain(add).collect();
                (Set::from(from), Set::from(to), true, actions)
            })
            .collect();
        let copy = self.at_references("copy character", front, &entries);

        let mut rules = Vec::new();
        for length in (1..=LONGEST).rev() {
            for (string, start) in stage.start.iter().enumerate() {
                let row = std::iter::once(start.into()).chain(std::iter::repeat_n(stage.characters.into(), length));
                let rule = (1..=length).fold(Rule::new(row), |rule, position| rule.run(position, copy[string]));
                rules.push(rule);
            }
        }
        self.pass("copy strings", None, rules);
    }

    /// Puts the characters of strings that were printed on the stage.
    fn characters_to_stage(&mut self) {
        let Stage {
            front,
            slot,
            characters,
            wanted,
            ..
        } = self.stage;
        let to_front = self
            .gsub
            .shift("next slot on stage", vec![(slot.into(), slot.distance_to(front))]);
        let blank = front.iter().map(|glyph| (glyph, [characters.at(0)]));
        let blank = self.gsub.replace("fill slot on stage", blank.collect::<Vec<_>>());
        let rules: Vec<Rule> = self
            .text
            .family(Role::Text)
            .iter()
            .enumerate()
            .map(|(index, from)| {
                rule![from, front, slot]
                    .run(2, to_front)
                    .run(1, blank)
                    .run_all(1, (index > 0).then(|| self.cells.add[index]))
            })
            .collect();
        let copy: Vec<Lookup> = (0..STRINGS)
            .map(|string| {
                let filter = set![front.at(string), slot.at(string)];
                self.gsub.rules("character to stage", Some(filter), rules.clone())
            })
            .collect();

        let rules = self.at_pieces(wanted, |rule, string, length| {
            (1..=length).fold(rule, |rule, position| rule.run(position, copy[string]))
        });
        self.pass("strings to stage", None, rules);
    }

    /// Numbers and other values become characters.
    fn values(&mut self) {
        let out = self.cells.out;
        let delete = self.cells.delete;
        let word = |word: &str| {
            word.chars()
                .map(|character| self.character(character))
                .collect::<Vec<_>>()
        };
        let mut signs: BTreeMap<Glyph, Vec<Glyph>> = self.vm.marks.iter().map(|mark| (mark, Vec::new())).collect();
        let shown = [
            (Mark::Separator, ", "),
            (Mark::Open(false), "["),
            (Mark::Close(false), "]"),
            (Mark::Open(true), "("),
            (Mark::Close(true), ")"),
        ];
        signs.extend(shown.map(|(mark, shown)| (self.vm.marks.at(mark.index()), word(shown))));
        let mut entries: Vec<_> = signs.into_iter().collect();
        entries.extend([
            (self.vm.minus, word("-")),
            (out.special(TRUE), word("true")),
            (out.special(FALSE), word("false")),
            (out.special(UNIT), word("()")),
        ]);
        for value in 0..1000 {
            entries.push((out.small.at(value), word(&value.to_string())));
            entries.extend(out.groups.map(|group| (group.at(value), word(&format!("{value:03}")))));
        }
        entries.extend((1..3).map(|value| (out.top.at(TOP_ZERO + value), word(&value.to_string()))));
        let gone = set![
            self.vm.cursor,
            self.output.stop,
            self.lexer.out_of_fuel,
            self.lexer.pieces,
            self.front,
            self.slot,
            self.stage.all()
        ];
        entries.extend(gone.iter().map(|glyph| (glyph, vec![])));

        // the first group of a number has no zeros before it
        let zero = out.top.at(TOP_ZERO);
        let [_, middle, upper] = out.groups;
        let shorten = [middle, upper].map(|group| (group.into(), group.distance_to(out.small)));
        let shorten = self.gsub.shift("first group", shorten.into());
        let rules = vec![
            rule![zero, upper.at(0), middle]
                .run(2, shorten)
                .run(1, delete)
                .run(0, delete),
            rule![zero, upper].run(1, shorten).run(0, delete),
        ];
        self.pass("first groups", None, rules);
        self.change("print", entries);
    }

    /// Counts how long the program is, and puts steps back to its start before the output.
    fn start_of_text(&mut self) {
        let Builder {
            blocks, rest, far_left, ..
        } = *self;
        let output = set![self.output.drops, self.output.line];
        let text = self.text.bases();
        let mut after = |name: &str, inserted: Glyph| {
            self.gsub.replace(
                name,
                text.iter().map(|glyph| (glyph, [glyph, inserted])).collect::<Vec<_>>(),
            )
        };
        let block = after("end of block", blocks.at(1));
        let end = after("end of text", rest.at(1));
        let folded = self.text.fuel_block;
        let narrow = text.minus(&folded.into());
        let row = Rule::new(std::iter::repeat_n(narrow.clone(), LEFTS));
        let spaces = self.text.spaces();
        // Safari gives everything that comes from a space the width of one, so a block does not go after a space
        let mut rules: Vec<Rule> = (1..=SPACES)
            .map(|count| {
                let letters = std::iter::repeat_n(narrow.clone(), LEFTS - count - 1);
                let last = std::iter::once(narrow.minus(&spaces));
                let row = letters.chain(last).chain(std::iter::repeat_n(spaces.clone(), count));
                Rule::new(row)
                    .ahead([text.clone()])
                    .run(LEFTS - count - 1, block)
                    .consume()
            })
            .collect();
        rules.extend([
            row.ahead([text.clone()]).run(LEFTS - 1, block),
            // the steps begin at the start of the last glyph
            rule![folded, output].run(0, end),
            rule![folded].run(0, block),
        ]);
        rules.extend((1..=LEFTS).rev().map(|count| {
            let text = std::iter::repeat_n(narrow.clone(), count);
            let rule = Rule::new(text.chain([output.clone()])).run(count - 1, end);
            if count > 1 {
                rule.run(count, self.cells.add[count - 1])
            } else {
                rule
            }
        }));
        self.pass("count text", None, rules);

        let space: Vec<_> = rest.iter().map(|glyph| (glyph, [far_left.at(0), glyph])).collect();
        let space = self.gsub.replace("steps to start", space);
        // forwards, so that the number that is known already picks the rule
        let count_on = self.gsub.declare("count blocks");
        let mut rules = Vec::new();
        for count in 1..BLOCKS {
            let known = blocks.at(count);
            for more in BLOCKS_AT_ONCE.into_iter().filter(|more| count + more <= BLOCKS) {
                let row = std::iter::once(known.into()).chain(std::iter::repeat_n(blocks.at(1).into(), more));
                let rule = Rule::new(row).run(more, self.cells.add[count + more - 1]);
                // the ones in between would look like the first one later
                let rule = rule.run(more, count_on);
                rules.push(
                    (1..more)
                        .rev()
                        .fold(rule, |rule, position| rule.run(position, self.cells.delete)),
                );
            }
            rules.push(rule![known, rest].run(1, space).run(1, self.cells.add[count]));
        }
        self.gsub.define(count_on, Some(set![blocks, rest]), rules);
        // a block that is not the first one was counted by then, and is not the same glyph any more
        self.pass(
            "count from first block",
            None,
            vec![rule![blocks.at(1)].run(0, count_on)],
        );

        let lefts = self.output.lefts;
        let mut entries: Vec<_> = blocks.iter().map(|glyph| (glyph, vec![])).collect();
        entries.extend(
            far_left
                .iter()
                .enumerate()
                .map(|(count, glyph)| (glyph, vec![lefts.at(LEFTS); count])),
        );
        entries.extend((1..=LEFTS).map(|count| (rest.at(count), vec![lefts.at(count - 1)])));
        self.change("steps", entries);

        // HarfBuzz only refuses to call lookups without fuel, so these have to be called
        let Output {
            characters, letters, ..
        } = self.output;
        let (hidden, hidden_messages) = (self.hidden, self.hidden_messages);
        let show = vec![(hidden.into(), hidden.distance_to(characters))];
        let show = self.gsub.shift("show", show);
        let spelled = hidden_messages.iter().zip(Panic::ALL);
        let spelled = spelled.map(|(glyph, (_, message))| {
            let letters = message.chars().map(|letter| {
                let mut characters = self.text.list().iter();
                let index = characters.position(|&character| character == letter);
                letters.at(index.expect("the font has the letters of messages"))
            });
            (glyph, letters.collect::<Vec<_>>())
        });
        let spelled = spelled.collect::<Vec<_>>();
        let show_message = self.gsub.replace("show message", spelled);

        let rules = vec![
            rule![self.lexer.out_of_fuel].run(0, self.cells.delete),
            rule![hidden].run(0, show),
            rule![hidden_messages].run(0, show_message),
        ];
        self.pass("show output", None, rules);
    }
}
