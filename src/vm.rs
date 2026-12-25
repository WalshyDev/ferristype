//! The machine that runs compiled programs.
//!
//! The end of the line is its memory:
//!
//!     entry, instructions, frame, variables, accumulator, wall, line counter, output
//!
//! One instruction is hot, which is a glyph of its own. The lookup that runs instructions sweeps over the line from left to
//! right like any other, runs the hot one, and makes the next one hot, which it then gets to. So code without jumps takes
//! one sweep, and finding the next instruction is free. Only going back to the start of a loop needs another sweep.
//!
//! A variable is a tag and a value after it. Storing the accumulator puts a tag in front of it and starts a new one, so
//! nothing has to be copied. Calls put a new frame marker behind everything, and lookups for variables start there.

mod arrays;

use std::collections::BTreeMap;

use arrays::Arrays;

use crate::cells::{Amount, Cells, Op, Panic, SPECIALS, STRINGS, TOP_ZERO};
use crate::glyphs::{Family, Glyphs};
use crate::otl::{Gsub, Lookup, Rule};
use crate::set::{Glyph, Set};
use crate::{rule, set};

/// How many names a program can use.
pub const NAMES: usize = 16;
/// How deep blocks can be nested.
pub const BLOCKS: usize = 9;
/// How deep parentheses can be nested.
pub const PARENS: usize = 6;
/// How many calls can be active.
const CALLS: usize = 48;
/// How many glyphs of the program after an instruction can run together with it.
const AT_ONCE: usize = 12;
/// Where the instructions that run start.
const HOT_BLOCK: usize = 38;
/// How many lines a program can print.
pub const MAX_LINES: usize = 512;
/// How many things a function can keep.
const FRAME_OBJECTS: usize = 16;

/// Where an instruction can find or leave a value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Tag {
    Name(usize),
    /// Where the `for` at this depth ends.
    Limit(usize),
    /// The left side of an operator, while its right side is worked out. No two that are in use have the same number.
    Pending(usize),
    /// The right side, once it has been.
    Right,
}

/// How many operators can wait for their right side at each depth of parentheses.
pub const PENDING_PER_DEPTH: usize = 4;
pub const PENDING: usize = (PARENS + 1) * PENDING_PER_DEPTH;
const TAGS: usize = NAMES + BLOCKS + PENDING + 1;

impl Tag {
    fn index(self) -> usize {
        match self {
            Tag::Name(index) => index,
            Tag::Limit(depth) => NAMES + depth,
            Tag::Pending(index) => NAMES + BLOCKS + index,
            Tag::Right => NAMES + BLOCKS + PENDING,
        }
    }

