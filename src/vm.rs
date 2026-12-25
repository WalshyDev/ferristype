//! The machine that runs compiled programs.
//!
//! The end of the line is its memory:
//!
//!     entry, instructions, frame, variables, accumulator, wall, line counter, output
//!
//! One instruction is hot. The lookup that runs instructions sweeps over the line from left to right like any other, and each
//! instruction runs the next one, which is right after it. Only a jump leaves a mark, on the instruction that it goes to. So
//! code without jumps takes one sweep, and only going back to the start of a loop needs another.
//!
//! A variable is a tag and a value after it. Storing the accumulator puts a tag in front of it and starts a new one, so
//! nothing has to be copied. Calls put a new frame marker behind everything, and lookups for variables start there.

mod arrays;

use std::collections::BTreeMap;

use arrays::Arrays;

use crate::cells::{Amount, Cells, DONE, Op, Panic, SPECIALS, STRINGS, TOP_ZERO, UNIT};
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
/// How many instructions can run one after the other in one go. Each one runs inside of the one before it, and HarfBuzz
/// has a limit for how deep that can go.
const CHAIN: usize = 9;
/// How many turns of a loop run inside of each other.
const TURNS: usize = 6;
/// How many times a far sweep does that many turns as many times again.
const DRIVES: usize = 3;
/// How many loops can follow each other at a depth before going back to the last one takes another sweep.
const LOOPS_IN_A_ROW: usize = 8;
/// Where the labels start, and the instructions after them. The text and most numbers are not in the block of the labels,
/// which every pass looks for.
pub const LABELS_BLOCK: usize = 45;
/// How many lines a program can print.
pub const MAX_LINES: usize = 512;
/// How many things that a function keeps one rule takes away.
const FRAME_OBJECTS: usize = 8;
/// How many names can be on both sides of an instruction that does something with two.
pub const PAIRED: usize = 8;

/// The numbers that go to the operand on the way to a variable. Any other one takes a trip of its own.
const ONE_TRIP: [usize; 24] = [
    0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 15, 16, 20, 24, 25, 32, 50, 60, 64, 100,
];

/// What goes in the output around a value, until it is known how long that is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    // these make something wider, and come before it
    PadLeft(usize),
    PadZeros(usize),
    /// Only for numbers.
    PadNumber(usize),
    // these come after it
    PadRight(usize),
    /// Only for what is not a number.
    PadText(usize),
    QuoteBefore,
    QuoteAfter,
    Separator,
    /// The ends of an array, or of a tuple.
    Open(bool),
    Close(bool),
}

/// The most that something can be made wider to.
pub const WIDEST_PAD: usize = 20;
const MARKS: usize = 5 * WIDEST_PAD + 7;

impl Mark {
    pub fn index(self) -> usize {
        let pad = |kind: usize, width: usize| kind * WIDEST_PAD + width - 1;
        let others = 5 * WIDEST_PAD;
        match self {
            Mark::PadLeft(width) => pad(0, width),
            Mark::PadZeros(width) => pad(1, width),
            Mark::PadNumber(width) => pad(2, width),
            Mark::PadRight(width) => pad(3, width),
            Mark::PadText(width) => pad(4, width),
            Mark::QuoteBefore => others,
            Mark::QuoteAfter => others + 1,
            Mark::Separator => others + 2,
            Mark::Open(is_tuple) => others + 3 + usize::from(is_tuple),
            Mark::Close(is_tuple) => others + 5 + usize::from(is_tuple),
        }
    }
}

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
pub const PENDING_PER_DEPTH: usize = 5;
pub const PENDING: usize = (PARENS + 1) * PENDING_PER_DEPTH;
const TAGS: usize = NAMES + BLOCKS + PENDING + 1;
/// Where the first part of a tuple waits.
pub const FIRST_PART: usize = PENDING_PER_DEPTH + 3;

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
    /// Loads the first name, and does something to it with the second one.
    LoadOp(Op, usize, usize),
    /// The accumulator is the right side of an operation, and the left side is pending.
    OpPending(Op, usize),
    /// Changes a variable by the number after the instruction.
    Into(Op, usize),
    /// Loads a name, and does something to it with the number after the instruction.
    LoadThen(Op, usize),
    /// Stores a part of a tuple.
    TakePart(usize),
    /// Takes a variable off the accumulator, which can be more than fits in an `i32`.
    Distance(usize),
    Negate,
    Not,
    /// Goes past the next `Else` or `End` of its depth.
    IfFalse(usize),
    /// `IfFalse` right after comparing to zero.
    IfZero(usize),
    IfNonzero(usize),
    /// Goes past `End`. This is also where `IfFalse` can go.
    Else(usize),
    /// Goes past `Decided` when the left side of `&&` or `||` settles it.
    And(usize),
    Or(usize),
    /// Leaves a loop.
    ExitIfFalse(usize),
    ExitIfZero(usize),
    ExitIfNonzero(usize),
    /// Goes past a `for` if there is nothing between its ends, and leaves how many turns come after the first one. The end
    /// can be part of it.
    ExitIfEmpty(usize, bool),
    /// Counts the turns that are left down and the name up, or leaves the loop.
    Step(usize, usize),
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
    /// The same, for a tuple.
    NewTuple(usize),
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
    PrintStringLine(usize),
    /// Leaves a [`Mark`] in the output.
    PrintMark(usize),
    PrintName(usize),
    PrintNameLine(usize),
    Print,
    PrintLine,
    NewLine,
    Halt,

    // these are only places to go to
    End(usize),
    Decided(usize),
    LoopStart(usize),
    Function(usize),
    FunctionEnd,
}

impl Code {
    pub fn is_label(self) -> bool {
        matches!(
            self,
            Code::End(_) | Code::Decided(_) | Code::LoopStart(_) | Code::Function(_) | Code::FunctionEnd
        )
    }

    /// Instructions that need nothing but variables and the accumulator.
    fn is_on_variables(self) -> bool {
        matches!(
            self,
            Code::Load(_)
                | Code::Store(_)
                | Code::Op(..)
                | Code::Increment(_)
                | Code::NextItem(_)
                | Code::Distance(_)
                | Code::Step(..)
                | Code::LoadOp(..)
                | Code::OpPending(..)
                | Code::TakePart(_)
                | Code::PrintName(_)
                | Code::PrintNameLine(_)
        )
    }

    fn is_on_accumulator(self) -> bool {
        matches!(
            self,
            Code::Negate
                | Code::Not
                | Code::Begin(_)
                | Code::Argument
                | Code::Print
                | Code::PrintLine
                | Code::Absolute
                | Code::Aside
        )
    }