    fn all() -> impl Iterator<Item = Tag> {
        (0..NAMES)
            .map(Tag::Name)
            .chain((0..BLOCKS).map(Tag::Limit))
            .chain((0..PENDING).map(Tag::Pending))
            .chain([Tag::Right])
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Code {
    Load(Tag),
    /// The number comes after the instruction.
    LoadNumber,
    Store(Tag),
    Increment(usize),
    Op(Op, Tag),
    OpNumber(Op),
    Negate,
    Not,
    /// Goes past the next `Else` or `End` of its depth.
    IfFalse(usize),
    /// Goes past `End`. This is also where `IfFalse` can go.
    Else(usize),
    /// Goes past `Decided` when the left side of `&&` or `||` settles it.
    And(usize),
    Or(usize),
    /// Leaves a loop.
    ExitIfFalse(usize),
    Break(usize),
    Continue(usize),
    /// Goes to the start of a loop. One without a condition also has to check if the program panicked.
    Back(usize, bool),
    /// Goes past a function that is only being defined.
    Skip,
    Parameter(usize),
    Begin(usize),
    Argument,
    Call(usize, usize),
    Return,
    /// Adds one to where a `for` over an array is.
    NextItem(usize),
    Absolute,
    /// Keeps the accumulator as an index, for `LoadAside`, `PutItem` and `SwapItems`.
    Aside,
    /// Makes an empty array.
    NewArray(usize),
    /// Adds the accumulator to the end of an array.
    Push(usize),
    /// Repeats the only item of an array until there are as many as the accumulator says.
    Fill(usize),
    /// Replaces the accumulator with the item it is the index of.
    Index(usize),
    LoadAside(usize),
    PutItem(usize),
    /// Swaps the item at the index that was put aside with the one that the accumulator is the index of.
    SwapItems(usize),
    Length(usize),
    /// Replaces the accumulator with whether it is the index of an item.
    HasItem(usize),
    PrintString(usize),
    Print,
    NewLine,
    Halt,

    // these are only places to go to
    End(usize),
    Decided(usize),
    LoopStart(usize),
    LoopNext(usize),
    LoopEnd(usize),
    Function(usize),
    FunctionEnd,
}

impl Code {
    pub fn is_label(self) -> bool {
        matches!(
            self,
            Code::End(_)
                | Code::Decided(_)
                | Code::LoopStart(_)
                | Code::LoopNext(_)
                | Code::LoopEnd(_)
                | Code::Function(_)
                | Code::FunctionEnd
        )
    }

    /// Every instruction and then every label. Ones that only differ by a name, a depth or an operator are in a row, so
    /// that adding to one gives another.
    fn all() -> Vec<Code> {
        let names = || (0..NAMES).map(Tag::Name);
        let depths = || 0..BLOCKS;
        let mut all = vec![
            Code::LoadNumber,
            Code::Negate,
            Code::Not,
            Code::Skip,
            Code::Argument,
            Code::Return,
        ];
        all.extend([Code::Print, Code::NewLine, Code::Halt, Code::Absolute, Code::Aside]);
        all.extend(Tag::all().map(Code::Load));
        all.extend(Tag::all().map(Code::Store));
        all.extend(Op::ALL.map(Code::OpNumber));
        all.extend(Op::ALL.map(|op| Code::Op(op, Tag::Right)));
        all.extend(
            Op::ALL
                .into_iter()
                .flat_map(|op| names().map(move |tag| Code::Op(op, tag))),
        );
        all.extend(
            [Op::Lt, Op::Le]
                .into_iter()
                .flat_map(|op| depths().map(move |depth| Code::Op(op, Tag::Limit(depth)))),
        );
        all.extend((0..NAMES).map(Code::Increment));
        all.extend((0..NAMES).map(Code::Parameter));
        let on_arrays = [
            Code::NewArray,
            Code::Push,
            Code::Fill,
            Code::Index,
            Code::LoadAside,
            Code::PutItem,
        ];
        for code in on_arrays
            .into_iter()
            .chain([Code::SwapItems, Code::Length, Code::HasItem])
        {
            all.extend((0..NAMES).map(code));
        }
        all.extend(depths().map(Code::NextItem));
        all.extend((0..NAMES).flat_map(|name| (0..PARENS).map(move |depth| Code::Call(name, depth))));
        all.extend((0..PARENS).map(Code::Begin));
        all.extend((0..PENDING).map(Code::And));
        all.extend((0..PENDING).map(Code::Or));
        for code in [
            Code::IfFalse,
            Code::Else,
            Code::ExitIfFalse,
            Code::Break,
            Code::Continue,
        ] {
            all.extend(depths().map(code));
        }
        all.extend(depths().map(|depth| Code::Back(depth, false)));
        all.extend(depths().map(|depth| Code::Back(depth, true)));
        all.extend((0..STRINGS).map(Code::PrintString));

        for label in [Code::End, Code::LoopNext, Code::LoopEnd, Code::LoopStart] {
            all.extend(depths().map(label));
        }
        all.extend((0..PENDING).map(Code::Decided));
        all.extend((0..NAMES).map(Code::Function));
        all.push(Code::FunctionEnd);
        all
    }
}

pub struct Vm {
    arrays: Arrays,
    seeking: Seeking,
    /// Part of a program that is over.
    dead: Glyph,
    codes: BTreeMap<Code, usize>,
    /// Every instruction and label. Moving code around adds an index to the first one.
    pub code: Family,
    hot: Family,
    pub tags: Family,
    /// Comes before the first instruction.
    pub entry: Glyph,
    /// Marks where the variables of the running function start, by how many calls there are.
    pub frames: Family,
    waiting_frames: Family,
    /// Counts the lines that were printed.
    pub lines: Family,
    /// Printing goes before this. Newer lines go before older ones.
    pub cursor: Glyph,
    /// Comes before what was printed on a line.
    pub line: Glyph,
    pub minus: Glyph,
    pub halted: Glyph,
    /// One sweep. Runs instructions until one goes back to something further left.
    pub run: Lookup,
    pub start: Lookup,
}

/// Glyphs that wait for the next sweep to get to something further left.
#[derive(Clone, Copy)]
struct Seeking {
    back: Family,
    calling: Family,
    returning: Family,
    /// Where each call goes on.
    resume: Family,
    /// Older calls at the same place.
    buried: Family,
}

struct Builder<'a> {
    gsub: &'a mut Gsub,
    cells: &'a Cells,
    codes: BTreeMap<Code, usize>,
    code: Family,
    hot: Family,
    tags: Family,
    frames: Family,
    waiting_frames: Family,
    arrays: Arrays,
    argument: Glyph,
    begun: Family,
    lines: Family,
    cursor: Glyph,
    line: Glyph,
    minus: Glyph,
    halted: Glyph,
    entry: Glyph,
    seeking: Seeking,
    /// Makes the instruction after a label or an instruction hot.
    heat: Lookup,
    cool: Lookup,
    /// Goes on with the next instruction.
    next: Lookup,
    after: Lookup,
    go_on: Lookup,
}

impl Vm {
    pub fn new(glyphs: &mut Glyphs, gsub: &mut Gsub, cells: &Cells) -> Self {
        let codes: BTreeMap<Code, usize> = Code::all()
            .into_iter()
            .enumerate()
            .map(|(index, code)| (code, index))
            .collect();
        let labels = codes.keys().filter(|code| code.is_label()).count();
        let instructions = codes.len() - labels;
        // every pass looks for the labels at the end of these and for the hot ones, so those are in blocks that the text
        // and most numbers are not in
        glyphs.skip_to_block(HOT_BLOCK, codes.len());
        let code = glyphs.marks("code", codes.len());
        let hot = glyphs.marks("hot", instructions);
        let calls = NAMES * PARENS;
        let [resume, calling] = [("resume", CALLS), ("calling", calls)].map(|(name, len)| glyphs.marks(name, len));
        let seeking = Seeking {
            resume,
            calling,
            back: glyphs.marks("back", 2 * BLOCKS),
            returning: glyphs.marks("returning", CALLS),
            buried: glyphs.marks("buried", CALLS),
        };

        let heat = gsub.shift("heat", vec![(code.range(0..instructions), code.distance_to(hot))]);
        let cool = gsub.shift("cool", vec![(hot.into(), hot.distance_to(code))]);
        let cold = code.range(0..instructions);
        let next = gsub.rules(
            "next",
            Some(cold.clone()),
            vec![rule![hot, cold.clone()].run(1, heat).run(0, cool)],
        );
        let after = gsub.rules("after", Some(cold.clone()), vec![rule![code, cold].run(1, heat)]);

        let mut builder = Builder {
            gsub,
            cells,
            codes,
            code,
            hot,
            tags: glyphs.marks("tag", TAGS),
            frames: glyphs.marks("frame", CALLS),
            waiting_frames: glyphs.marks("waiting frame", CALLS),
            arrays: Arrays::new(glyphs),
            argument: glyphs.mark("argument"),
            begun: glyphs.marks("begun call", PARENS),
            lines: glyphs.marks("lines", MAX_LINES),
            cursor: glyphs.mark("cursor"),
            line: glyphs.mark("line"),
            minus: glyphs.mark("minus"),
            halted: glyphs.mark("halted"),
            entry: glyphs.mark("entry"),
            seeking,
            heat,
            cool,
            next,
            after,
            go_on: after,
        };
        builder.go_on = builder.go_on();
        let halt = builder.halt();
        let run = builder.run(halt);
        let seek = builder.seek();
        let no_function = builder.no_function(halt);
        // HarfBuzz goes on as many glyphs further as the line got longer, and would not see the next instruction in this
        // sweep. So this runs the ones that follow as well. Calls have to wait, because a call that a sweep gets to twice
        // is one that found no function
        let not_calls = builder.all_hot(|code| !matches!(code, Code::Call(..)));
        let not_calls: Set = not_calls.into_iter().map(|(_, hot)| hot).collect();
        let program = set![code, cells.var.all()];
        let further: Vec<Lookup> = (1..=AT_ONCE)
            .map(|distance| {
                let row = std::iter::repeat_n(program.clone(), distance).chain([not_calls.clone()]);
                let rule = Rule::new(row).run(distance, run);
                builder.gsub.rules(format!("run {distance} further"), None, vec![rule])
            })
            .collect();
        let (seekers, calling) = (builder.seekers(), builder.seeking.calling);
        let run = builder.gsub.rules(
            "run or seek",
            None,
            vec![
                rule![hot].run(0, run).run_all(0, further),
                rule![seekers].run(0, seek),
                rule![calling].run(0, no_function),
            ],
        );
        let start = builder.after_entry();

        Self {
            code,
            hot,
            arrays: builder.arrays,
            seeking: builder.seeking,
            dead: glyphs.mark("dead"),
            tags: builder.tags,
            entry: builder.entry,
            frames: builder.frames,
            waiting_frames: builder.waiting_frames,
            lines: builder.lines,
            cursor: builder.cursor,
            line: builder.line,
            minus: builder.minus,
            halted: builder.halted,
            run,
            start,
            codes: builder.codes,
        }
    }

    pub fn glyph(&self, code: Code) -> Glyph {
        self.code.at(self.codes[&code])
    }

    /// The instruction, about to run.
    pub fn hot(&self, code: Code) -> Glyph {
        self.hot.at(self.codes[&code])
    }

    #[cfg(test)]
    pub fn describe(&self, glyph: Glyph) -> Option<String> {
        self.codes
            .keys()
            .find(|code| self.glyph(**code) == glyph)
            .map(|code| format!("{code:?}"))
    }

    /// Glyphs that `Cells::add` has to work on.
    pub fn addable(&self) -> Set {
        set![self.code, self.arrays.items, self.arrays.lengths, self.arrays.aside]
    }

    /// Takes a program that is over away. The instructions are before the mark for that, so they find out from the right.
    pub fn clean_up(&self, gsub: &mut Gsub, cells: &Cells) {
        let gone = self.dead;
        let code = set![self.code, self.seeking.resume, self.seeking.buried];
        let instructions = code.iter().map(|glyph| (glyph, gone)).collect();
        let over = set![self.halted, gone];
        let before = gsub.backwards("instructions are over", None, vec![(Some(over), instructions)]);
        gsub.pass(before);
        let numbers = cells.var.all();
        let more = set![numbers, self.arrays.all(), self.tags, self.frames, self.waiting_frames];
        let numbers = more.iter().map(|glyph| (glyph, [gone])).collect::<Vec<_>>();
        let end = gsub.replace("over", numbers);
        let after = vec![rule![more].back([set![self.halted, gone]]).run(0, end)];
        let after = gsub.rules("memory is over", None, after);
        gsub.pass(after);
        let delete = gsub.replace("take away", [(gone, [])]);
        gsub.pass(delete);
    }
}

impl Builder<'_> {
    fn glyph(&self, code: Code) -> Glyph {
        self.code.at(self.codes[&code])
    }

    fn hot(&self, code: Code) -> Glyph {
        assert!(!code.is_label(), "{code:?} cannot run");
        self.hot.at(self.codes[&code])
    }

    fn all_hot(&self, test: impl Fn(Code) -> bool) -> Vec<(Code, Glyph)> {
        self.codes
            .iter()
            .filter(|(code, _)| !code.is_label() && test(**code))
            .map(|(code, index)| (*code, self.hot.at(*index)))
            .collect()
    }

    fn insert_before(&mut self, name: &str, at: Glyph, inserted: Glyph) -> Lookup {
        self.gsub.replace(name, [(at, [inserted, at])])
    }

    fn put(&mut self, name: &str, from: impl Into<Set>, to: Glyph) -> Lookup {
        let from: Set = from.into();
        self.gsub
            .replace(name, from.iter().map(|glyph| (glyph, [to])).collect::<Vec<_>>())
    }

    fn head(&self) -> Set {
        self.cells.acc_head.into()
    }

    // ---- instructions -----------------------------------------------------------------------------------------------

    fn run(&mut self, halt: Lookup) -> Lookup {
        let mut rules = Vec::new();
        let next = self.next;
        let mut then_next = |codes: Vec<(Code, Glyph)>, lookup: Lookup| {
            for (_, hot) in codes {
                rules.push(rule![hot].run(0, lookup).run(0, next));
            }
        };

        let variables = self.variables();
        let is_variable = |code| {
            matches!(
                code,
                Code::Load(_) | Code::Store(_) | Code::Increment(_) | Code::NextItem(_) | Code::Op(..)
            )
        };
        then_next(self.all_hot(is_variable), variables);
        let numbers = self.numbers();
        then_next(
            self.all_hot(|code| matches!(code, Code::LoadNumber | Code::OpNumber(_))),
            numbers,
        );
        let accumulator = self.accumulator();
        let is_accumulator = |code| {
            matches!(
                code,
                Code::Negate | Code::Not | Code::Begin(_) | Code::Argument | Code::Print | Code::Absolute | Code::Aside
            )
        };
        then_next(self.all_hot(is_accumulator), accumulator);
        let parameters = self.parameters();
        then_next(self.all_hot(|code| matches!(code, Code::Parameter(_))), parameters);
        let output = self.output();
        then_next(
            self.all_hot(|code| matches!(code, Code::PrintString(_) | Code::NewLine)),
            output,
        );

        let on_arrays = self.arrays();
        let on_arrays: Vec<Rule> =
            // HarfBuzz gives up on a rule that adds many glyphs, so going on comes first
            on_arrays.into_iter().map(|(hot, action)| rule![hot, self.frames].run(0, next).run(1, action)).collect();
        let hot_arrays: Set = on_arrays
            .iter()
            .flat_map(|rule| rule.first().iter().collect::<Vec<_>>())
            .collect();
        let on_arrays = self.gsub.rules("arrays", Some(self.frames.into()), on_arrays);
        rules.push(rule![hot_arrays].run(0, on_arrays));

        // these decide what is next by themselves
        let branches = self.branches(halt);
        let calls = self.calls(halt);
        for (code, hot) in self.all_hot(|_| true) {
            match code {
                Code::IfFalse(_) | Code::Else(_) | Code::And(_) | Code::Or(_) | Code::ExitIfFalse(_) => {
                    rules.push(rule![hot].run(0, branches));
                }
                Code::Break(_) | Code::Continue(_) | Code::Skip => rules.push(rule![hot].run(0, branches)),
                Code::Back(..) | Code::Call(..) | Code::Return | Code::Halt => rules.push(rule![hot].run(0, calls)),
                _ => {}
            }
        }
        self.gsub.rules("run", None, rules)
    }

    /// Instructions that find a variable in the frame.
    fn variables(&mut self) -> Lookup {
        let head = self.head();
        let var = self.cells.var;
        let unset = self.cells.raise(self.gsub, Panic::Unset);
        let load = self.gsub.rules(
            "load from tag",
            None,
            vec![rule![self.tags, var.first()].run(1, self.cells.load)],
        );
        let ops: BTreeMap<Op, Lookup> = self
            .cells
            .ops
            .iter()
            .map(|(&op, &lookup)| {
                let rules = vec![rule![self.tags, var.first()].run(1, lookup)];
                (op, self.gsub.rules(format!("{op:?} from tag"), None, rules))
            })
            .collect();
        let increment = self.increment();
        let take = self.take();
        let drop = self.drop_object();

        let frames: Set = self.frames.into();
        let mut rules = Vec::new();
        for (code, hot) in self.all_hot(|code| {
            matches!(
                code,
                Code::Load(_) | Code::Store(_) | Code::Increment(_) | Code::NextItem(_) | Code::Op(..)
            )
        }) {
            let (tag, action) = match code {
                Code::Load(tag) => (tag, load),
                Code::Op(op, tag) => (tag, ops[&op]),
                Code::Increment(name) => (Tag::Name(name), increment),
                Code::NextItem(depth) => (Tag::Limit(depth), increment),
                Code::Store(tag) => (tag, take[tag.index()]),
                _ => unreachable!("only these were asked for"),
            };
            let tag: Set = self.tags.at(tag.index()).into();
            let in_frame = if matches!(code, Code::Store(_)) {
                vec![
                    rule![frames.clone(), tag.clone(), head.clone()]
                        .run(2, action)
                        .run(1, drop),
                    rule![frames.clone(), head.clone()].run(1, action),
                ]
            } else {
                vec![
                    rule![frames.clone(), tag.clone()].run(1, action),
                    rule![frames.clone(), head.clone()].run(1, unset),
                ]
            };
            let in_frame = {
                // nothing is stored after a panic, because the accumulator can be anything by then
                let filter = if matches!(code, Code::Store(_)) {
                    set![tag, head, self.cells.panics]
                } else {
                    set![tag, head]
                };
                self.gsub.rules(format!("{code:?}"), Some(filter), in_frame)
            };
            rules.push(rule![hot, frames.clone()].run(1, in_frame));
        }
        self.gsub.rules("variables", Some(frames), rules)
    }