    /// Every label and then every instruction. Ones that only differ by a name, a depth or an operator are in a row, so
    /// that adding to one gives another.
    fn all() -> Vec<Code> {
        let names = || (0..NAMES).map(Tag::Name);
        let depths = || 0..BLOCKS;
        let mut all = Vec::new();
        for label in [Code::End, Code::LoopStart] {
            all.extend(depths().map(label));
        }
        all.extend((0..PENDING).map(Code::Decided));
        all.extend((0..NAMES).map(Code::Function));
        all.push(Code::FunctionEnd);

        all.extend([
            Code::LoadNumber,
            Code::Negate,
            Code::Not,
            Code::Skip,
            Code::Argument,
            Code::Return,
        ]);
        all.extend([
            Code::Print,
            Code::PrintLine,
            Code::NewLine,
            Code::Halt,
            Code::Absolute,
            Code::Aside,
        ]);
        all.extend(Tag::all().map(Code::Load));
        all.extend(Tag::all().map(Code::Store));
        all.extend(Op::ALL.map(Code::OpNumber));
        all.extend(Op::ALL.map(|op| Code::Op(op, Tag::Right)));
        all.extend(
            Op::ALL
                .into_iter()
                .flat_map(|op| names().map(move |tag| Code::Op(op, tag))),
        );
        for op in Op::ALL {
            let pairs = (0..PAIRED).flat_map(|left| (0..PAIRED).map(move |right| (left, right)));
            all.extend(pairs.map(|(left, right)| Code::LoadOp(op, left, right)));
            all.extend((0..PENDING).map(|index| Code::OpPending(op, index)));
            all.extend((0..NAMES).map(|name| Code::LoadThen(op, name)));
        }
        for op in Op::ARITHMETIC {
            all.extend((0..NAMES).map(|name| Code::Into(op, name)));
        }
        all.extend((0..NAMES).map(Code::TakePart));
        all.extend((0..NAMES).map(Code::Distance));
        all.extend(depths().flat_map(|depth| (0..NAMES).map(move |name| Code::Step(depth, name))));
        all.extend((0..NAMES).map(Code::Increment));
        all.extend((0..NAMES).map(Code::Parameter));
        let on_arrays = [
            Code::NewArray,
            Code::NewTuple,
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
            Code::IfZero,
            Code::IfNonzero,
            Code::Else,
            Code::ExitIfFalse,
            Code::ExitIfZero,
            Code::ExitIfNonzero,
            Code::Break,
            Code::Continue,
        ] {
            all.extend(depths().map(code));
        }
        all.extend(depths().map(|depth| Code::Back(depth, false)));
        all.extend(depths().map(|depth| Code::Back(depth, true)));
        all.extend(depths().map(|depth| Code::ExitIfEmpty(depth, false)));
        all.extend(depths().map(|depth| Code::ExitIfEmpty(depth, true)));
        all.extend((0..STRINGS).map(Code::PrintString));
        all.extend((0..STRINGS).map(Code::PrintStringLine));
        all.extend((0..MARKS).map(Code::PrintMark));
        all.extend((0..NAMES).map(Code::PrintName));
        all.extend((0..NAMES).map(Code::PrintNameLine));
        all
    }
}

/// The marks that most searches look for, and then the labels, which are the first codes.
///
/// HarfBuzz has a quick way to see if a glyph is in a set when all of the set is within 512 glyphs, and a slow one
/// otherwise. So these are all in a row, after the ones of [`Cells`].
#[derive(Clone, Copy)]
pub struct Marks {
    frames: Family,
    waiting_frames: Family,
    tags: Family,
    arrays: Family,
    argument: Glyph,
    begun: Family,
    halted: Glyph,
    calling: Family,
    back: Family,
    returning: Family,
    paused: Glyph,
    code: Family,
}

impl Marks {
    /// How many there are before the labels.
    pub const BEFORE_LABELS: usize =
        3 * CALLS + TAGS + NAMES + PARENS + NAMES * PARENS + 2 * BLOCKS + ["argument", "halted", "paused"].len();

    pub fn new(glyphs: &mut Glyphs) -> Self {
        Self {
            frames: glyphs.marks("frame", CALLS),
            waiting_frames: glyphs.marks("waiting frame", CALLS),
            tags: glyphs.marks("tag", TAGS),
            arrays: glyphs.marks("array", NAMES),
            argument: glyphs.mark("argument"),
            begun: glyphs.marks("begun call", PARENS),
            halted: glyphs.mark("halted"),
            calling: glyphs.marks("calling", NAMES * PARENS),
            back: glyphs.marks("back", 2 * BLOCKS),
            returning: glyphs.marks("returning", CALLS),
            paused: glyphs.mark("paused"),
            code: glyphs.marks("code", Code::all().len()),
        }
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
    pub marks: Family,
    pub halted: Glyph,
    /// One sweep. Runs instructions until one goes back to something further left than the loop it is in.
    pub run: Lookup,
    /// A sweep that runs many times as much, but pays for the way from the start of the program every time.
    pub run_far: Lookup,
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
    /// Comes before the instruction that the next go starts with. Every sweep looks for this at every glyph, and that is
    /// much quicker for one glyph than for all the ones that an instruction can be.
    paused: Glyph,
    spent: Glyph,
    /// The instruction that fills an array, after that.
    filled: Family,
}

/// What happens where something went back to.
struct Steps {
    cool: Lookup,
    cool_return: Lookup,
    /// Runs what is after a label.
    enter: Lookup,
}

struct Builder<'a> {
    gsub: &'a mut Gsub,
    cells: &'a Cells,
    codes: BTreeMap<Code, usize>,
    code: Family,
    /// The instructions, without the labels before them.
    hot: Family,
    /// The instruction that a jump goes to, until it runs.
    target: Family,
    tags: Family,
    frames: Family,
    waiting_frames: Family,
    arrays: Arrays,
    argument: Glyph,
    begun: Family,
    lines: Family,
    marks: Family,
    cursor: Glyph,
    line: Glyph,
    minus: Glyph,
    halted: Glyph,
    entry: Glyph,
    seeking: Seeking,
    /// Makes an instruction the target of a jump.
    aim: Lookup,
    /// Pauses right after an instruction or a label. The mark for that always goes after something, because Core Text only
    /// gets the place of a glyph back that was taken away if the glyph before it turns into more.
    pause: Lookup,
    after: Lookup,
    go_on: Lookup,
}

/// What an instruction does to a variable.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Action {
    Load,
    Store,
    Op(Op),
    Distance,
    Increment,
    CountDown,
    CountUp,
}

/// Lookups that start at the frame.
struct AtFrame {
    made: BTreeMap<(Action, Tag), Lookup>,
    /// What each action does at the tag of the variable.
    at_tag: BTreeMap<Action, Lookup>,
    put: Lookup,
    unset: Lookup,
    print: Lookup,
    end_line: Lookup,
}

impl AtFrame {
    fn new(builder: &mut Builder) -> Self {
        let (cells, first) = (builder.cells, builder.cells.var.first());
        let tags: Set = builder.tags.into();
        let mut at_value = |name: String, lookup: Lookup| {
            let rule = rule![tags, first].run(1, lookup);
            builder.gsub.rules(name, None, vec![rule])
        };
        let mut at_tag = BTreeMap::from([
            (Action::Load, at_value("load from tag".to_owned(), cells.load)),
            (
                Action::Distance,
                at_value("distance from tag".to_owned(), cells.distance),
            ),
        ]);
        for (&op, &lookup) in &cells.ops {
            at_tag.insert(Action::Op(op), at_value(format!("{op:?} from tag"), lookup));
        }
        let put = builder.put();
        at_tag.insert(Action::Store, put);
        at_tag.insert(Action::Increment, builder.increment(true));
        at_tag.insert(Action::CountUp, builder.increment(false));
        at_tag.insert(Action::CountDown, builder.count_down());

        let print = builder.print();
        let end_line = builder.end_line();
        let [print, end_line] = [print, end_line].map(|lookup| {
            let rule = rule![builder.frames, cells.acc_head].run(1, lookup);
            let filter = set![cells.acc_head, cells.panics];
            builder.gsub.rules("output from frame", Some(filter), vec![rule])
        });
        Self {
            made: BTreeMap::new(),
            at_tag,
            put,
            unset: cells.raise(builder.gsub, Panic::Unset),
            print,
            end_line,
        }
    }

    /// The lookup that does something to a variable, wherever it is in the frame.
    fn action(&mut self, builder: &mut Builder, action: Action, tag: Tag) -> Lookup {
        if let Some(&made) = self.made.get(&(action, tag)) {
            return made;
        }

        let (frames, head) = (Set::from(builder.frames), builder.head());
        let tag_glyph = builder.tags.at(tag.index());
        let then = self.at_tag[&action];
        let (filter, rules) = if action == Action::Store {
            // nothing is stored after a panic, because the accumulator can be anything by then
            let (acc_head, zero) = (builder.cells.acc_head, builder.cells.var.small.at(0));
            let create = builder
                .gsub
                .replace("new variable", [(acc_head, [tag_glyph, zero, acc_head])]);
            let rules = vec![
                rule![frames, tag_glyph, head].run(1, then),
                rule![frames, head].run(1, create).run(1, then),
            ];
            (set![tag_glyph, head, builder.cells.panics], rules)
        } else {
            let rules = vec![
                rule![frames, tag_glyph].run(1, then),
                rule![frames, head].run(1, self.unset),
            ];
            (set![tag_glyph, head], rules)
        };
        let lookup = builder.gsub.rules(format!("{action:?} {tag:?}"), Some(filter), rules);
        self.made.insert((action, tag), lookup);
        lookup
    }
}