    /// Turns the accumulator into a variable, and puts a new one after it. One lookup for each tag, and then one for
    /// arguments.
    fn take(&mut self) -> Vec<Lookup> {
        let Cells { acc, var, acc_head, .. } = *self.cells;
        let fresh = [acc_head, acc.small.at(0)];
        let numbers = (0..1000).map(|value| (acc.small.at(value), [&[var.small.at(value)], fresh.as_slice()].concat()));
        let specials = (0..SPECIALS).map(|special| {
            (
                acc.special(special),
                [&[var.special(special)], fresh.as_slice()].concat(),
            )
        });
        let small = self
            .gsub
            .replace("small to var", numbers.chain(specials).collect::<Vec<_>>());
        let lowest = (0..1000).map(|value| {
            (
                acc.groups[0].at(value),
                [&[var.groups[0].at(value)], fresh.as_slice()].concat(),
            )
        });
        let lowest = self.gsub.replace("lowest to var", lowest.collect::<Vec<_>>());
        let upper = self.gsub.shift("to var", acc.shifts_to(&var));

        let mut tags: Vec<Glyph> = self.tags.iter().collect();
        tags.push(self.argument);
        tags.into_iter()
            .map(|tag| {
                let name = self.gsub.replace("name", [(acc_head, [tag])]);
                let wide = Rule::new(self.cells.acc_cells())
                    .run(4, lowest)
                    .run(3, upper)
                    .run(2, upper)
                    .run(1, upper);
                let rules = vec![rule![acc_head, acc.small].run(1, small).run(0, name), wide.run(0, name)];
                self.gsub.rules("take acc", None, rules)
            })
            .collect()
    }

    /// Deletes a tag and its value.
    fn drop_object(&mut self) -> Lookup {
        let delete = self.cells.delete;
        let var = self.cells.var;
        let tag = set![self.tags, self.argument, self.begun];
        let forget = self.forget();
        let array = rule![self.arrays.names].run(0, forget);
        let wide = Rule::new(std::iter::once(tag.clone()).chain(var.wide()));
        let wide = (0..5).rev().fold(wide, |rule, position| rule.run(position, delete));
        let small = rule![tag, var.small].run(1, delete).run(0, delete);
        let begun = rule![self.begun].run(0, delete);
        self.gsub.rules("drop", None, vec![small, wide, begun, array])
    }

    fn increment(&mut self) -> Lookup {
        let var = self.cells.var;
        let wide_zero = var.wide_zero();
        let below = |family: Family| family.range(0..999);
        let mut up: Vec<Set> = var.groups.iter().map(|&group| below(group)).collect();
        up.push(below(var.small));
        up.push(var.top.range(0..TOP_ZERO + 3));
        let up = self.gsub.shift("up by one", vec![(Set::all(&up), 1)]);
        let to_zero = self
            .gsub
            .replace("back to zero", var.groups.map(|group| (group.at(999), [group.at(0)])));
        let to_wide = [wide_zero[0], wide_zero[1], var.groups[1].at(1), wide_zero[3]];
        let widen = self.gsub.replace("999 up by one", [(var.small.at(999), to_wide)]);

        let [top, upper, middle, low] = var.wide();
        let full = var.groups.map(|group| Set::from(group.at(999)));
        let tag: Set = self.tags.into();
        let overflow = self.cells.raise(self.gsub, Panic::Add);
        let overflow = self.gsub.rules(
            "increment overflows",
            Some(self.head()),
            vec![rule![tag, self.head()].run(1, overflow)],
        );
        let most = [
            var.top.at(TOP_ZERO + 2),
            var.groups[2].at(147),
            var.groups[1].at(483),
            var.groups[0].at(647),
        ];
        self.gsub.rules(
            "increment",
            None,
            vec![
                rule![tag, below(var.small)].run(1, up),
                rule![tag, var.small.at(999)].run(1, widen),
                rule![tag, most[0], most[1], most[2], most[3]].run(0, overflow),
                rule![tag, top, upper, middle, below(var.groups[0])].run(4, up),
                rule![tag, top, upper, below(var.groups[1]), low]
                    .run(4, to_zero)
                    .run(3, up),
                rule![tag, top, below(var.groups[2]), full[1], low]
                    .run(4, to_zero)
                    .run(3, to_zero)
                    .run(2, up),
                rule![tag, top, upper, middle, low]
                    .run(4, to_zero)
                    .run(3, to_zero)
                    .run(2, to_zero)
                    .run(1, up),
            ],
        )
    }

    /// Instructions with a number right after them.
    fn numbers(&mut self) -> Lookup {
        let first = self.cells.var.first();
        let mut rules = vec![rule![self.hot(Code::LoadNumber), first].run(1, self.cells.load)];
        for (&op, &lookup) in &self.cells.ops {
            rules.push(rule![self.hot(Code::OpNumber(op)), first].run(1, lookup));
        }
        self.gsub.rules("numbers", None, rules)
    }

    /// Instructions that only need the accumulator.
    fn accumulator(&mut self) -> Lookup {
        let head = self.head();
        let panics: Set = self.cells.panics.into();
        let print = self.print();
        let take_argument = *self.take().last().expect("arguments come last");
        let mut rules = vec![
            rule![self.hot(Code::Negate), head].run(1, self.cells.negate),
            rule![self.hot(Code::Not), head].run(1, self.cells.not),
            rule![self.hot(Code::Argument), head].run(1, take_argument),
            rule![self.hot(Code::Print), head].run(1, print),
        ];
        let aside = self.put_aside();
        rules.push(rule![self.hot(Code::Aside), head].run(1, aside));
        let is_negative = rule![self.cells.acc_head, self.cells.acc.top.range(0..TOP_ZERO)].run(0, self.cells.negate);
        let absolute = self.gsub.rules("absolute", None, vec![is_negative]);
        rules.push(rule![self.hot(Code::Absolute), head].run(1, absolute));
        for depth in 0..PARENS {
            let begin = self.insert_before("begin call", self.cells.acc_head, self.begun.at(depth));
            rules.push(rule![self.hot(Code::Begin(depth)), head].run(1, begin));
        }
        self.gsub.rules("accumulator", Some(set![head, panics]), rules)
    }

    // ---- output -----------------------------------------------------------------------------------------------------

    /// Puts a zero before the cursor, adds the accumulator to it, and turns that into output.
    fn print(&mut self) -> Lookup {
        let Cells { acc, out, acc_head, .. } = *self.cells;
        let cursor: Set = self.cursor.into();
        let to_cursor = Some(cursor.clone());
        let sum = self.cells.sum;
        let space = self.insert_before("space for output", self.cursor, sum.at(0));
        let add = self.cells.add_to_next(self.gsub, "value to print", sum, Amount::Value);
        let mut copy = |from: Family, to: Family, name: &str| {
            let to_output = self
                .gsub
                .shift("to output", vec![(sum.range(0..1000), sum.distance_to(to))]);
            let [to_digit, back] = self.cells.as_digit(self.gsub, from);
            let rule = rule![from, cursor]
                .run(1, space)
                .run(0, to_digit)
                .run(0, add)
                .run(0, back)
                .run(1, to_output);
            self.gsub.rules(format!("print {name}"), to_cursor.clone(), vec![rule])
        };
        let small = copy(acc.small, out.small, "small");
        let groups = [0, 1, 2].map(|group| copy(acc.groups[group], out.groups[group], "group"));
        let top = (0..3)
            .map(|value| {
                let to = out.top.at(TOP_ZERO + value);
                let insert = self.insert_before("print top digit", self.cursor, to);
                rule![acc.top.at(TOP_ZERO + value), cursor].run(1, insert)
            })
            .collect();
        let top = self.gsub.rules("print top", to_cursor.clone(), top);
        let specials = (0..SPECIALS)
            .map(|special| {
                let insert = self.insert_before("print special", self.cursor, out.special(special));
                rule![acc.special(special), cursor].run(1, insert)
            })
            .collect();
        let specials = self.gsub.rules("print specials", to_cursor.clone(), specials);
        let minus = self.insert_before("minus", self.cursor, self.minus);
        let minus = self
            .gsub
            .rules("print minus", to_cursor, vec![rule![acc_head, cursor].run(1, minus)]);

        let positive = Rule::new(self.cells.acc_cells())
            .run(1, top)
            .run(2, groups[2])
            .run(3, groups[1])
            .run(4, groups[0]);
        let print = self.gsub.declare("print");
        let rules = vec![
            rule![acc_head, acc.number()].run(1, small),
            rule![acc_head, acc.any_special()].run(1, specials),
            rule![acc_head, acc.top.range(0..TOP_ZERO)]
                .run(0, minus)
                .run(0, self.cells.magnitude)
                .run(0, self.cells.narrow)
                .run(0, print),
            positive,
        ];
        self.gsub.define(print, None, rules);
        print
    }

    fn output(&mut self) -> Lookup {
        let (cursor, line, lines) = (self.cursor, self.line, self.lines);
        let mut rules = Vec::new();
        for string in 0..STRINGS {
            let insert = self.insert_before(
                "print string",
                cursor,
                self.cells.out.special(string + crate::cells::STRING),
            );
            rules.push(rule![self.hot(Code::PrintString(string)), lines, cursor].run(2, insert));
        }
        // the next line goes before this one, which keeps printing as quick as it was at first
        let break_line = self.gsub.replace(
            "new line",
            (0..MAX_LINES - 2)
                .map(|count| (lines.at(count), [lines.at(count + 1), cursor, line]))
                .collect::<Vec<_>>(),
        );
        // the last line is for the message
        let raise = self.cells.raise(self.gsub, Panic::Lines);
        let filter = Some(set![self.cells.panics, self.head()]);
        let raise = self.gsub.rules(
            "too many lines",
            filter,
            vec![rule![self.hot, self.head()].run(1, raise)],
        );
        rules.push(rule![self.hot(Code::NewLine), lines.at(MAX_LINES - 2)].run(0, raise));
        rules.push(
            rule![self.hot(Code::NewLine), lines, cursor]
                .run(2, self.cells.delete)
                .run(1, break_line),
        );
        let filter = set![self.cells.panics, lines, cursor];
        self.gsub.rules("output", Some(filter), rules)
    }

    // ---- jumps ------------------------------------------------------------------------------------------------------

    /// Everything that goes further to the right.
    fn branches(&mut self, halt: Lookup) -> Lookup {
        let jump = |builder: &mut Self, code: Code| {
            let targets = match code {
                Code::IfFalse(depth) => vec![Code::Else(depth), Code::End(depth)],
                Code::Else(depth) => vec![Code::End(depth)],
                Code::And(index) | Code::Or(index) => vec![Code::Decided(index)],
                Code::ExitIfFalse(depth) | Code::Break(depth) => vec![Code::LoopEnd(depth)],
                Code::Continue(depth) => vec![Code::LoopNext(depth)],
                Code::Skip => vec![Code::FunctionEnd],
                _ => unreachable!("{code:?} does not go to the right"),
            };
            let targets: Set = targets.into_iter().map(|target| builder.glyph(target)).collect();
            let rule = rule![builder.hot(code), targets.clone()]
                .run(1, builder.after)
                .run(0, builder.cool);
            builder.gsub.rules(format!("jump {code:?}"), Some(targets), vec![rule])
        };
        let acc = self.cells.acc;
        let [no, yes] = [crate::cells::FALSE, crate::cells::TRUE].map(|value| Set::from(acc.special(value)));
        let mismatch = self.cells.raise(self.gsub, Panic::Types);
        let mismatch = self.gsub.rules(
            "not a bool",
            Some(self.head()),
            vec![rule![self.hot, self.head()].run(1, mismatch)],
        );

        let mut always = Vec::new();
        let mut rules = Vec::new();
        for (code, hot) in self.all_hot(|_| true) {
            let jumps_on = match code {
                Code::IfFalse(_) | Code::And(_) | Code::ExitIfFalse(_) => &no,
                Code::Or(_) => &yes,
                Code::Else(_) | Code::Break(_) | Code::Continue(_) | Code::Skip => {
                    always.push(rule![hot].run(0, jump(self, code)));
                    continue;
                }
                _ => continue,
            };
            let goes_on = if jumps_on == &no { &yes } else { &no };
            rules.push(rule![hot, jumps_on].run(0, jump(self, code)));
            rules.push(rule![hot, goes_on].run(0, self.next));
            rules.push(rule![hot, self.cells.panics].run(0, halt));
            rules.push(rule![hot, self.cells.acc_first()].run(0, mismatch).run(0, self.next));
        }
        let filter = set![self.cells.acc_first(), self.cells.panics];
        let decide = self.gsub.rules("branch", Some(filter), rules);
        let conditional: Set = self
            .all_hot(|code| {
                matches!(
                    code,
                    Code::IfFalse(_) | Code::And(_) | Code::Or(_) | Code::ExitIfFalse(_)
                )
            })
            .into_iter()
            .map(|(_, hot)| hot)
            .collect();
        always.push(rule![conditional].run(0, decide));
        self.gsub.rules("jump", None, always)
    }