/// Lookups for the instructions that need a variable or a number.
struct OnVariables {
    on_variables: Lookup,
    /// Rules that start at an instruction with a number.
    on_numbers: Vec<Rule>,
    /// Copies the accumulator to the variable that it starts at.
    put: Lookup,
}

/// Lookups that go on after an instruction, by how many more can run inside of it.
#[derive(Clone, Copy)]
struct Onward {
    /// Runs the next instruction.
    next: Lookup,
    /// Runs the target of a jump, which is somewhere to the right. Without this, jumps have to pause.
    resume: Option<Lookup>,
}

/// Lookups that go to a place further right.
#[derive(Clone, Copy)]
struct Jump {
    /// Makes the instruction there the target.
    aim: Lookup,
    /// Leaves that for the next sweep.
    pause: Lookup,
}

impl Vm {
    pub fn new(glyphs: &mut Glyphs, gsub: &mut Gsub, cells: &Cells) -> Self {
        let Marks {
            frames,
            waiting_frames,
            tags,
            arrays,
            argument,
            begun,
            halted,
            calling,
            back,
            returning,
            paused,
            code,
        } = cells.marks;
        let codes: BTreeMap<Code, usize> = Code::all()
            .into_iter()
            .enumerate()
            .map(|(index, code)| (code, index))
            .collect();
        let labels = codes.keys().filter(|code| code.is_label()).count();
        let hot = code.part(labels..codes.len());
        let seeking = Seeking {
            resume: glyphs.marks("resume", CALLS),
            calling,
            back,
            returning,
            buried: glyphs.marks("buried", CALLS),
            paused,
            spent: glyphs.mark("no longer paused"),
            filled: glyphs.marks("filled", NAMES),
        };
        let target = glyphs.marks("target", hot.len());

        let aim = gsub.shift("aim", vec![(hot.into(), hot.distance_to(target))]);
        let cold = Set::from(hot);
        let places = Set::from(code);
        let pause = places.iter().map(|glyph| (glyph, [glyph, seeking.paused]));
        let pause = gsub.replace("pause", pause.collect::<Vec<_>>());
        let after = gsub.rules("after", Some(cold.clone()), vec![rule![code, cold].run(1, aim)]);

        let mut builder = Builder {
            gsub,
            cells,
            codes,
            code,
            hot,
            target,
            tags,
            frames,
            waiting_frames,
            arrays: Arrays::new(glyphs, arrays),
            argument,
            begun,
            lines: glyphs.marks("lines", MAX_LINES),
            cursor: glyphs.mark("cursor"),
            line: glyphs.mark("line"),
            minus: glyphs.mark("minus"),
            marks: glyphs.marks("mark", MARKS),
            halted,
            entry: glyphs.mark("entry"),
            seeking,
            aim,
            pause,
            after,
            go_on: after,
        };
        builder.go_on = builder.go_on();
        let halt = builder.halt();
        let run = builder.run(halt);
        let steps = builder.steps(run);
        let raw_run = run;
        let run = builder.go(Some(run));
        let near = builder.seek(run, &steps);
        let far = builder.drive(run, &steps);
        let seekers = builder.seekers();
        let [near, far] = [("run or seek", near), ("run or drive", far)].map(|(name, seek)| {
            let rules = vec![
                rule![seeking.paused].run(0, run),
                rule![seekers].run(0, seek),
                rule![seeking.filled].run(0, raw_run),
            ];
            builder.gsub.rules(name, None, rules)
        });
        let start = builder.after_entry();

        Self {
            code,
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
            marks: builder.marks,
            halted: builder.halted,
            run: near,
            run_far: far,
            start,
            codes: builder.codes,
        }
    }

    pub fn glyph(&self, code: Code) -> Glyph {
        self.code.at(self.codes[&code])
    }

    /// Comes before the instruction that runs first.
    pub fn paused(&self) -> Glyph {
        self.seeking.paused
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
        set![
            self.code,
            self.marks,
            self.arrays.items,
            self.arrays.lengths,
            self.arrays.aside
        ]
    }

    /// Takes a program that is over away. The instructions are before the mark for that, so they find out from the right.
    pub fn clean_up(&self, gsub: &mut Gsub, cells: &Cells) {
        let gone = self.dead;
        let code = set![self.code, self.seeking.resume, self.seeking.buried, self.seeking.spent];
        let instructions = code.iter().map(|glyph| (glyph, gone)).collect();
        let over = set![self.halted, gone];
        let before = gsub.backwards("instructions are over", None, vec![(Some(over), instructions)]);
        gsub.pass(before);
        let numbers = cells.var.all();
        let more = set![
            numbers,
            cells.operand,
            cells.literal,
            self.arrays.all(),
            self.tags,
            self.frames,
            self.waiting_frames
        ];
        let numbers = more.iter().map(|glyph| (glyph, [gone])).collect::<Vec<_>>();
        let end = gsub.replace("over", numbers);
        let after = vec![rule![more].back([set![self.halted, gone]]).run(0, end)];
        let after = gsub.rules("memory is over", None, after);
        gsub.pass(after);
        let delete = gsub.replace("take away", [(gone, [])]);
        gsub.pass(delete);
    }
}

/// Branches that look for the same values in the accumulator.
#[derive(Clone, Copy, PartialEq, Eq)]
enum BranchKind {
    OnFalse,
    OnTrue,
    OnZero,
    OnNonzero,
    OnEmpty(bool),
    Step,
}

impl BranchKind {
    fn of(code: Code) -> Self {
        match code {
            Code::IfFalse(_) | Code::And(_) | Code::ExitIfFalse(_) => Self::OnFalse,
            Code::Or(_) => Self::OnTrue,
            Code::IfZero(_) | Code::ExitIfZero(_) => Self::OnZero,
            Code::IfNonzero(_) | Code::ExitIfNonzero(_) => Self::OnNonzero,
            Code::ExitIfEmpty(_, can_end) => Self::OnEmpty(can_end),
            Code::Step(..) => Self::Step,
            _ => unreachable!("{code:?} does not look at the accumulator"),
        }
    }
}

/// Whether an instruction is one of a kind.
type IsKind = fn(Code) -> bool;