    /// The program is over: every label that sees this goes away, so that the sweeps that are left cost nothing.
    fn halt(&mut self) -> Lookup {
        let stop = self.frame_marks();
        let inserts: Vec<_> = stop.iter().map(|frame| (frame, [self.halted, frame])).collect();
        let insert = self.gsub.replace("halted", inserts);
        let halt = rule![self.hot, stop].run(1, insert).run(0, self.cool);
        self.gsub.rules("halt", Some(stop), vec![halt])
    }

    /// What goes to the left waits for the next sweep, which finds it when it gets to where it should go.
    fn calls(&mut self, halt: Lookup) -> Lookup {
        let panics: Set = self.cells.panics.into();
        let backs = self.codes[&Code::Back(0, false)];
        let back = self.gsub.shift(
            "go back",
            vec![(
                self.hot.range(backs..backs + 2 * BLOCKS),
                i32::from(self.seeking.back.at(0)) - i32::from(self.hot.at(backs)),
            )],
        );
        // nothing else in a `loop` has to look at the accumulator, so this has to notice that the program panicked
        let checked = self.gsub.rules(
            "go back unless it panicked",
            Some(set![panics, self.lines]),
            vec![
                rule![self.hot, self.lines].run(0, back),
                rule![self.hot, panics].run(0, halt),
            ],
        );
        let call = self.call();
        let give_back = self.give_back(halt);
        let leaves = |code| matches!(code, Code::Back(..) | Code::Call(..) | Code::Return | Code::Halt);
        let rules = self
            .all_hot(leaves)
            .into_iter()
            .map(|(code, hot)| {
                let action = match code {
                    Code::Back(_, false) => back,
                    Code::Back(_, true) => checked,
                    Code::Call(..) => call,
                    Code::Return => give_back,
                    _ => halt,
                };
                rule![hot].run(0, action)
            })
            .collect();
        self.gsub.rules("leave", None, rules)
    }

    fn call(&mut self) -> Lookup {
        let (frames, waiting) = (self.frames, self.waiting_frames);
        let too_deep = self.cells.raise(self.gsub, Panic::Depth);
        let too_deep = self.gsub.rules(
            "too deep",
            Some(self.head()),
            vec![rule![self.hot, self.head()].run(1, too_deep)],
        );

        // only the newest call that waits at a place can be seen
        let Seeking { resume, buried, .. } = self.seeking;
        let bury = self
            .gsub
            .shift("bury", vec![(resume.into(), resume.distance_to(buried))]);
        let bury = self
            .gsub
            .rules("bury older", None, vec![rule![self.hot, resume].run(1, bury)]);
        let mut stay = Vec::new();
        for level in 0..CALLS - 1 {
            let entries: Vec<_> = self
                .all_hot(|code| matches!(code, Code::Call(..)))
                .into_iter()
                .map(|(_, hot)| (hot, [hot, resume.at(level)]))
                .collect();
            let insert = self.gsub.replace("resume here", entries);
            stay.push(rule![self.hot, frames.at(level)].run(0, bury).run(0, insert));
        }
        stay.push(rule![self.hot, frames.at(CALLS - 1)].run(0, too_deep));
        let stay = self.gsub.rules("remember call", Some(frames.into()), stay);

        let wait = self
            .gsub
            .shift("frame waits", vec![(frames.into(), frames.distance_to(waiting))]);
        let open: Vec<Lookup> = (0..CALLS - 1)
            .map(|level| self.put("new frame", self.begun, frames.at(level + 1)))
            .collect();
        let enter: Vec<Lookup> = (0..PARENS)
            .map(|depth| {
                let begun: Set = self.begun.at(depth).into();
                let rules = (0..CALLS - 1)
                    .map(|level| rule![frames.at(level), begun].run(1, open[level]).run(0, wait))
                    .collect();
                self.gsub.rules("enter", Some(begun), rules)
            })
            .collect();
        let rules = enter
            .iter()
            .enumerate()
            .map(|(depth, &enter)| {
                let calls: Set = (0..NAMES).map(|name| self.hot(Code::Call(name, depth))).collect();
                rule![calls, frames].run(1, enter)
            })
            .collect();
        let enter = self.gsub.rules("enter frame", Some(frames.into()), rules);

        let first = self.codes[&Code::Call(0, 0)];
        let calling = self.seeking.calling;
        let calling = self.gsub.shift(
            "calling",
            vec![(
                self.hot.range(first..first + calling.len()),
                i32::from(calling.at(0)) - i32::from(self.hot.at(first)),
            )],
        );
        let stop = self.frame_marks();
        let rules = (0..NAMES)
            .map(|name| {
                let calls: Set = (0..PARENS).map(|depth| self.hot(Code::Call(name, depth))).collect();
                let target: Set = self.glyph(Code::Function(name)).into();
                let rules = vec![
                    rule![calls, target].run(1, self.after).run(0, self.cool),
                    rule![calls, stop].run(0, calling),
                ];
                let go = self.gsub.rules("to function", Some(set![target, stop]), rules);
                rule![calls].run(0, go)
            })
            .collect();
        let go = self.gsub.rules("to any function", None, rules);
        self.gsub.rules(
            "call",
            None,
            vec![rule![self.hot].run(0, stay).run(0, enter).run(0, go)],
        )
    }

    /// Goes on after a call that is over, from the glyph that marks its place.
    fn go_on(&mut self) -> Lookup {
        let Seeking { resume, buried, .. } = self.seeking;
        let cold = self.cold();
        let next = self.gsub.rules(
            "next after call",
            Some(cold.clone()),
            vec![rule![resume, cold].run(1, self.heat)],
        );
        let unbury = self
            .gsub
            .shift("unbury", vec![(buried.into(), buried.distance_to(resume))]);
        let unbury = self
            .gsub
            .rules("unbury older", None, vec![rule![resume, buried].run(1, unbury)]);
        self.gsub.rules(
            "go on after call",
            None,
            vec![rule![resume].run(0, next).run(0, unbury).run(0, self.cells.delete)],
        )
    }