impl Builder<'_> {
    fn glyph(&self, code: Code) -> Glyph {
        self.code.at(self.codes[&code])
    }

    fn hot(&self, code: Code) -> Glyph {
        assert!(!code.is_label(), "{code:?} cannot run");
        self.code.at(self.codes[&code])
    }

    fn all_hot(&self, test: impl Fn(Code) -> bool) -> Vec<(Code, Glyph)> {
        self.codes
            .iter()
            .filter(|(code, _)| !code.is_label() && test(**code))
            .map(|(code, index)| (*code, self.code.at(*index)))
            .collect()
    }

    fn insert_before(&mut self, name: &str, at: Glyph, inserted: Glyph) -> Lookup {
        self.gsub.replace(name, [(at, [inserted, at])])
    }

    /// Takes something away that is usually right before the head of the accumulator. That moves to its place, because
    /// Core Text gives the places after it to the next thing that goes before the head.
    fn drop_before_head(&mut self, name: &str, marks: impl Into<Set>) -> Lookup {
        let (marks, head) = (marks.into(), self.head());
        let to_head = self.change_to("move head", marks.clone(), self.cells.acc_head);
        let rules = vec![
            rule![marks.clone(), head].run(1, self.cells.delete).run(0, to_head),
            rule![marks].run(0, self.cells.delete),
        ];
        self.gsub.rules(name, None, rules)
    }

    fn change_to(&mut self, name: &str, from: impl Into<Set>, to: Glyph) -> Lookup {
        let from: Set = from.into();
        self.gsub
            .replace(name, from.iter().map(|glyph| (glyph, [to])).collect::<Vec<_>>())
    }

    fn head(&self) -> Set {
        self.cells.acc_head.into()
    }

    // ---- instructions -----------------------------------------------------------------------------------------------

    /// Runs the hot instruction, and the ones after it as far as one go can get.
    fn run(&mut self, halt: Lookup) -> Lookup {
        let actions = self.variables();
        let kinds: [(IsKind, Lookup); 3] = [
            (
                |code| code.is_on_variables() && !matches!(code, Code::Step(..)),
                actions.on_variables,
            ),
            (Code::is_on_accumulator, self.accumulator(actions.put)),
            (
                |code| {
                    matches!(
                        code,
                        Code::Parameter(_)
                            | Code::PrintString(_)
                            | Code::PrintStringLine(_)
                            | Code::PrintMark(_)
                            | Code::NewLine
                    )
                },
                self.others(),
            ),
        ];
        let simple = kinds.map(|(is_kind, action)| {
            let hot: Set = self.all_hot(is_kind).into_iter().map(|(_, hot)| hot).collect();
            rule![hot].run(0, action)
        });
        let step: Set = self
            .all_hot(|code| matches!(code, Code::Step(..)))
            .into_iter()
            .map(|(_, hot)| hot)
            .collect();

        let on_arrays = self.arrays();
        let hot_arrays: Set = on_arrays.iter().map(|&(hot, _)| hot).collect();
        let on_arrays = on_arrays
            .into_iter()
            .map(|(hot, action)| rule![hot, self.frames].run(1, action))
            .collect();
        let on_arrays = self.gsub.rules("arrays", Some(self.frames.into()), on_arrays);
        // HarfBuzz gives up on a rule that adds many glyphs, so this leaves a mark for going on in the next sweep
        let filled = self.seeking.filled;
        let hot_fill = self.hot(Code::Fill(0));
        let hot_fill = Set::from(hot_fill..=hot_fill + NAMES as Glyph - 1);
        let first_fill = i32::from(self.hot(Code::Fill(0)));
        let distance = i32::from(filled.at(0)) - first_fill;
        let fill = self.fill();
        let [to_filled, from_filled] = [(hot_fill.clone(), distance), (filled.into(), -distance)]
            .map(|shift| self.gsub.shift("filled", vec![shift]));

        let jumps = self.jumps();
        let mismatch = self.cells.raise(self.gsub, Panic::Types);
        let not_a_bool = vec![rule![self.hot, self.head()].run(1, mismatch)];
        let mismatch = self.gsub.rules("not a bool", Some(self.head()), not_a_bool);
        // these go somewhere else
        let calls = self.calls(halt);
        let leaves = |code| matches!(code, Code::Back(..) | Code::Call(..) | Code::Return | Code::Halt);
        let leaves: Set = self.all_hot(leaves).into_iter().map(|(_, hot)| hot).collect();

        let mut run = None;
        for _ in 0..CHAIN {
            let onward = self.onward(run);
            let mut rules: Vec<Rule> = simple
                .iter()
                .chain(&actions.on_numbers)
                .map(|rule| rule.clone().run(0, onward.next))
                .collect();
            rules.push(rule![hot_arrays].run(0, on_arrays).run(0, onward.next));
            rules.push(
                rule![hot_fill]
                    .run(0, to_filled)
                    .run(0, fill)
                    .run(0, from_filled)
                    .run(0, onward.next),
            );
            rules.push(rule![filled].run(0, from_filled).run(0, onward.next));
            let (branches, decide) = self.branches(&jumps, onward, mismatch, halt);
            rules.extend(branches);
            rules.push(rule![step].run(0, actions.on_variables).run(0, decide));
            rules.push(rule![leaves].run(0, calls));
            run = Some(self.gsub.rules("run", None, rules));
        }
        run.expect("something can run")
    }

    /// Runs the instruction after the mark for that, if there is anything left to run it with.
    fn go(&mut self, run: Option<Lookup>) -> Lookup {
        let Seeking { paused, spent, .. } = self.seeking;
        // HarfBuzz gives up on a rule that adds many glyphs, and this must not run twice when it does
        let spend = self.change_to("go on", paused, spent);
        let rule = rule![paused, self.cold()].run(0, spend);
        let rule = rule.run_all(1, run).run(0, self.cells.delete);
        self.gsub.rules("go", Some(set![paused, self.cold()]), vec![rule])
    }

    fn onward(&mut self, run: Option<Lookup>) -> Onward {
        let cold = self.cold();
        let next = rule![self.hot, cold];
        let next = match run {
            Some(run) => next.run(1, run),
            None => next.run(0, self.pause),
        };
        let distance = self.target.distance_to(self.hot);
        let reached = self.gsub.shift("reached", vec![(self.target.into(), distance)]);
        let resume = run.map(|run| {
            let resume = rule![self.code, self.target].run(1, reached).run(1, run);
            self.gsub.rules("resume", Some(self.target.into()), vec![resume])
        });
        Onward {
            next: self.gsub.rules("next", Some(cold), vec![next]),
            resume,
        }
    }

    /// Instructions that find variables in the frame. Going there is what costs the most, so one that needs more than one
    /// does everything on one trip.
    fn variables(&mut self) -> OnVariables {
        let mut at_frame = AtFrame::new(self);
        let part = Tag::Pending(FIRST_PART);
        let mut rules = Vec::new();
        let mut into = Vec::new();
        let frames: Set = self.frames.into();
        for (code, hot) in self.all_hot(Code::is_on_variables) {
            let mut at = |action, tag| at_frame.action(self, action, tag);
            let actions = match code {
                Code::Load(tag) => vec![at(Action::Load, tag)],
                Code::Store(tag) => vec![at(Action::Store, tag)],
                Code::Op(op, tag) => vec![at(Action::Op(op), tag)],
                Code::Increment(name) => vec![at(Action::Increment, Tag::Name(name))],
                Code::NextItem(depth) => vec![at(Action::Increment, Tag::Limit(depth))],
                Code::Distance(name) => vec![at(Action::Distance, Tag::Name(name))],
                Code::Step(depth, name) => vec![
                    at(Action::CountDown, Tag::Limit(depth)),
                    at(Action::CountUp, Tag::Name(name)),
                ],
                Code::LoadOp(op, left, right) => {
                    vec![at(Action::Load, Tag::Name(left)), at(Action::Op(op), Tag::Name(right))]
                }
                Code::OpPending(op, index) => vec![
                    at(Action::Store, Tag::Right),
                    at(Action::Load, Tag::Pending(index)),
                    at(Action::Op(op), Tag::Right),
                ],
                Code::TakePart(name) => vec![at(Action::Load, part), at(Action::Store, Tag::Name(name))],
                Code::PrintName(name) => vec![at(Action::Load, Tag::Name(name)), at_frame.print],
                Code::PrintNameLine(name) => {
                    vec![at(Action::Load, Tag::Name(name)), at_frame.print, at_frame.end_line]
                }
                _ => unreachable!("only these were asked for"),
            };
            rules.push(rule![hot, frames.clone()].run_all(1, actions));
        }
        // the operation can make the accumulator smaller, and HarfBuzz forgets where later glyphs of the input are after that
        let operand: Set = self.cells.operand.into();
        let store_later: Vec<Lookup> = (0..NAMES)
            .map(|name| {
                let store = at_frame.action(self, Action::Store, Tag::Name(name));
                let rule = rule![operand, frames].run(1, store);
                self.gsub.rules("store from operand", Some(frames.clone()), vec![rule])
            })
            .collect();
        for (code, hot) in self.all_hot(|code| matches!(code, Code::Into(..) | Code::LoadThen(..))) {
            let (op, name, store) = match code {
                Code::Into(op, name) => (op, name, Some(store_later[name])),
                Code::LoadThen(op, name) => (op, name, None),
                _ => unreachable!("only these were asked for"),
            };
            let load = at_frame.action(self, Action::Load, Tag::Name(name));
            let operation = self.cells.operand_ops[&op];
            let (operand, frames) = (operand.clone(), frames.clone());
            into.push(move |number: Option<Lookup>| {
                rule![hot, operand, frames]
                    .run_all(1, number)
                    .run(2, load)
                    .run(1, operation)
                    .run_all(1, store)
            });
        }

        let filter = set![frames, operand];
        let mut into_variable = |name: String, number: Option<Lookup>| {
            let rules = into.iter().map(|rule| rule(number)).collect();
            self.gsub.rules(name, Some(filter.clone()), rules)
        };
        let with_number = ONE_TRIP.map(|number| {
            let add = (number > 0).then(|| self.cells.add[number]);
            (number, into_variable(format!("into variable with {number}"), add))
        });
        let into_variable = into_variable("into variable".to_owned(), None);
        OnVariables {
            put: at_frame.put,
            on_variables: self.gsub.rules("variables", Some(frames), rules),
            on_numbers: self.numbers(into_variable, &with_number),
        }
    }

    /// Copies the accumulator to a variable that is there already. Starts at its tag.
    ///
    /// Core Text only gets the places of glyphs back that were taken away if the glyph before them turns into more. So a
    /// variable that gets smaller keeps its first glyph, and that is the one that grows.
    fn put(&mut self) -> Lookup {
        let Cells { acc, var, delete, .. } = *self.cells;
        let tags = set![self.tags, self.argument];
        let [top, upper, middle, low] = var.wide();
        let zeros = var
            .groups
            .iter()
            .map(|group| (*group, 0..1000))
            .chain([(var.small, 0..var.small.len())]);
        let zeros = zeros.flat_map(|(family, values)| values.map(move |value| (family.at(value), [family.at(0)])));
        let zero = self.gsub.replace("zero variable", zeros.collect::<Vec<_>>());

        let specials = (0..SPECIALS)
            .map(|special| {
                let to = self.change_to("copy special", var.small, var.special(special));
                rule![var.small, acc.special(special)].run(0, to)
            })
            .collect();
        let mut copy = |to: Set, from: Family, filter: Set, others: Vec<Rule>| {
            let pattern = |from: Set| rule![to, from];
            let mut rules = self
                .cells
                .copy_back(self.gsub, Some(&filter), from, &pattern, Some(zero));
            rules.extend(others);
            self.gsub.rules("copy", Some(filter), rules)
        };
        let groups = [0, 1, 2].map(|group| {
            copy(
                var.groups[group].into(),
                acc.groups[group],
                acc.groups[group].into(),
                Vec::new(),
            )
        });
        let small = copy(var.small.into(), acc.small, acc.first(), specials);
        let tops = acc
            .top
            .iter()
            .zip(var.top.iter())
            .map(|(from, to)| {
                let set = self.change_to("copy top digit", var.top, to);
                rule![var.top, from].run(0, set)
            })
            .collect();
        let tops = self.gsub.rules("copy top", Some(acc.top.into()), tops);

        let to_small = self.change_to("smaller variable", var.top, var.small.at(0));
        let to_wide = var.small.iter().map(|value| (value, var.wide_zero()));
        let to_wide = self.gsub.replace("bigger variable", to_wide.collect::<Vec<_>>());
        let one = vec![
            rule![tags, var.small].run(1, small),
            rule![tags, top, upper, middle, low]
                .run(1, to_small)
                .run(1, small)
                .run(4, delete)
                .run(3, delete)
                .run(2, delete),
        ];
        let one = self.gsub.rules("put one", None, one);
        let four = rule![tags, top, upper, middle, low]
            .run(1, tops)
            .run(2, groups[2])
            .run(3, groups[1])
            .run(4, groups[0]);
        let four = self.gsub.rules("put four", None, vec![four]);
        let grow = rule![tags, var.small].run(1, to_wide);
        let grow = self.gsub.rules("make bigger", None, vec![grow]);
        let rules = vec![
            rule![tags, acc.small].run(0, one),
            rule![tags, acc.top].run(0, grow).run(0, four),
        ];
        self.gsub.rules("put", Some(acc.first()), rules)
    }

    /// Copies the accumulator to a new argument.
    fn take(&mut self, put: Lookup) -> Lookup {
        let (acc_head, zero) = (self.cells.acc_head, self.cells.var.small.at(0));
        let space = self
            .gsub
            .replace("new argument", [(acc_head, [self.argument, zero, acc_head])]);
        self.gsub
            .rules("take acc", None, vec![rule![acc_head].run(0, space).run(0, put)])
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

    /// Adds one to a variable, starting at its tag. If that is too much, it panics or stays the same.
    fn increment(&mut self, panics: bool) -> Lookup {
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
        let minus_one = var.top.at(TOP_ZERO - 1);
        let to_small = self.change_to("up to zero", minus_one, var.small.at(0));
        let delete = self.cells.delete;
        self.gsub.rules(
            "increment",
            None,
            vec![
                rule![tag, below(var.small)].run(1, up),
                rule![tag, minus_one, full[2], full[1], full[0]]
                    .run(4, delete)
                    .run(3, delete)
                    .run(2, delete)
                    .run(1, to_small),
                rule![tag, var.small.at(999)].run(1, widen),
                rule![tag, most[0], most[1], most[2], most[3]].run_all(0, panics.then_some(overflow)),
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

    /// Counts down a variable that is not below zero, or tells the instruction that it was zero already.
    fn count_down(&mut self) -> Lookup {
        let Cells { acc, var, collapse, .. } = *self.cells;
        let tag: Set = self.tags.into();
        let done = self.change_to("done", acc.small, acc.special(DONE));
        let rules = vec![
            rule![tag, acc.small].run(1, done),
            rule![tag, acc.top].run(1, collapse).run(1, done),
        ];
        let done = self.gsub.rules("tell that it is done", Some(acc.first()), rules);

        let down = |family: Family| (family.range(1..1000), -1);
        let families = var.groups.map(down);
        let shifts = [
            families.as_slice(),
            &[down(var.small), (var.top.range(TOP_ZERO + 1..var.top.len()), -1)],
        ]
        .concat();
        let down = self.gsub.shift("down by one", shifts);
        let borrow = self
            .gsub
            .replace("borrow", var.groups.map(|group| (group.at(0), [group.at(999)])));
        let [top, upper, middle, low] = var.wide();
        let zero = var.wide_zero().map(Set::from);
        let above = |group: usize| var.groups[group].range(1..1000);
        let rules = vec![
            rule![tag, var.small.range(1..1000)].run(1, down),
            rule![tag, var.small].run(0, done),
            rule![tag, top, upper, middle, above(0)].run(4, down),
            rule![tag, top, upper, above(1), low].run(4, borrow).run(3, down),
            rule![tag, top, above(2), middle, low]
                .run(4, borrow)
                .run(3, borrow)
                .run(2, down),
            rule![tag, zero[0], upper, middle, low].run(0, done),
            rule![tag, top, upper, middle, low]
                .run(4, borrow)
                .run(3, borrow)
                .run(2, borrow)
                .run(1, down),
        ];
        self.gsub.rules("count down", None, rules)
    }

    /// Rules for the instructions with a number right after them. Small ones go to the operand, which is close to everything else.
    fn numbers(&mut self, into_variable: Lookup, with_number: &[(usize, Lookup)]) -> Vec<Rule> {
        let var = self.cells.var;
        let (operand, literal) = (self.cells.operand, self.cells.literal);
        let small = literal.range(0..1000);
        let mut send = |name: String, then: Option<Lookup>| {
            let rules = (0..1000)
                .map(|value| {
                    rule![literal.at(value), operand]
                        .run_all(1, (value > 0).then(|| self.cells.add[value]))
                        .run_all(1, then)
                })
                .collect();
            self.gsub.rules(name, Some(operand.into()), rules)
        };
        let to_operand = send("to operand".to_owned(), None);
        let by_op: Vec<(Op, Lookup)> = self
            .cells
            .operand_ops
            .iter()
            .map(|(&op, &lookup)| (op, send(format!("{op:?} number"), Some(lookup))))
            .collect();

        let any = set![literal, var.top];
        let mut rules = vec![rule![self.hot(Code::LoadNumber), any].run(1, self.cells.load)];
        // comparing to `true` is rare, so the operations do not know this kind
        let distance = var.small.distance_to(literal);
        let special = literal.range(1000..literal.len());
        let to_special = self.gsub.shift("literal to value", vec![(special.clone(), -distance)]);
        let from_special = self.gsub.shift("value to literal", vec![(var.any_special(), distance)]);
        for (op, lookup) in by_op {
            let hot = self.hot(Code::OpNumber(op));
            let operate = self.cells.ops[&op];
            rules.push(rule![hot, small].run(1, lookup));
            rules.push(rule![hot, var.top].run(1, operate));
            rules.push(
                rule![hot, special]
                    .run(1, to_special)
                    .run(1, operate)
                    .run(1, from_special),
            );
        }
        let into: Set = self
            .all_hot(|code| matches!(code, Code::Into(..) | Code::LoadThen(..)))
            .into_iter()
            .map(|(_, hot)| hot)
            .collect();
        rules.extend(
            with_number
                .iter()
                .map(|&(number, lookup)| rule![into, literal.at(number)].run(0, lookup)),
        );
        rules.push(rule![into, small].run(1, to_operand).run(0, into_variable));
        rules
    }

    /// Instructions that only need the accumulator.
    fn accumulator(&mut self, put: Lookup) -> Lookup {
        let head = self.head();
        let panics: Set = self.cells.panics.into();
        let print = self.print();
        let end_line = self.end_line();
        let take_argument = self.take(put);
        let mut rules = vec![
            rule![self.hot(Code::Negate), head].run(1, self.cells.negate),
            rule![self.hot(Code::Not), head].run(1, self.cells.not),
            rule![self.hot(Code::Argument), head].run(1, take_argument),
            rule![self.hot(Code::Print), head].run(1, print),
            rule![self.hot(Code::PrintLine), head].run(1, print).run(1, end_line),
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

    /// The next line goes before this one, which keeps printing as quick as it was at first.
    fn break_line(&mut self) -> Lookup {
        let (cursor, line, lines) = (self.cursor, self.line, self.lines);
        self.gsub.replace(
            "new line",
            (0..MAX_LINES - 2)
                .map(|count| (lines.at(count), [lines.at(count + 1), cursor, line]))
                .collect::<Vec<_>>(),
        )
    }

    /// Ends the line, starting at the head of the accumulator.
    fn end_line(&mut self) -> Lookup {
        let (cursor, lines, head) = (self.cursor, self.lines, self.head());
        let break_line = self.break_line();
        let raise = self.cells.raise(self.gsub, Panic::Lines);
        let rules = vec![
            rule![head, lines.at(MAX_LINES - 2)].run(0, raise),
            rule![head, lines, cursor].run(2, self.cells.delete).run(1, break_line),
        ];
        self.gsub.rules("end line", Some(set![lines, cursor]), rules)
    }

    /// Instructions that print text, and the ones that name arguments.
    fn others(&mut self) -> Lookup {
        let [parameters, output] = [self.parameters(), self.output()];
        let is_parameter = |code| matches!(code, Code::Parameter(_));
        let hot: Set = self.all_hot(is_parameter).into_iter().map(|(_, hot)| hot).collect();
        let rules = vec![rule![hot].run(0, parameters), rule![self.hot].run(0, output)];
        self.gsub.rules("others", None, rules)
    }

    fn output(&mut self) -> Lookup {
        let (cursor, lines) = (self.cursor, self.lines);
        let break_line = self.break_line();
        // the last line is for the message
        let raise = self.cells.raise(self.gsub, Panic::Lines);
        let filter = Some(set![self.cells.panics, self.head()]);
        let raise = self.gsub.rules(
            "too many lines",
            filter,
            vec![rule![self.hot, self.head()].run(1, raise)],
        );
        let mut rules = Vec::new();
        for string in 0..STRINGS {
            let text = self.cells.out.special(string + crate::cells::STRING);
            let insert = self.insert_before("print string", cursor, text);
            let end_with = self.change_to("print last string", cursor, text);
            rules.push(rule![self.hot(Code::PrintString(string)), lines, cursor].run(2, insert));
            let hot = self.hot(Code::PrintStringLine(string));
            rules.push(rule![hot, lines.at(MAX_LINES - 2), cursor].run(2, insert).run(0, raise));
            rules.push(rule![hot, lines, cursor].run(2, end_with).run(1, break_line));
        }
        let insert = self.insert_before("print mark", cursor, self.marks.at(0));
        for mark in 0..MARKS {
            let rule = rule![self.hot(Code::PrintMark(mark)), lines, cursor];
            rules.push(rule.run(2, insert).run(2, self.cells.add[mark]));
        }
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

    /// Lookups that mark the instruction that something further to the right goes on with.
    fn jumps(&mut self) -> BTreeMap<Code, Jump> {
        let mut jumps = BTreeMap::new();
        let mut made: BTreeMap<Vec<Code>, Jump> = BTreeMap::new();
        let pause_before = self.pause_before();
        for (code, _) in self.all_hot(|_| true) {
            let targets = match code {
                Code::IfFalse(depth) | Code::IfZero(depth) | Code::IfNonzero(depth) => {
                    vec![Code::Else(depth), Code::End(depth)]
                }
                Code::Else(depth) => vec![Code::End(depth)],
                Code::And(index) | Code::Or(index) => vec![Code::Decided(index)],
                Code::ExitIfFalse(depth)
                | Code::ExitIfZero(depth)
                | Code::ExitIfNonzero(depth)
                | Code::ExitIfEmpty(depth, _)
                | Code::Step(depth, _)
                | Code::Break(depth) => vec![Code::Back(depth, false), Code::Back(depth, true)],
                Code::Continue(depth) => {
                    let ends = [Code::NextItem(depth), Code::Back(depth, false), Code::Back(depth, true)];
                    let steps = (0..NAMES).map(|name| Code::Step(depth, name));
                    ends.into_iter().chain(steps).collect()
                }
                Code::Skip => vec![Code::FunctionEnd],
                _ => continue,
            };
            // the ones that go to the same place share a lookup
            let jump = made.get(&targets).copied().unwrap_or_else(|| {
                let name = format!("jump to {:?}", targets[0]);
                let places: Set = targets.iter().map(|&target| self.glyph(target)).collect();
                let [aim, pause] = if matches!(code, Code::Continue(_)) {
                    [self.aim, pause_before]
                } else {
                    [self.after, self.pause]
                };
                let [aim, pause] = [aim, pause].map(|enter| {
                    let rule = rule![self.hot, places.clone()].run(1, enter);
                    self.gsub.rules(name.clone(), Some(places.clone()), vec![rule])
                });
                Jump { aim, pause }
            });
            made.insert(targets, jump);
            jumps.insert(code, jump);
        }
        jumps
    }

    fn pause_before(&mut self) -> Lookup {
        let cold = self.cold();
        let entries = cold.iter().map(|glyph| (glyph, [self.seeking.paused, glyph]));
        self.gsub.replace("pause before", entries.collect::<Vec<_>>())
    }

    fn branches(
        &mut self,
        jumps: &BTreeMap<Code, Jump>,
        onward: Onward,
        mismatch: Lookup,
        halt: Lookup,
    ) -> (Vec<Rule>, Lookup) {
        let acc = self.cells.acc;
        let [no, yes] = [crate::cells::FALSE, crate::cells::TRUE].map(|value| Set::from(acc.special(value)));
        let zero = Set::from(acc.small.at(0));
        let below: Set = acc.top.range(0..TOP_ZERO);
        let not_below = set![acc.number(), acc.top.range(TOP_ZERO..acc.top.len())];
        let nonzero = set![acc.small.range(1..1000), acc.top];
        let one_less = self.one_less();
        let forget = self.change_to("forget that it is done", acc.special(DONE), acc.special(UNIT));
        let is_done = Set::from(acc.special(DONE));
        let not_done = self.cells.acc_first().minus(&is_done);
        let any_value = self.cells.acc_first();
        let panics = Set::from(self.cells.panics);
        let mut all = Vec::new();
        let mut by_kind: Vec<(BranchKind, Vec<Set>, Vec<Rule>)> = Vec::new();
        for (&code, jump) in jumps {
            let hot = self.hot(code);
            let jump = if onward.resume.is_some() { jump.aim } else { jump.pause };
            let mut first = None;
            let (jumps_on, goes_on) = match code {
                Code::IfFalse(_) | Code::And(_) | Code::ExitIfFalse(_) => (no.clone(), yes.clone()),
                Code::IfZero(_) | Code::ExitIfZero(_) => (zero.clone(), nonzero.clone()),
                Code::IfNonzero(_) | Code::ExitIfNonzero(_) => (nonzero.clone(), zero.clone()),
                Code::Or(_) => (yes.clone(), no.clone()),
                Code::ExitIfEmpty(_, true) => (below.clone(), not_below.clone()),
                Code::ExitIfEmpty(_, false) => {
                    let turns = not_below.minus(&zero);
                    first = Some(rule![hot, turns].run(1, one_less).run(0, onward.next));
                    (set![zero, below], turns)
                }
                Code::Step(..) => (is_done.clone(), not_done.clone()),
                _ => {
                    all.push(rule![hot].run(0, jump).run_all(0, onward.resume));
                    continue;
                }
            };
            let wrong = any_value.minus(&set![jumps_on, goes_on]);

            // the loop around this one looks for the same thing
            let is_step = matches!(code, Code::Step(..));
            let jumps = rule![hot, jumps_on]
                .run_all(1, is_step.then_some(forget))
                .run(0, jump)
                .run_all(0, onward.resume);
            let goes_on = first.unwrap_or_else(|| rule![hot, goes_on].run(0, onward.next));
            let is_loop = matches!(
                code,
                Code::ExitIfFalse(_)
                    | Code::ExitIfZero(_)
                    | Code::ExitIfNonzero(_)
                    | Code::ExitIfEmpty(..)
                    | Code::Step(..)
            );
            let mut rules = if is_loop {
                vec![goes_on, jumps]
            } else {
                vec![jumps, goes_on]
            };
            rules.push(rule![hot, panics].run(0, halt));
            if wrong.len() > 0 {
                rules.push(rule![hot, wrong].run(0, mismatch).run(0, onward.next));
            }

            let kind = BranchKind::of(code);
            let at = by_kind.iter().position(|(other, ..)| *other == kind);
            let at = at.unwrap_or_else(|| {
                by_kind.push((kind, Vec::new(), Vec::new()));
                by_kind.len() - 1
            });
            by_kind[at].1.push(hot.into());
            by_kind[at].2.extend(rules);
        }

        // Each kind has a lookup of its own. With more than four rules for an instruction, HarfBuzz looks for the
        // accumulator once more before it tries any of them, and mixing kinds splits what they look for into many.
        let filter = set![any_value, panics];
        let mut decide_step = None;
        for (kind, hot, rules) in by_kind {
            let decide = self.gsub.rules("branch", Some(filter.clone()), rules);
            if kind == BranchKind::Step {
                decide_step = Some(decide);
            } else {
                all.push(rule![Set::all(&hot)].run(0, decide));
            }
        }
        (all, decide_step.expect("loops have steps"))
    }

    /// Takes one off an accumulator that is above zero, starting at its first glyph.
    fn one_less(&mut self) -> Lookup {
        let acc = self.cells.acc;
        let above = |family: Family| family.range(1..1000);
        let [low, middle, upper] = acc.groups;
        let down = Set::all(&[above(acc.small), above(low), above(middle), above(upper)]);
        let down = set![down, acc.top.range(TOP_ZERO + 1..acc.top.len())];
        let down = self.gsub.shift("one less", vec![(down, -1)]);
        let borrow = self
            .gsub
            .replace("borrow one", acc.groups.map(|group| (group.at(0), [group.at(999)])));
        let rules = vec![
            rule![acc.small].run(0, down),
            rule![acc.top, upper, middle, above(low)].run(3, down),
            rule![acc.top, upper, above(middle), low].run(3, borrow).run(2, down),
            rule![acc.top, above(upper), middle, low]
                .run(3, borrow)
                .run(2, borrow)
                .run(1, down),
            rule![acc.top, upper, middle, low]
                .run(3, borrow)
                .run(2, borrow)
                .run(1, borrow)
                .run(0, down),
        ];
        self.gsub.rules("take one off", None, rules)
    }

    /// The program is over: every label that sees this goes away, so that the sweeps that are left cost nothing.
    fn halt(&mut self) -> Lookup {
        let stop = self.frame_marks();
        let inserts: Vec<_> = stop.iter().map(|frame| (frame, [self.halted, frame])).collect();
        let insert = self.gsub.replace("halted", inserts);
        let halt = rule![self.hot, stop].run(1, insert);
        self.gsub.rules("halt", Some(stop), vec![halt])
    }

    /// What goes to the left waits for the next sweep, which finds it when it gets to where it should go.
    fn calls(&mut self, halt: Lookup) -> Lookup {
        let panics: Set = self.cells.panics.into();
        let backs = self.codes[&Code::Back(0, false)];
        let back = self.gsub.shift(
            "go back",
            vec![(
                self.code.range(backs..backs + 2 * BLOCKS),
                i32::from(self.seeking.back.at(0)) - i32::from(self.code.at(backs)),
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
        let call = self.call(halt);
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

    fn call(&mut self, halt: Lookup) -> Lookup {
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
            .map(|level| self.change_to("new frame", self.begun, frames.at(level + 1)))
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
                self.code.range(first..first + calling.len()),
                i32::from(calling.at(0)) - i32::from(self.code.at(first)),
            )],
        );
        let stop = self.frame_marks();
        let unknown = self.no_function(halt);
        let rules = (0..NAMES)
            .map(|name| {
                let calls: Set = (0..PARENS).map(|depth| self.hot(Code::Call(name, depth))).collect();
                let target: Set = self.glyph(Code::Function(name)).into();
                let rules = vec![
                    rule![calls, target].run(1, self.pause),
                    rule![calls].back([target.clone()]).run(0, calling),
                    rule![calls].run(0, unknown),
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
        let pause = self.change_to("pause after call", resume, self.seeking.paused);
        let unbury = self
            .gsub
            .shift("unbury", vec![(buried.into(), buried.distance_to(resume))]);
        let unbury = self
            .gsub
            .rules("unbury older", None, vec![rule![resume, buried].run(1, unbury)]);
        self.gsub.rules(
            "go on after call",
            None,
            vec![rule![resume].run(0, unbury).run(0, pause)],
        )
    }

    /// Returning. The result stays in the accumulator.
    fn give_back(&mut self, halt: Lookup) -> Lookup {
        let (frames, waiting, head) = (self.frames, self.waiting_frames, self.head());
        let drop = self.drop_object();
        let objects = set![self.tags, self.argument, self.begun, self.arrays.names];
        let mut clear: Option<Lookup> = None;
        for _ in 0..=TAGS.div_ceil(FRAME_OBJECTS) {
            let row = |count: usize| std::iter::once(frames.into()).chain(std::iter::repeat_n(objects.clone(), count));
            let drop_all = |rule: Rule, count: usize| (1..=count).rev().fold(rule, |rule, at| rule.run(at, drop));
            let mut rules: Vec<Rule> = (0..FRAME_OBJECTS)
                .map(|count| drop_all(Rule::new(row(count).chain([head.clone()])), count))
                .collect();
            rules.push(drop_all(Rule::new(row(FRAME_OBJECTS)), FRAME_OBJECTS).run_all(0, clear));
            clear = Some(self.gsub.rules("clear frame", Some(set![objects, head]), rules));
        }
        let leave = self.drop_before_head("take frame away", frames);
        let clear = rule![frames].run_all(0, clear).run(0, leave);
        let clear = self.gsub.rules("leave frame", None, vec![clear]);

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
            let returning = self.change_to("returning", hot, self.seeking.returning.at(level));
            let resume: Set = self.seeking.resume.at(level).into();
            let go = self.gsub.rules(
                "to call",
                Some(set![resume, stop]),
                vec![
                    rule![hot, resume].run(1, self.go_on),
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
            let rename = self.change_to("name argument", self.argument, self.tags.at(Tag::Name(name).index()));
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
        self.hot.into()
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

    fn steps(&mut self, run: Lookup) -> Steps {
        let Seeking {
            back,
            calling,
            returning,
            ..
        } = self.seeking;
        let first_back = self.glyph(Code::Back(0, false));
        let first_call = self.glyph(Code::Call(0, 0));
        let distance = |from: Family, to: Glyph| i32::from(to) - i32::from(from.at(0));
        let shifts = vec![
            (back.into(), distance(back, first_back)),
            (calling.into(), distance(calling, first_call)),
        ];
        let cool = self.gsub.shift("cool jump", shifts);
        let cool_return = self.change_to("cool return", returning, self.glyph(Code::Return));

        let cold = self.cold();
        let enter = rule![self.code, cold].run(1, run);
        let enter = self.gsub.rules("enter", Some(cold), vec![enter]);
        Steps {
            cool,
            cool_return,
            enter,
        }
    }

    /// Finishes jumps to the left. Frames end the search, because everything that matters is before them.
    fn seek(&mut self, run: Lookup, steps: &Steps) -> Lookup {
        let Seeking {
            back,
            calling,
            returning,
            resume,
            ..
        } = self.seeking;
        let seekers = self.seekers();
        let mut rules = vec![rule![seekers, self.halted].run(0, self.cells.delete)];
        // loops one after the other have the same depth, and what a loop looks for is never past the next one
        let sought = set![back, calling, returning, self.halted, self.frame_marks()];
        let mut any = Vec::new();
        for depth in 0..BLOCKS {
            let start = self.glyph(Code::LoopStart(depth));
            let over = rule![start, self.halted].run(0, self.cells.delete);
            let filter = set![start, sought, self.seeking.paused];
            let mut seek = None;
            for _ in 0..TURNS {
                let turn = rule![start, self.backs(depth)].run(1, steps.cool).run(0, steps.enter);
                let go_on = rule![start, self.seeking.paused].run(1, run);
                let rules = vec![turn.run_all(0, seek), over.clone(), go_on.run_all(0, seek)];
                seek = Some(
                    self.gsub
                        .rules(format!("seek loop {depth}"), Some(filter.clone()), rules),
                );
            }
            any.push(rule![start].run_all(0, seek));
        }
        for name in 0..NAMES {
            let target = self.glyph(Code::Function(name));
            let rule = rule![target, self.calls_of(name)];
            rules.push(rule.run(1, steps.cool).run(0, steps.enter));
        }
        for level in 0..CALLS - 1 {
            let rule = rule![resume.at(level), returning.at(level)];
            rules.push(rule.run(1, steps.cool_return).run(0, self.go_on));
        }
        let seek = self.gsub.rules("seek call", Some(sought), rules);
        any.push(rule![seekers].run(0, seek));
        self.gsub.rules("seek", None, any)
    }

    /// Runs whatever is next, wherever it is, over and over. This starts at the first place that something can go back to.
    fn drive(&mut self, run: Lookup, steps: &Steps) -> Lookup {
        let Seeking {
            calling,
            returning,
            resume,
            ..
        } = self.seeking;
        let seekers = self.seekers();
        let mut kinds: Vec<(Set, Lookup)> = Vec::new();
        for depth in 0..BLOCKS {
            let (start, backs) = (Set::from(self.glyph(Code::LoopStart(depth))), self.backs(depth));
            let mut rules = vec![rule![start, backs.clone()].run(1, steps.cool).run(0, steps.enter)];
            // other loops at the same depth can come before this one
            for others in 0..LOOPS_IN_A_ROW {
                let row = std::iter::once(seekers.clone())
                    .chain(std::iter::repeat_n(start.clone(), others + 1))
                    .chain([backs.clone()]);
                rules.push(Rule::new(row).run(others + 2, steps.cool).run(others + 1, steps.enter));
            }
            let go = self.gsub.rules("to loop", Some(set![start, backs]), rules);
            kinds.push((backs, go));
        }
        let mut places: Vec<(Glyph, Set, [Lookup; 2])> = Vec::new();
        for name in 0..NAMES {
            let target = self.glyph(Code::Function(name));
            places.push((target, self.calls_of(name), [steps.cool, steps.enter]));
        }
        for level in 0..CALLS - 1 {
            let from = returning.at(level).into();
            places.push((resume.at(level), from, [steps.cool_return, self.go_on]));
        }
        for (target, from, [cool, enter]) in places {
            let rules = vec![
                rule![target, from.clone()].run(1, cool).run(0, enter),
                rule![seekers, target, from.clone()].run(2, cool).run(1, enter),
            ];
            let go = self.gsub.rules("to place", Some(set![target, from]), rules);
            kinds.push((from, go));
        }

        let back = self.seeking.back;
        let sought = set![
            back,
            calling,
            returning,
            self.halted,
            self.frame_marks(),
            self.seeking.paused
        ];
        let mut drive = None;
        for _ in 0..TURNS {
            let mut rules = vec![
                rule![seekers, self.halted].run(0, self.cells.delete),
                rule![seekers, self.seeking.paused].run(1, run).run_all(0, drive),
            ];
            let to_kinds = kinds
                .iter()
                .map(|(from, go)| rule![seekers, from].run(0, *go).run_all(0, drive));
            rules.extend(to_kinds);
            drive = Some(self.gsub.rules("drive", Some(sought.clone()), rules));
        }
        let mut drive = drive.expect("there are turns");
        for _ in 0..DRIVES {
            let rule = rule![seekers].run_all(0, [drive; TURNS]);
            drive = self.gsub.rules("drive on", None, vec![rule]);
        }
        drive
    }

    /// What goes back to the start of a loop at a depth.
    fn backs(&self, depth: usize) -> Set {
        let back = self.seeking.back;
        set![back.at(depth), back.at(BLOCKS + depth)]
    }

    fn calls_of(&self, name: usize) -> Set {
        self.seeking.calling.range(name * PARENS..(name + 1) * PARENS)
    }

    /// Stops at a call of something that is not there.
    fn no_function(&mut self, halt: Lookup) -> Lookup {
        let unknown = self.cells.raise(self.gsub, Panic::Function);
        let raise = vec![rule![self.hot, self.head()].run(1, unknown)];
        let raise = self.gsub.rules("no such function", Some(self.head()), raise);
        self.gsub.rules(
            "unknown function",
            None,
            vec![rule![self.hot].run(0, raise).run(0, halt)],
        )
    }

    /// Pauses before the first instruction.
    fn after_entry(&mut self) -> Lookup {
        let entry = self.entry;
        self.gsub.replace("start", [(entry, [entry, self.seeking.paused])])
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
                    Part::Number(number @ 0..1000) => line.push(self.cells.literal.at(*number as usize)),
                    Part::Number(number) => line.extend(self.cells.var.encode(Shown::Number((*number).into()))),
                }
            }
            line.extend([self.cells.operand.at(0), self.vm.frames.at(0)]);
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
            Do(PrintString(3)), Do(Load(first)), Do(Print), Do(NewLine), Do(Increment(0)), Do(Back(0, false)),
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