    /// Returning. The result stays in the accumulator.
    fn give_back(&mut self, halt: Lookup) -> Lookup {
        let (frames, waiting, head) = (self.frames, self.waiting_frames, self.head());
        let drop = self.drop_object();
        let objects = set![self.tags, self.argument, self.begun, self.arrays.names];
        let clear = (0..=FRAME_OBJECTS)
            .map(|count| {
                let row = std::iter::once(Set::from(frames))
                    .chain(std::iter::repeat_n(objects.clone(), count))
                    .chain([head.clone()]);
                (1..=count)
                    .rev()
                    .fold(Rule::new(row), |rule, position| rule.run(position, drop))
                    .run(0, self.cells.delete)
            })
            .collect();
        let clear = self.gsub.rules("clear frame", Some(set![objects, head]), clear);

        let hot = self.hot(Code::Return);
        let restore = self
            .gsub
            .shift("frame goes on", vec![(waiting.into(), waiting.distance_to(frames))]);
        let stop = self.frame_marks();
        let mut rules = vec![rule![hot, frames.at(0)].run(0, halt)];
        for level in 0..CALLS - 1 {
            let waits: Set = waiting.at(level).into();
            let restore = self.gsub.rules(
                "restore frame",
                Some(waits.clone()),
                vec![rule![hot, waits].run(1, restore)],
            );
            let returning = self.put("returning", hot, self.seeking.returning.at(level));
            let resume: Set = self.seeking.resume.at(level).into();
            let go = self.gsub.rules(
                "to call",
                Some(set![resume, stop]),
                vec![
                    rule![hot, resume].run(1, self.go_on).run(0, self.cool),
                    rule![hot, stop].run(0, returning),
                ],
            );
            rules.push(
                rule![hot, frames.at(level + 1)]
                    .run(1, clear)
                    .run(0, restore)
                    .run(0, go),
            );
        }
        self.gsub.rules("return", Some(frames.into()), rules)
    }

    fn parameters(&mut self) -> Lookup {
        let frames: Set = self.frames.into();
        let head = self.head();
        let missing = self.cells.raise(self.gsub, Panic::Types);
        let mut rules = Vec::new();
        for name in 0..NAMES {
            let rename = self.put("name argument", self.argument, self.tags.at(Tag::Name(name).index()));
            let bind = vec![
                rule![frames, self.argument].run(1, rename),
                rule![frames, head].run(1, missing),
            ];
            let bind = self.gsub.rules("bind parameter", Some(set![self.argument, head]), bind);
            rules.push(rule![self.hot(Code::Parameter(name)), frames].run(1, bind));
        }
        self.gsub.rules("parameters", Some(frames), rules)
    }

    fn frame_marks(&self) -> Set {
        set![self.frames, self.waiting_frames]
    }

    fn cold(&self) -> Set {
        self.code.range(0..self.hot.len())
    }

    /// Places that something further right can want to go to.
    fn seekers(&self) -> Set {
        let labels = self
            .codes
            .iter()
            .filter(|(code, _)| matches!(code, Code::LoopStart(_) | Code::Function(_)));
        let labels: Set = labels.map(|(_, &index)| self.code.at(index)).collect();
        set![labels, self.seeking.resume]
    }

    /// Finishes jumps to the left. Frames end the search, because everything that matters is before them.
    fn seek(&mut self) -> Lookup {
        let Seeking {
            back,
            calling,
            returning,
            resume,
            ..
        } = self.seeking;
        let stop = self.frame_marks();
        let first_back = self.glyph(Code::Back(0, false));
        let first_call = self.glyph(Code::Call(0, 0));
        let distance = |from: Family, to: Glyph| i32::from(to) - i32::from(from.at(0));
        let cold = self.gsub.shift(
            "cool jump",
            vec![
                (back.into(), distance(back, first_back)),
                (calling.into(), distance(calling, first_call)),
            ],
        );
        let cool_return = self.put("cool return", returning, self.glyph(Code::Return));

        let seekers = self.seekers();
        let mut rules = vec![rule![seekers, self.halted].run(0, self.cells.delete)];
        // loops one after the other have the same depth, and what a loop looks for is never past the next one
        let sought = set![back, calling, returning, self.halted, stop];
        let mut any = Vec::new();
        for depth in 0..BLOCKS {
            let start = self.glyph(Code::LoopStart(depth));
            let both = set![back.at(depth), back.at(BLOCKS + depth)];
            let rules = vec![
                rule![start, both].run(1, cold).run(0, self.after),
                rule![start, self.halted].run(0, self.cells.delete),
            ];
            let seek = self
                .gsub
                .rules(format!("seek loop {depth}"), Some(set![start, sought]), rules);
            any.push(rule![start].run(0, seek));
        }
        for name in 0..NAMES {
            let calls = calling.range(name * PARENS..(name + 1) * PARENS);
            rules.push(
                rule![self.glyph(Code::Function(name)), calls]
                    .run(1, cold)
                    .run(0, self.after),
            );
        }
        for level in 0..CALLS - 1 {
            rules.push(
                rule![resume.at(level), returning.at(level)]
                    .run(1, cool_return)
                    .run(0, self.go_on),
            );
        }
        let seek = self.gsub.rules("seek call", Some(sought), rules);
        any.push(rule![seekers].run(0, seek));
        self.gsub.rules("seek", None, any)
    }

    /// A call that is still waiting when a sweep gets to it has no function to go to.
    fn no_function(&mut self, halt: Lookup) -> Lookup {
        let calling: Set = self.seeking.calling.into();
        let unknown = self.cells.raise(self.gsub, Panic::Function);
        let raise = vec![rule![calling, self.head()].run(1, unknown)];
        let raise = self.gsub.rules("no such function", Some(self.head()), raise);
        let to_hot = self.put("stop at call", calling.clone(), self.hot(Code::Halt));
        self.gsub.rules(
            "unknown function",
            None,
            vec![rule![calling].run(0, raise).run(0, to_hot).run(0, halt)],
        )
    }

    /// Makes the first instruction hot.
    fn after_entry(&mut self) -> Lookup {
        let cold = self.cold();
        self.gsub.rules(
            "start",
            Some(set![self.entry, cold]),
            vec![rule![self.entry, cold].run(1, self.heat)],
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cells::STRING;
    use crate::testing::{Bench, Shown};

    const SWEEPS: usize = 250;

    #[derive(Clone, Copy)]
    enum Part {
        Do(Code),
        Number(i32),
    }

    struct Machine {
        bench: Bench,
        cells: Cells,
        vm: Vm,
    }

    impl Machine {
        fn new() -> Self {
            let mut glyphs = Glyphs::default();
            let mut gsub = Gsub::default();
            glyphs.base("space");
            let cells = Cells::new(&mut glyphs, &mut gsub);
            let vm = Vm::new(&mut glyphs, &mut gsub, &cells);
            cells.finish(&glyphs, &mut gsub, &Set::default());
            gsub.pass(vm.start);
            for _ in 0..SWEEPS {
                gsub.pass(vm.run);
            }
            Self {
                bench: Bench::new(&glyphs, &gsub),
                cells,
                vm,
            }
        }

        fn run(&self, name: &str, parts: &[Part]) -> String {
            let mut line = vec![self.vm.entry];
            for part in parts {
                match part {
                    Part::Do(code) => line.push(self.vm.glyph(*code)),
                    Part::Number(number) => line.extend(self.cells.var.encode(Shown::Number((*number).into()))),
                }
            }
            line.push(self.vm.frames.at(0));
            line.extend([
                self.cells.acc_head,
                self.cells.acc.small.at(0),
                self.vm.lines.at(0),
                self.vm.cursor,
            ]);
            let (after, operations) = self.bench.run(&line);
            println!("{name}: {operations} operations");
            if std::env::var("PROFILE").is_ok_and(|wanted| wanted == name) {
                self.bench.profile();
            }
            if std::env::var("SHOW").is_ok() {
                println!("{}", self.bench.show(&after));
            }

            let mut shown = Vec::new();
            let start = after
                .iter()
                .position(|&glyph| Set::from(self.vm.lines).contains(glyph))
                .expect("a line counter");
            for printed in after[start + 1..].split(|&glyph| glyph == self.vm.line) {
                let mut text = String::new();
                let mut at = 0;
                while at < printed.len() {
                    let is_wide = Set::from(self.cells.out.top).contains(printed[at]);
                    let len = if is_wide { 4 } else { 1 };
                    match self.cells.out.decode(&printed[at..at + len]) {
                        _ if printed[at] == self.vm.minus => text.push('-'),
                        _ if printed[at] == self.vm.cursor => text.push('|'),
                        Some(Shown::Number(number)) => text += &number.to_string(),
                        Some(Shown::Special(special)) if special < STRING => text += ["false", "true", "()"][special],
                        Some(Shown::Special(special)) => text += &format!("${}", special - STRING),
                        None => text += "?",
                    }
                    at += len;
                }
                shown.push(text);
            }
            // the newest line comes first, and only text that is not finished can still have a cursor
            if shown.first().is_some_and(|line| line == "|") {
                shown.remove(0);
            }
            shown.reverse();
            for (panic, message) in Panic::ALL {
                if after.contains(&self.cells.panics.at(panic as usize)) {
                    shown.push(message.to_owned());
                }
            }
            shown.join("\n")
        }
    }

    #[test]
    #[rustfmt::skip]
    fn programs_run() {
        use Code::{Op as Apply, *};
        use crate::cells::Op;
        use Part::{Do, Number};
        let machine = Machine::new();
        let [first, second, third] = [0, 1, 2].map(Tag::Name);

        let count = [
            Do(LoadNumber), Number(998), Do(Store(first)),
            Do(LoopStart(0)), Do(Load(first)), Do(OpNumber(Op::Le)), Number(1001), Do(ExitIfFalse(0)),
            Do(PrintString(3)), Do(Load(first)), Do(Print), Do(NewLine), Do(Increment(0)), Do(Back(0, false)), Do(LoopEnd(0)),
            Do(LoadNumber), Number(-5), Do(Print), Do(Apply(Op::Lt, first)), Do(Print), Do(NewLine), Do(Halt),
        ];
        assert_eq!(machine.run("count", &count), "$3998\n$3999\n$31000\n$31001\n-5true");

        let factorial = |of: i32| {
            [
                Do(Skip), Do(Function(4)), Do(Parameter(0)), Do(Load(first)), Do(OpNumber(Op::Le)), Number(1), Do(IfFalse(1)),
                Do(LoadNumber), Number(1), Do(Return), Do(End(1)),
                Do(Load(first)), Do(Store(Tag::Pending(0))), Do(Begin(0)), Do(Load(first)), Do(OpNumber(Op::Sub)), Number(1),
                Do(Argument), Do(Call(4, 0)), Do(Store(Tag::Right)), Do(Load(Tag::Pending(0))), Do(Apply(Op::Mul, Tag::Right)),
                Do(Return), Do(FunctionEnd),
                Do(Begin(0)), Do(LoadNumber), Number(of), Do(Argument), Do(Call(4, 0)), Do(Print), Do(NewLine), Do(Halt),
            ]
        };
        assert_eq!(machine.run("factorial 10", &factorial(10)), "3628800");
        assert_eq!(machine.run("factorial 13", &factorial(13)), Panic::ALL[Panic::Mul as usize].1);
        assert_eq!(machine.run("factorial 60", &factorial(60)), Panic::ALL[Panic::Depth as usize].1);

        // main comes first, calls itself through another function, and one of them is not there
        let calls = |missing: usize| {
            [
                Do(Begin(0)), Do(LoadNumber), Number(3), Do(Argument), Do(Call(2, 0)), Do(NewLine), Do(Halt),
                Do(Function(2)), Do(Parameter(1)), Do(Load(second)), Do(Print), Do(Begin(1)), Do(Load(second)), Do(Argument),
                Do(Call(missing, 1)), Do(PrintString(1)), Do(Return), Do(FunctionEnd),
                Do(Function(3)), Do(Parameter(0)), Do(Load(first)), Do(OpNumber(Op::Gt)), Number(0), Do(IfFalse(0)), Do(Begin(0)), Do(Load(first)),
                Do(OpNumber(Op::Sub)), Number(1), Do(Argument), Do(Call(2, 0)), Do(End(0)), Do(Return), Do(FunctionEnd),
            ]
        };
        assert_eq!(machine.run("calls", &calls(3)), "3210$1$1$1$1");
        assert_eq!(machine.run("no function", &calls(5)), format!("3|\n{}", Panic::ALL[Panic::Function as usize].1));

        let forever = [
            Do(LoadNumber), Number(1), Do(Store(first)), Do(LoopStart(1)), Do(Load(first)), Do(OpNumber(Op::Mul)), Number(2), Do(Store(first)),
            Do(Back(1, true)), Do(Halt),
        ];
        assert_eq!(machine.run("forever", &forever), Panic::ALL[Panic::Mul as usize].1);

        let branches = [
            Do(LoadNumber), Number(7), Do(Store(third)),
            Do(Load(third)), Do(OpNumber(Op::Eq)), Number(7), Do(And(3)), Do(Load(third)), Do(OpNumber(Op::Gt)), Number(9),
            Do(Decided(3)), Do(IfFalse(1)), Do(PrintString(0)), Do(Else(1)), Do(PrintString(1)), Do(End(1)),
            Do(Load(third)), Do(OpNumber(Op::Eq)), Number(7), Do(Or(3)), Do(LoadNumber), Number(0), Do(OpNumber(Op::Div)), Number(0),
            Do(Decided(3)), Do(IfFalse(1)), Do(PrintString(2)), Do(End(1)), Do(NewLine),
            Do(Load(second)), Do(Print), Do(NewLine), Do(Halt),
        ];
        assert_eq!(machine.run("branches", &branches), format!("$1$2\n|\n{}", Panic::ALL[Panic::Unset as usize].1).replace("|\n", ""));
    }
}
