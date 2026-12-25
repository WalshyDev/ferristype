//! Turns tokens into instructions, in place.
//!
//! Each pass is one lookup that goes over the tokens once. First, brackets and operators learn how deep they are, by
//! looking at the one before them. After that, "the end of this operand" and "the end of this statement" are both the next
//! glyph of a certain kind and depth, which a filter finds in one step.
//!
//! The machine has one accumulator, so `a + b * c` becomes: load `a`, put it aside, load `b`, multiply by `c`, and add
//! what was put aside. Operators with something simple on the right skip the putting aside.

use crate::cells::{Cells, Op, STRING, STRINGS};
use crate::glyphs::{Family, Glyphs};
use crate::lexer::{Lexer, Token};
use crate::otl::{Gsub, Lookup, Rule};
use crate::set::{Glyph, Set};
use crate::vm::{
    BLOCKS, Code, FIRST_PART, Mark, NAMES, PAIRED, PARENS, PENDING, PENDING_PER_DEPTH, Tag, Vm, WIDEST_PAD,
};
use crate::{rule, set};

/// How many arguments a format string can take.
const FORMAT_ARGUMENTS: usize = 6;
const DEPTHS: usize = PARENS + 1;
const LEVELS: usize = BLOCKS + 1;
/// Methods that go through an array, or do something many times, count with the variable of the deepest `for`.
const HIDDEN: usize = BLOCKS - 1;
/// Which of the values that can be pending is what comes before the dot of a method.
const METHOD: usize = PENDING_PER_DEPTH - 1;

/// Binary operators, in the order of their glyphs.
const BINARY: [(Token, Level); 16] = [
    (Token::Add, Level::Sum),
    (Token::Sub, Level::Sum),
    (Token::Mul, Level::Product),
    (Token::Div, Level::Product),
    (Token::Rem, Level::Product),
    (Token::Eq, Level::Comparison),
    (Token::Ne, Level::Comparison),
    (Token::Lt, Level::Comparison),
    (Token::Le, Level::Comparison),
    (Token::Gt, Level::Comparison),
    (Token::Ge, Level::Comparison),
    (Token::And, Level::And),
    (Token::Or, Level::Or),
    (Token::Min, Level::Method),
    (Token::Max, Level::Method),
    (Token::Power, Level::Method),
];
const COMPOUND: [Token; 5] = [
    Token::AddAssign,
    Token::SubAssign,
    Token::MulAssign,
    Token::DivAssign,
    Token::RemAssign,
];

/// How tightly operators hold on to their sides.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Level {
    /// `.min(x)` and the like.
    Method,
    Product,
    Sum,
    Comparison,
    And,
    Or,
    /// `+=` and the like, which take everything up to the end of the statement.
    Compound,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Block {
    If,
    Else,
    While,
    Loop,
    For,
    Function,
    Main,
    Bare,
    Match,
}

const KINDS: [Block; 9] = [
    Block::If,
    Block::Else,
    Block::While,
    Block::Loop,
    Block::For,
    Block::Function,
    Block::Main,
    Block::Bare,
    Block::Match,
];

/// What happens at the end of a statement: storing to a name, returning, leaving a loop, storing to an array, or taking
/// one of the values of a tuple back.
const RETURNS: usize = NAMES;
const BREAKS: usize = RETURNS + 1;
const PUTS: usize = BREAKS + BLOCKS;
const PARTS: usize = PUTS + NAMES;
/// How many values a tuple can have.
const TUPLE: usize = 4;
/// How many it can have when it stays together, under one name.
const TUPLE_FIELDS: usize = 8;
const ENDINGS: usize = PARTS + TUPLE;

/// Where the values of a tuple wait. No operator uses these.
fn part(index: usize) -> Tag {
    Tag::Pending(FIRST_PART + index * PENDING_PER_DEPTH)
}

/// Tokens that know how deep they are.
#[derive(Clone, Copy)]
struct Placed {
    minus: Glyph,
    // by depth in parentheses
    open: Family,
    close: Family,
    comma: Family,
    binary: Family,
    /// Operators with only a name or a number on their right.
    simple: Family,
    simple_compound: Family,
    range: Family,
    unary: Family,
    /// Before everything that ends all operators, by how many parentheses that is in.
    boundary: Family,
    // the parentheses of `println!` and `print!`
    macro_open: Family,
    macro_comma: Family,
    macro_close: Family,
    // by depth in blocks
    open_brace: Family,
    close_brace: Family,
    opened: Family,
    closed: Family,
    semicolon: Family,
    assign: Family,
    compound_assign: Family,
    leave: Family,
    repeat: Family,
    ending: Family,
    compound: Family,
    // the arms of a `match`, until they know how deep they are
    /// The value that patterns are compared to.
    subject: Glyph,
    /// For a pattern, and for the last arm, which takes anything.
    open_arm: [Glyph; 2],
    close_arm: Glyph,
    parameter: Glyph,
    open_bracket: Family,
    close_bracket: Family,
    /// The semicolon of `[value; count]`.
    separator: Glyph,
    /// What each part of `[a, b]` and `(a, b)` belongs to, by the name of the array or by how many came before.
    array_open: Family,
    array_comma: Family,
    array_close: Family,
    array_separator: Family,
    array_fill: Family,
    tuple_open: Glyph,
    /// The start of a tuple that gets a name.
    named_tuple: Glyph,
    /// Prints all of it, by its name.
    print_array: Family,
    print_tuple: Family,
    tuple_comma: Family,
    tuple_close: Family,
    /// The parts of a `for` over an array that depend on its depth.
    array_loop: Family,
    array_check: Family,
    loop_name: Family,
    loop_end_name: Family,
    /// The instructions in [`WAITING`].
    waiting: Family,
    /// Names where they are declared: once and for all, with `mut`, or without a value.
    fixed: Family,
    mutable: Family,
    late: Family,
    /// Before those names, by how they are declared, and then by their level too.
    undeclared: Family,
    declared: Family,
    /// Names where they are declared, by their level, and ones that another one had already further out.
    plain: Family,
    shadow: Family,
    scope_start: Family,
    scope_end: Family,
    /// Something that is not right. The program does not start if there is one.
    wrong: Glyph,
    /// A second assignment to a name without `mut`.
    immutable: Glyph,
}

pub struct Compiler {
    placed: Placed,
    pub addable: Set,
}

/// How far a loop goes each turn.
#[derive(Clone, Copy)]
enum Step {
    One,
    Number(Glyph),
    Name(usize),
}

/// Instructions of loops with steps that do not have their name or their depth yet.
const WAITING: [Code; 10] = [
    Code::Distance(0),
    Code::Op(Op::Add, Tag::Name(0)),
    Code::Load(Tag::Name(0)),
    Code::Store(Tag::Name(0)),
    Code::Load(Tag::Limit(0)),
    Code::Store(Tag::Limit(0)),
    Code::ExitIfEmpty(0, false),
    Code::ExitIfEmpty(0, true),
    Code::LoopStart(0),
    Code::ExitIfZero(0),
];

fn has_name(code: Code) -> bool {
    WAITING[..4].contains(&code)
}

/// Those instructions, in order. Between the parts, the turns are counted, and the step is added or taken off.
fn steps_layout(is_reverse: bool) -> [Vec<Code>; 4] {
    let (name, left) = (Tag::Name(0), Tag::Limit(0));
    let mut first = vec![Code::Distance(0), Code::ExitIfEmpty(0, false)];
    if is_reverse {
        // the last one is where this starts
        first.extend([
            Code::Store(left),
            Code::Op(Op::Add, name),
            Code::Store(name),
            Code::Load(left),
        ]);
    }

    [
        first,
        vec![Code::Store(left), Code::Load(name)],
        vec![
            Code::Store(name),
            Code::LoopStart(0),
            Code::Load(left),
            Code::ExitIfZero(0),
            Code::Load(name),
        ],
        vec![Code::Store(name)],
    ]
}

/// How a name can be declared.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Declaration {
    Fixed,
    Mutable,
    /// Without a value.
    Late,
    Loop,
    Parameter,
}

/// The ways to say how wide a hole is, and what each one becomes.
const PADS: [Pad; 5] = [
    (Token::PadLeft, Mark::PadLeft),
    (Token::PadZeros, Mark::PadZeros),
    (Token::PadNumber, Mark::PadNumber),
    (Token::PadRight, Mark::PadRight),
    (Token::PadText, Mark::PadText),
];
type Pad = (Token, fn(usize) -> Mark);

const DECLARATIONS: [Declaration; 5] = [
    Declaration::Fixed,
    Declaration::Mutable,
    Declaration::Late,
    Declaration::Loop,
    Declaration::Parameter,
];

fn declared(kind: Declaration, level: usize) -> usize {
    kind as usize * LEVELS + level
}

/// How many levels have a check of their own for names that are declared again further in.
const EXACT_LEVELS: usize = 4;

/// How many uses of a name in an inner block one rule can find.
const RENAMED_AT_ONCE: usize = 8;

/// The number that a name has where it is declared again in an inner block.
fn other_name(name: usize) -> usize {
    NAMES - 1 - name
}

struct Builder<'a> {
    gsub: &'a mut Gsub,
    cells: &'a Cells,
    lexer: &'a Lexer,
    vm: &'a Vm,
    placed: Placed,
    /// Everything between the entry and the end, without gaps.
    visible: Set,
}

fn binary(depth: usize, operator: usize) -> usize {
    depth * BINARY.len() + operator
}

fn block(kind: Block, depth: usize) -> usize {
    kind as usize * BLOCKS + depth
}

impl Compiler {
    pub fn new(glyphs: &mut Glyphs, gsub: &mut Gsub, cells: &Cells, lexer: &Lexer, vm: &Vm) -> Self {
        let placed = Placed {
            minus: glyphs.mark("minus sign"),
            open: glyphs.marks("(", PARENS),
            close: glyphs.marks(")", PARENS),
            comma: glyphs.marks("comma", DEPTHS),
            binary: glyphs.marks("operator", DEPTHS * BINARY.len()),
            simple: glyphs.marks("simple operator", DEPTHS * BINARY.len()),
            simple_compound: glyphs.marks("simple compound operator", COMPOUND.len()),
            boundary: glyphs.marks("boundary", DEPTHS),
            range: glyphs.marks("range", DEPTHS * 2),
            unary: glyphs.marks("unary", DEPTHS * 2),
            macro_open: glyphs.marks("print (", 2),
            macro_comma: glyphs.marks("print comma", 2),
            macro_close: glyphs.marks("print )", 2),
            open_brace: glyphs.marks("{", BLOCKS),
            close_brace: glyphs.marks("}", BLOCKS),
            opened: glyphs.marks("block {", KINDS.len() * BLOCKS),
            closed: glyphs.marks("block }", KINDS.len() * BLOCKS),
            semicolon: glyphs.marks(";", LEVELS),
            assign: glyphs.marks("=", LEVELS),
            compound_assign: glyphs.marks("compound =", LEVELS * COMPOUND.len()),
            leave: glyphs.marks("return, break, continue", LEVELS * 3),
            repeat: glyphs.marks("while, loop", LEVELS * 2),
            ending: glyphs.marks("ending", LEVELS * ENDINGS),
            compound: glyphs.marks("compound operator", COMPOUND.len()),
            subject: glyphs.mark("subject"),
            open_arm: ["arm {", "last arm {"].map(|name| glyphs.mark(name)),
            close_arm: glyphs.mark("arm }"),
            parameter: glyphs.mark("parameter"),
            open_bracket: glyphs.marks("[", PARENS),
            close_bracket: glyphs.marks("]", PARENS),
            separator: glyphs.mark("array ;"),
            array_open: glyphs.marks("array [", NAMES),
            array_comma: glyphs.marks("array comma", NAMES),
            array_close: glyphs.marks("array ]", NAMES),
            array_separator: glyphs.marks("array separator", NAMES),
            array_fill: glyphs.marks("array fill", NAMES),
            tuple_open: glyphs.mark("tuple ("),
            named_tuple: glyphs.mark("named tuple ("),
            print_array: glyphs.marks("print array", NAMES),
            print_tuple: glyphs.marks("print tuple", NAMES),
            tuple_comma: glyphs.marks("tuple comma", TUPLE),
            tuple_close: glyphs.marks("tuple )", TUPLE),
            array_loop: glyphs.marks("array loop", BLOCKS),
            array_check: glyphs.marks("array check", BLOCKS),
            loop_name: glyphs.marks("loop name", NAMES),
            loop_end_name: glyphs.marks("loop end name", NAMES),
            waiting: glyphs.marks("waiting", WAITING.len()),
            fixed: glyphs.marks("fixed name", NAMES),
            mutable: glyphs.marks("mutable name", NAMES),
            late: glyphs.marks("late name", NAMES),
            undeclared: glyphs.marks("declaration", DECLARATIONS.len()),
            declared: glyphs.marks("declaration on level", DECLARATIONS.len() * LEVELS),
            plain: glyphs.marks("declared name", NAMES * LEVELS),
            shadow: glyphs.marks("shadow", NAMES * LEVELS),
            scope_start: glyphs.marks("start of shadow", NAMES * LEVELS),
            scope_end: glyphs.marks("end of shadow", NAMES),
            wrong: glyphs.mark("wrong"),
            immutable: glyphs.mark("immutable"),
        };
        let arrays = set![
            placed.array_open,
            placed.array_comma,
            placed.array_close,
            placed.array_separator,
            placed.array_fill
        ];
        let addable = set![
            placed.ending,
            placed.loop_end_name,
            placed.array_check,
            placed.plain,
            placed.scope_start,
            placed.scope_end,
            arrays
        ];
        let first = placed.minus;
        let tokens = set![
            lexer.all_tokens(),
            lexer.names,
            lexer.piece_tokens,
            lexer.same_tokens,
            lexer.end,
            cells.var.all(),
            vm.code
        ];
        let visible = set![tokens, first..=placed.immutable];

        let mut builder = Builder {
            gsub,
            cells,
            lexer,
            vm,
            placed,
            visible,
        };
        builder.widths();
        builder.methods();
        builder.declarations();
        builder.operands();
        builder.commas_between_arms();
        builder.grammar();
        builder.separators();
        builder.parentheses();
        builder.arms();
        builder.levels();
        builder.shadows();
        builder.mutability();
        builder.tuples_as_arrays();
        builder.loops_over_literals();
        builder.arrays();
        builder.tuples();
        builder.prints();
        builder.blocks();
        builder.leaving();
        builder.functions();
        builder.array_loops();
        builder.assignments();
        builder.unary();
        builder.operators();
        builder.parts();
        builder.indexes();
        builder.calls();
        builder.format();
        builder.endings();
        builder.steps();
        builder.for_loops();
        builder.instructions();
        builder.finish();

        Self { placed, addable }
    }

    /// The program does not start if either of these is anywhere in it.
    pub fn wrong(&self) -> Glyph {
        self.placed.wrong
    }

    pub fn immutable(&self) -> Glyph {
        self.placed.immutable
    }
}

impl Builder<'_> {
    fn token(&self, token: Token) -> Set {
        self.lexer.token(token).into()
    }

    fn code(&self, code: Code) -> Glyph {
        self.vm.glyph(code)
    }

    fn pass(&mut self, name: &str, filter: Option<Set>, rules: Vec<Rule>) {
        let lookup = self.gsub.rules(name, filter, rules);
        self.gsub.pass(lookup);
    }

    /// Changes glyphs wherever they are, which costs nothing.
    fn change(&mut self, name: &str, entries: Vec<(Glyph, Vec<Glyph>)>) {
        let lookup = self.gsub.replace(name, entries);
        self.gsub.pass(lookup);
    }

    fn to(&mut self, name: &str, from: impl Into<Set>, to: Glyph) -> Lookup {
        let from: Set = from.into();
        self.gsub
            .replace(name, from.iter().map(|glyph| (glyph, [to])).collect::<Vec<_>>())
    }

    fn before(&mut self, name: &str, at: &Set, inserted: Glyph) -> Lookup {
        self.gsub.replace(
            name,
            at.iter().map(|glyph| (glyph, [inserted, glyph])).collect::<Vec<_>>(),
        )
    }

    /// Makes room after glyphs for a pass that inserts things further to the right.
    fn add_gaps(&mut self, after: &Set, count: usize) {
        let gaps = vec![self.lexer.gap; count];
        self.change(
            "gaps",
            after
                .iter()
                .map(|glyph| (glyph, [&[glyph], gaps.as_slice()].concat()))
                .collect(),
        );
    }

    fn remove_gaps(&mut self) {
        self.change("no gaps", vec![(self.lexer.gap, vec![])]);
    }

    fn blocks_of(&self, family: Family, kinds: &[Block]) -> Set {
        kinds
            .iter()
            .flat_map(|&kind| (0..BLOCKS).map(move |depth| family.at(block(kind, depth))))
            .collect()
    }

    // ---- finding out where things are -------------------------------------------------------------------------------

    /// How a hole wants its value goes in the output, before and after it.
    fn widths(&mut self) {
        let delete = self.cells.delete;
        let small = self.cells.var.small;
        let mark = |mark: Mark| self.vm.glyph(Code::PrintMark(mark.index()));
        let mut rules = Vec::new();
        for (token, kind) in PADS {
            let to_mark = (1..=WIDEST_PAD).map(|width| (small.at(width), [mark(kind(width))]));
            let to_mark = self.gsub.replace("width", to_mark.collect::<Vec<_>>());
            let rule = rule![self.token(token), small.range(1..WIDEST_PAD + 1)];
            rules.push(rule.run(1, to_mark).run(0, delete));
        }
        let quotes = [
            (Token::QuoteBefore, Mark::QuoteBefore),
            (Token::QuoteAfter, Mark::QuoteAfter),
        ];
        let quotes = quotes.map(|(token, kind)| (self.lexer.token(token), [mark(kind)]));
        let to_quotes = self.gsub.replace("quotes", quotes);
        rules.push(rule![Set::from_iter(quotes.map(|(token, _)| token))].run(0, to_quotes));
        self.pass("widths", None, rules);
    }

    /// Takes away the punctuation of methods.
    fn methods(&mut self) {
        let delete = self.cells.delete;
        let [dot, open, close] = [Token::Dot, Token::OpenParen, Token::CloseParen].map(|token| self.token(token));
        let without = self.lexer.any(&[
            Token::Length,
            Token::Absolute,
            Token::IsEmpty,
            Token::Sum,
            Token::Reverse,
            Token::Enumerate,
        ]);
        let with = self.lexer.any(&[
            Token::Push,
            Token::Swap,
            Token::Contains,
            Token::Min,
            Token::Max,
            Token::Power,
        ]);
        let step = set![self.cells.var.small, self.lexer.names];
        let nothing = rule![dot, self.token(Token::Iterate), open, close];
        let (open_bracket, close_bracket) = (
            self.lexer.token(Token::OpenBracket),
            self.lexer.token(Token::CloseBracket),
        );
        let to_open = self.to("start of field", dot.clone(), open_bracket);
        let field = self.cells.var.small;
        let fields = field.iter().map(|field| (field, [field, close_bracket]));
        let to_close = self.gsub.replace("end of field", fields.collect::<Vec<_>>());
        let rules = vec![
            rule![dot, field].run(1, to_close).run(0, to_open),
            rule![dot, without, open, close]
                .run(3, delete)
                .run(2, delete)
                .run(0, delete),
            rule![dot, with].run(0, delete),
            rule![dot, self.token(Token::StepBy), open, step, close]
                .run(4, delete)
                .run(2, delete)
                .run(0, delete),
            (0..4).rev().fold(nothing, |rule, position| rule.run(position, delete)),
        ];
        self.pass("methods", None, rules);
    }

    /// Tells the semicolon of `[value; count]` from the ones that end statements.
    fn separators(&mut self) {
        let [open, close, semicolon] =
            [Token::OpenBracket, Token::CloseBracket, Token::Semicolon].map(|token| self.token(token));
        let change = self.to("separator", semicolon.clone(), self.placed.separator);
        let rules = vec![rule![semicolon].back([open.clone()]).run(0, change)];
        self.pass("separators", Some(set![open, close, semicolon]), rules);
        let trailing = rule![
            self.token(Token::Comma),
            set![close, self.lexer.any(&[Token::CloseParen, Token::CloseBrace])]
        ]
        .run(0, self.cells.delete);
        self.pass("commas at the end", None, vec![trailing]);

        let names = self.lexer.names;
        let length = i32::from(self.code(Code::Length(0))) - i32::from(names.at(0));
        let length = self.gsub.shift("length of", vec![(names.into(), length)]);
        let is_empty = self.lexer.token(Token::IsEmpty);
        let compare = [self.code(Code::OpNumber(Op::Eq)), self.cells.var.small.at(0)];
        let compare = self.gsub.replace("is empty", [(is_empty, compare)]);
        let sum = names.iter().enumerate().map(|(name, glyph)| (glyph, self.sum(name)));
        let sum = self.gsub.replace("sum", sum.collect::<Vec<_>>());
        let rules = vec![
            rule![names, self.token(Token::Length)]
                .run(1, self.cells.delete)
                .run(0, length),
            rule![names, is_empty].run(1, compare).run(0, length),
            rule![names, self.token(Token::Sum)]
                .run(1, self.cells.delete)
                .run(0, sum),
        ];
        self.pass("lengths", None, rules);
        self.change(
            "absolute",
            vec![(self.lexer.token(Token::Absolute), vec![self.code(Code::Absolute)])],
        );
    }

    /// `let t = (a, b)` is the same as an array, because `t.1` already became `t[1]`.
    fn tuples_as_arrays(&mut self) {
        let placed = self.placed;
        let (open, close, comma) = (placed.open.at(0), placed.close.at(0), placed.comma.at(1));
        let to_open = self.to("start of tuple with a name", open, placed.named_tuple);
        let to_close = self.to("end of tuple with a name", close, placed.close_bracket.at(0));
        let rules = (1..=TUPLE_FIELDS - 1)
            .map(|commas| {
                let commas = std::iter::repeat_n(Set::from(comma), commas);
                let row: Vec<Set> = std::iter::once(open.into())
                    .chain(commas)
                    .chain([close.into()])
                    .collect();
                let last = row.len() - 1;
                Rule::new(row).run(last, to_close).run(0, to_open)
            })
            .collect();
        let find = self
            .gsub
            .rules("tuple with a name", Some(set![open, close, comma]), rules);
        let rule = rule![self.lexer.names, placed.assign, open].run(2, find);
        self.pass("tuples as arrays", None, vec![rule]);
    }

    /// Goes through an array and does something with the index of each item, unless `is_last` says to stop.
    fn each_item(&self, name: usize, then: &[Code]) -> Vec<Glyph> {
        let index = Tag::Limit(HIDDEN);
        let zero = self.cells.var.small.at(0);
        let start = [
            Code::Store(index),
            Code::LoopStart(HIDDEN),
            Code::Load(index),
            Code::HasItem(name),
            Code::ExitIfFalse(HIDDEN),
            Code::Load(index),
            Code::Index(name),
        ];
        let end = [Code::NextItem(HIDDEN), Code::Back(HIDDEN, false)];
        let codes = start.iter().chain(then).chain(&end).map(|&code| self.code(code));

        [self.code(Code::LoadNumber), zero].into_iter().chain(codes).collect()
    }

    fn sum(&self, name: usize) -> Vec<Glyph> {
        let zero = self.cells.var.small.at(0);
        let store = self.code(Code::Store(Tag::Right));
        let add = [Code::Op(Op::Add, Tag::Right), Code::Store(Tag::Right)];
        [
            vec![self.code(Code::LoadNumber), zero, store],
            self.each_item(name, &add),
            vec![self.code(Code::Load(Tag::Right))],
        ]
        .concat()
    }

    /// Whether the accumulator is in an array. The loop stops at the first item that is the same.
    fn contains(&self, name: usize) -> Vec<Glyph> {
        let find = [Code::Op(Op::Ne, Tag::Right), Code::ExitIfFalse(HIDDEN)];
        let is_found = [Code::Load(Tag::Limit(HIDDEN)), Code::HasItem(name)];
        [
            vec![self.code(Code::Store(Tag::Right))],
            self.each_item(name, &find),
            is_found.map(|code| self.code(code)).into(),
        ]
        .concat()
    }

    /// What a method with an argument does once that is there. What comes before the dot is pending.
    fn method(&self, token: Token, slot: usize) -> Vec<Glyph> {
        let left = Tag::Pending(slot);
        let count = Tag::Limit(HIDDEN);
        let one = self.cells.var.small.at(1);
        let glyphs = |codes: &[Code]| codes.iter().map(|&code| self.code(code)).collect::<Vec<_>>();
        if token == Token::Power {
            let head = [
                Code::LoopStart(HIDDEN),
                Code::Load(count),
                Code::ExitIfZero(HIDDEN),
                Code::OpNumber(Op::Sub),
            ];
            let body = [
                Code::Store(count),
                Code::Load(Tag::Right),
                Code::OpPending(Op::Mul, slot),
                Code::Store(Tag::Right),
                Code::Back(HIDDEN, false),
                Code::Load(Tag::Right),
            ];
            return [
                glyphs(&[Code::Store(count), Code::LoadNumber]),
                vec![one, self.code(Code::Store(Tag::Right))],
                glyphs(&head),
                vec![one],
                glyphs(&body),
            ]
            .concat();
        }

        let is_left = if token == Token::Min { Op::Lt } else { Op::Gt };
        glyphs(&[
            Code::Store(Tag::Right),
            Code::Load(left),
            Code::Op(is_left, Tag::Right),
            Code::Or(slot),
            Code::Load(Tag::Right),
            Code::Store(left),
            Code::Decided(slot),
            Code::Load(left),
        ])
    }

    /// `for x in [a, b]` first makes an array with the name `x`, which does not get in the way of the variable.
    fn loops_over_literals(&mut self) {
        let placed = self.placed;
        let names = self.lexer.names;
        let delete = self.cells.delete;
        let (open, close) = (placed.open_bracket.at(0), placed.close_bracket.at(0));
        let [for_token, in_token] = [Token::For, Token::In].map(|token| self.lexer.token(token));
        let begin = self.to("start of array", open, placed.array_open.at(0));
        let to_make = self.to("make array to go through", for_token, self.code(Code::NewArray(0)));
        let vector = self.token(Token::Vector);

        let mut rules = Vec::new();
        for (index, name) in names.iter().enumerate() {
            let by_name = self.cells.add[index];
            let header = [(close, [close, for_token, name, in_token, name])];
            let header = self.gsub.replace("go through array", header);
            let find = vec![rule![name, close].run(1, header)];
            let find = self.gsub.rules("end of array", Some(close.into()), find);
            for has_vector in [false, true] {
                let row = [Set::from(for_token), name.into(), in_token.into()].into_iter();
                let row = row.chain(has_vector.then(|| vector.clone())).chain([open.into()]);
                let rule = Rule::new(row).run(1, find);
                let open = 3 + usize::from(has_vector);
                let rule = rule.run(open, begin).run(open, by_name);
                let rule = (1..open).rev().fold(rule, |rule, position| rule.run(position, delete));
                rules.push(rule.run(0, to_make).run(0, by_name));
            }
        }
        self.pass("loops over literals", None, rules);
    }

    /// Finds arrays that get a name, and assignments to items.
    fn arrays(&mut self) {
        let placed = self.placed;
        let names = self.lexer.names;
        let delete = self.cells.delete;
        let (open, close) = (
            Set::from(placed.open_bracket.at(0)),
            Set::from(placed.close_bracket.at(0)),
        );
        let vector = self.token(Token::Vector);
        let assign: Set = placed.assign.into();
        let make = i32::from(self.code(Code::NewArray(0))) - i32::from(names.at(0));
        let make = self.gsub.shift("make array", vec![(names.into(), make)]);
        let aside = self.to("index aside", close.clone(), self.code(Code::Aside));
        let forget = self.gsub.rules(
            "forget brackets",
            None,
            vec![rule![names, open].run(1, delete).run(0, delete)],
        );
        let is_put = vec![rule![names, self.code(Code::Aside)].run(0, forget)];
        let is_put = self
            .gsub
            .rules("is put", Some(set![close, self.code(Code::Aside)]), is_put);

        let mut rules = vec![
            rule![names, assign, vector, open, close]
                .run(4, delete)
                .run(3, delete)
                .run(2, delete)
                .run(1, delete)
                .run(0, make),
            rule![names, assign, open, close]
                .run(3, delete)
                .run(2, delete)
                .run(1, delete)
                .run(0, make),
        ];
        let tuple = placed.named_tuple;
        let begin = self.to("start of array", set![open, tuple], placed.array_open.at(0));
        let make_tuple = i32::from(self.code(Code::NewTuple(0))) - i32::from(names.at(0));
        let make_tuple = self.gsub.shift("make tuple", vec![(names.into(), make_tuple)]);
        let ending = |level: usize| placed.ending.at(level * ENDINGS + PUTS);
        let put = (0..LEVELS).map(|level| (placed.assign.at(level), [ending(level)]));
        let put = self.gsub.replace("put at end", put.collect::<Vec<_>>());
        for (index, name) in names.iter().enumerate() {
            let by_name = self.cells.add[index];
            rules.push(
                rule![name, assign, vector, open]
                    .run(3, begin)
                    .run(3, by_name)
                    .run(2, delete)
                    .run(1, delete)
                    .run(0, make),
            );
            for (open, make) in [(open.clone(), make), (tuple.into(), make_tuple)] {
                let rule = rule![name, assign, open].run(2, begin).run(2, by_name);
                rules.push(rule.run(1, delete).run(0, make));
            }

            let compounds = (0..LEVELS * COMPOUND.len()).map(|at| {
                let (level, operator) = (at / COMPOUND.len(), at % COMPOUND.len());
                let after = [
                    ending(level),
                    self.vm.glyph(Code::LoadAside(index)),
                    placed.compound.at(operator),
                ];
                (placed.compound_assign.at(at), after)
            });
            let compounds = self
                .gsub
                .replace("change and put at end", compounds.collect::<Vec<_>>());
            let targets = vec![
                rule![close, assign].run(1, put).run(1, by_name).run(0, aside),
                rule![close, placed.compound_assign]
                    .run(1, compounds)
                    .run(1, by_name)
                    .run(0, aside),
            ];
            let targets = self.gsub.rules("target", None, targets);
            let find = vec![rule![name, close].run(1, targets).run(0, is_put)];
            let find = self.gsub.rules("end of index", Some(close.clone()), find);
            rules.push(rule![name, open].run(0, find));
        }
        self.pass("arrays", None, rules);
    }

    /// `(a, b) = (c, d)` puts every value aside, and then takes them back one by one.
    fn tuples(&mut self) {
        let placed = self.placed;
        let names = self.lexer.names;
        let delete = self.cells.delete;
        let (open, close, comma) = (placed.open.at(0), placed.close.at(0), placed.comma.at(1));
        let to_ending = self
            .gsub
            .shift("store part", vec![(names.into(), names.distance_to(placed.ending))]);
        let begin = self.to("start of tuple", open, placed.tuple_open);
        let load: Vec<Lookup> = (0..TUPLE)
            .map(|index| self.to("load part", set![open, comma], placed.ending.at(PARTS + index)))
            .collect();
        let mut rules = Vec::new();
        for level in 0..LEVELS {
            let to_level = self.cells.add[level * ENDINGS];
            for count in 2..=TUPLE {
                let mut row: Vec<Set> = Vec::new();
                for index in 0..count {
                    row.push(if index == 0 { open.into() } else { comma.into() });
                    row.push(names.into());
                }
                row.extend([close.into(), placed.assign.at(level).into(), open.into()]);
                let rule = Rule::new(row)
                    .run(2 * count + 2, begin)
                    .run(2 * count + 1, delete)
                    .run(2 * count, delete);
                let rule = (0..count).fold(rule, |rule, index| {
                    let rule = rule.run(2 * index, load[index]).run(2 * index, to_level);
                    rule.run(2 * index + 1, to_ending).run(2 * index + 1, to_level)
                });
                rules.push(rule);
            }
        }
        self.pass("tuples", None, rules);
    }

    /// The parts of arrays and tuples. Each one learns what it belongs to from the one before it.
    fn parts(&mut self) {
        let placed = self.placed;
        let (comma, close) = (placed.comma.at(1), placed.close.at(0));
        let (close_bracket, separator) = (placed.close_bracket.at(0), placed.separator);
        let opens = set![placed.open.at(0), placed.open_bracket.at(0)];
        let any = set![comma, close, close_bracket, separator];
        let mut rules = Vec::new();
        let entries = [
            (comma, [placed.array_comma.at(0)]),
            (close_bracket, [placed.array_close.at(0)]),
            (separator, [placed.array_separator.at(0)]),
        ];
        let next = self.gsub.replace("part of array", entries);
        let fill = self.to("end of fill", close_bracket, placed.array_fill.at(0));
        for (name, &by_name) in self.cells.add.iter().enumerate().take(NAMES) {
            let before = set![placed.array_open.at(name), placed.array_comma.at(name)];
            rules.push(rule![any].back([before]).run(0, next).run(0, by_name));
            rules.push(
                rule![close_bracket]
                    .back([placed.array_separator.at(name).into()])
                    .run(0, fill)
                    .run(0, by_name),
            );
        }
        for index in 0..TUPLE {
            let entries = [
                (comma, [placed.tuple_comma.at(index)]),
                (close, [placed.tuple_close.at(index)]),
            ];
            let next = self.gsub.replace("part of tuple", entries);
            let before = if index == 0 {
                placed.tuple_open
            } else {
                placed.tuple_comma.at(index - 1)
            };
            rules.push(rule![any].back([before.into()]).run(0, next));
        }
        let arrays = set![
            placed.array_open,
            placed.array_comma,
            placed.array_close,
            placed.array_separator,
            placed.array_fill
        ];
        let tuples = set![placed.tuple_open, placed.tuple_comma, placed.tuple_close];
        self.pass(
            "parts of arrays and tuples",
            Some(set![any, opens, arrays, tuples]),
            rules,
        );

        let mut entries = vec![(placed.tuple_open, vec![])];
        for name in 0..NAMES {
            let push = self.code(Code::Push(name));
            entries.push((placed.array_open.at(name), vec![]));
            entries.push((placed.array_fill.at(name), vec![self.code(Code::Fill(name))]));
            for family in [placed.array_comma, placed.array_close, placed.array_separator] {
                entries.push((family.at(name), vec![push]));
            }
        }
        for index in 0..TUPLE {
            let store = self.code(Code::Store(part(index)));
            entries.extend([placed.tuple_comma, placed.tuple_close].map(|family| (family.at(index), vec![store])));
        }
        self.change("arrays and tuples", entries);
    }

    /// `a[b]`, `a.push(b)` and `a.swap(b, c)`. The index comes first, and then what to do with it.
    fn indexes(&mut self) {
        let placed = self.placed;
        let names = self.lexer.names;
        let delete = self.cells.delete;
        let (comma, close) = (Set::from(placed.comma.at(1)), Set::from(placed.close.at(0)));
        let aside = self.to("first index", comma.clone(), self.code(Code::Aside));
        let open: Set = placed.open.at(0).into();
        let to_index = self.to("index", placed.close_bracket, self.code(Code::Index(0)));
        let push = self.to("push", close.clone(), self.code(Code::Push(0)));
        let swap = self.to("swap", close.clone(), self.code(Code::SwapItems(0)));
        // what comes after the name, for each name
        let by_name = |rest: Vec<Set>, then: Lookup| -> Vec<Rule> {
            let last = rest.len();
            let rules = names.iter().zip(&self.cells.add).map(|(name, &add)| {
                let row = std::iter::once(Set::from(name)).chain(rest.iter().cloned());
                Rule::new(row).run(last, then).run(last, add)
            });
            rules.collect()
        };
        let push = by_name(vec![close.clone()], push);
        let push = self.gsub.rules("end of push", Some(close.clone()), push);
        let searches: Vec<Lookup> = (0..NAMES)
            .map(|name| {
                let search = self.contains(name);
                let search = placed.close.iter().map(|close| (close, search.clone()));
                self.gsub.replace("search", search.collect::<Vec<_>>())
            })
            .collect();
        let swap = by_name(vec![comma.clone(), close.clone()], swap);
        let swap = swap.into_iter().map(|rule| rule.run(1, aside)).collect();
        let swap = self.gsub.rules("end of swap", Some(set![comma, close]), swap);

        let mut rules = Vec::new();
        for (token, end) in [(Token::Push, push), (Token::Swap, swap)] {
            let rule = rule![names, self.token(token), open].run(0, end);
            rules.push(rule.run(2, delete).run(1, delete).run(0, delete));
        }
        for depth in 0..PARENS {
            let close: Set = placed.close.at(depth).into();
            let find = names.iter().zip(&searches);
            let find = find.map(|(name, &search)| rule![name, close].run(1, search)).collect();
            let find = self.gsub.rules("end of contains", Some(close), find);
            let rule = rule![names, self.token(Token::Contains), placed.open.at(depth)].run(0, find);
            rules.push(rule.run(2, delete).run(1, delete).run(0, delete));

            let close: Set = placed.close_bracket.at(depth).into();
            let find = by_name(vec![close.clone()], to_index);
            let find = self.gsub.rules("end of index", Some(close), find);
            rules.push(
                rule![names, placed.open_bracket.at(depth)]
                    .run(0, find)
                    .run(1, delete)
                    .run(0, delete),
            );
        }
        self.pass("indexes", None, rules);
    }

    /// `for x in array {`, with a hidden index where other loops have their limit.
    fn array_loops(&mut self) {
        let placed = self.placed;
        let names = self.lexer.names;
        let opened = |depth| placed.opened.at(block(Block::For, depth));
        self.add_gaps(&self.blocks_of(placed.opened, &[Block::For]), 3);

        let check = |name| [self.vm.glyph(Code::HasItem(name)), placed.array_check.at(0)];
        let load = |name| self.vm.glyph(Code::Index(name));
        let item = |(index, name)| (name, [check(index).as_slice(), &[load(index)]].concat());
        let item = self
            .gsub
            .replace("next item", names.iter().enumerate().map(item).collect::<Vec<_>>());
        let is_there = names.iter().enumerate().map(|(index, name)| (name, check(index)));
        let is_there = self.gsub.replace("check item", is_there.collect::<Vec<_>>());
        let load = names.iter().enumerate().map(|(index, name)| (name, [load(index)]));
        let load = self.gsub.replace("load item", load.collect::<Vec<_>>());
        let first_store = self.code(Code::Store(Tag::Name(0)));
        let stores = Set::from(first_store..=first_store + NAMES as Glyph - 1);
        let headers = self.blocks_of(placed.opened, &[Block::For]);
        let store = self.to("store item", headers, self.code(Code::Store(Tag::Name(0))));
        let mut rules = Vec::new();
        for depth in 0..BLOCKS {
            let start = self.to("start of array loop", placed.loop_name, placed.array_loop.at(depth));
            for name in 0..NAMES {
                let rule = rule![placed.loop_name.at(name), names, placed.boundary, opened(depth)];
                rules.push(
                    rule.run(3, store)
                        .run(3, self.cells.add[name])
                        .run(1, item)
                        .run(2, self.cells.add[depth])
                        .run(0, start),
                );
                let rule = rule![
                    placed.loop_name.at(name),
                    names,
                    stores,
                    names,
                    placed.boundary,
                    opened(depth)
                ];
                rules.push(
                    rule.run(5, store)
                        .run(5, self.cells.add[name])
                        .run(3, load)
                        .run(1, is_there)
                        .run(2, self.cells.add[depth])
                        .run(0, start),
                );
            }
        }
        self.pass("array loops", None, rules);
        self.remove_gaps();
    }

    /// Puts what kind of declaration it is before every name that is declared.
    fn declarations(&mut self) {
        let placed = self.placed;
        let names = self.lexer.names;
        let [start, mutable, end, open, comma] =
            [Token::Let, Token::Mut, Token::Semicolon, Token::OpenParen, Token::Comma].map(|token| self.token(token));
        let (function, for_token) = (self.token(Token::Fn), self.token(Token::For));
        let delete = self.cells.delete;
        let refuse = self.to("mutable loop variable", mutable.clone(), placed.wrong);

        let words = set![start, mutable];
        let to_kind = DECLARATIONS.map(|kind| self.to("kind of declaration", words.clone(), self.undeclared(kind)));
        let before_name = DECLARATIONS.map(|kind| {
            let entries = names.iter().map(|name| (name, [self.undeclared(kind), name]));
            self.gsub.replace("declaration", entries.collect::<Vec<_>>())
        });
        let [fixed, changing, late, looped, parameter] = DECLARATIONS.map(|kind| kind as usize);
        let next = |kind: usize| [comma.clone(), names.into(), self.undeclared(DECLARATIONS[kind]).into()];
        let function_start = [open.clone(), names.into(), function];
        let rules = vec![
            rule![for_token, mutable].run(1, refuse),
            rule![start, names, end].run(0, to_kind[late]),
            rule![start, mutable, names, end].run(1, to_kind[late]).run(0, delete),
            rule![start, names].run(0, to_kind[fixed]),
            rule![start, mutable, names].run(1, to_kind[changing]).run(0, delete),
            rule![mutable, names]
                .back(function_start.clone())
                .run(0, to_kind[parameter]),
            rule![mutable, names].back(next(parameter)).run(0, to_kind[parameter]),
            rule![mutable, names].run(0, to_kind[changing]),
            rule![for_token, names].run(1, before_name[looped]),
            rule![names].back(function_start).run(0, before_name[parameter]),
            rule![names].back(next(parameter)).run(0, before_name[parameter]),
            rule![names].back([open.clone(), start]).run(0, before_name[fixed]),
            rule![names].back([open, for_token]).run(0, before_name[looped]),
            rule![names].back(next(fixed)).run(0, before_name[fixed]),
            rule![names].back(next(changing)).run(0, before_name[fixed]),
            rule![names].back(next(looped)).run(0, before_name[looped]),
        ];
        self.pass("declarations", None, rules);
    }

    /// The glyph before a name that is declared, until it knows its level.
    fn undeclared(&self, kind: Declaration) -> Glyph {
        self.placed.undeclared.at(kind as usize)
    }

    /// A name that is declared again in a block of a block gets another number in there, so that the outer one is still
    /// what it was after that. The numbers for that come from the end.
    fn shadows(&mut self) {
        let placed = self.placed;
        let names = self.lexer.names;
        let kinds = |kinds: &[Declaration]| -> Set {
            let glyphs = kinds
                .iter()
                .flat_map(|&kind| (0..LEVELS).map(move |level| declared(kind, level)));
            glyphs.map(|index| placed.declared.at(index)).collect()
        };
        let in_statement = kinds(&[Declaration::Fixed, Declaration::Mutable, Declaration::Late]);
        let before_block = kinds(&[Declaration::Loop, Declaration::Parameter]);

        let to_plain = self.to("name of declaration", names, placed.plain.at(0));
        let to_shadow = vec![(placed.plain.into(), placed.plain.distance_to(placed.shadow))];
        let to_shadow = self.gsub.shift("shadow", to_shadow);
        let mut rules = Vec::new();
        for (index, name) in names.iter().enumerate() {
            let first = index * LEVELS;
            let checks: Vec<Lookup> = (0..=EXACT_LEVELS)
                .map(|outer| self.shadow_check(first, outer, to_shadow))
                .collect();
            for kind in DECLARATIONS {
                let is_before_block = matches!(kind, Declaration::Loop | Declaration::Parameter);
                for level in 0..LEVELS {
                    let own = (level + usize::from(is_before_block)).min(LEVELS - 1);
                    let rule = rule![placed.declared.at(declared(kind, level)), name]
                        .run(1, to_plain)
                        .run(1, self.cells.add[index * LEVELS + own]);
                    // a function has its own names anyway
                    let has_checks = kind != Declaration::Parameter && own > 0;
                    let checks = checks.iter().take(own + 1).filter(|_| has_checks);
                    rules.push(rule.run_all(1, checks.copied()));
                }
            }
        }
        self.pass("names of declarations", None, rules);
        self.scopes(&in_statement, &before_block);

        let settle = [
            (Declaration::Fixed, placed.fixed),
            (Declaration::Mutable, placed.mutable),
            (Declaration::Late, placed.late),
            (Declaration::Loop, placed.fixed),
            (Declaration::Parameter, placed.mutable),
        ];
        let settle = settle.map(|(kind, to)| {
            let entries = (0..NAMES * LEVELS).flat_map(|at| {
                let name = at / LEVELS;
                [
                    (placed.plain.at(at), [to.at(name)]),
                    (placed.shadow.at(at), [to.at(other_name(name))]),
                ]
            });
            let settle = self.gsub.replace("declared name", entries.collect::<Vec<_>>());
            rule![kinds(&[kind]), set![placed.plain, placed.shadow]]
                .run(1, settle)
                .run(0, self.cells.delete)
        });
        self.pass("declared names", None, settle.into());
    }

    /// Makes a declaration a shadow if there is one on an outer level that it can see, which is in a block that is still
    /// open. `first` is where the levels of the name start. The last check is for all of the levels that are left, and
    /// takes blocks that are closed for open ones.
    fn shadow_check(&mut self, first: usize, outer: usize, to_shadow: Lookup) -> Lookup {
        let placed = self.placed;
        let on_level = |level: usize| set![placed.plain.at(first + level), placed.shadow.at(first + level)];
        let is_exact = outer < EXACT_LEVELS;
        let last = if is_exact { outer } else { LEVELS - 1 };

        let mut filter: Set = (outer..=last)
            .flat_map(|level| on_level(level).iter().collect::<Vec<_>>())
            .collect();
        if outer > 0 {
            filter = set![filter, placed.close_brace.range(0..outer)];
        }

        let rules = (outer.max(1)..LEVELS).map(|level| {
            let seen: Set = (outer..=last.min(level))
                .flat_map(|other| {
                    let plain = (other < level).then_some(placed.plain.at(first + other));
                    plain.into_iter().chain([placed.shadow.at(first + other)])
                })
                .collect();
            rule![placed.plain.at(first + level)].back([seen]).run(0, to_shadow)
        });
        let rules = rules.collect();
        self.gsub.rules("is a shadow", Some(filter), rules)
    }

    /// Finds where each shadow starts and ends, and gives the name its other number in between.
    fn scopes(&mut self, in_statement: &Set, before_block: &Set) {
        let placed = self.placed;
        self.add_gaps(&placed.shadow.into(), 2);
        let start = |level: usize| placed.scope_start.at(level);
        let after_statement = placed.semicolon.iter().enumerate();
        let after_statement = after_statement.map(|(level, end)| (end, [start(level), end]));
        let in_block = placed.open_brace.iter().enumerate();
        let in_block = in_block.map(|(depth, open)| (open, [start(depth + 1), open]));
        let starts: Vec<_> = after_statement.chain(in_block).collect();
        let start = self.gsub.replace("start of scope", starts);
        let end = self.before("end of scope", &placed.close_brace.into(), placed.scope_end.at(0));
        let mut rules = Vec::new();
        for level in 1..LEVELS {
            let shadow = |name: usize| placed.shadow.at(name * LEVELS + level);
            let here: Set = (0..NAMES).map(shadow).collect();
            let close = placed.close_brace.at(level - 1);
            let to_end = (0..NAMES).map(|name| rule![shadow(name), close].run(1, end).run(1, self.cells.add[name]));
            let to_end = to_end.collect();
            let to_end = self.gsub.rules("find end of scope", Some(close.into()), to_end);
            for (kinds, at) in [
                (in_statement, placed.semicolon.at(level)),
                (before_block, placed.open_brace.at(level - 1)),
            ] {
                let to_start = (0..NAMES).map(|name| {
                    rule![shadow(name), at]
                        .run(1, start)
                        .run(1, self.cells.add[name * LEVELS])
                });
                let to_start = to_start.collect();
                let to_start = self.gsub.rules("find start of scope", Some(at.into()), to_start);
                rules.push(rule![kinds, here].run(1, to_end).run(1, to_start));
            }
        }
        self.pass("scopes", None, rules);
        self.remove_gaps();

        self.check_shadows();
        self.rename_shadows();
    }

    /// Each name only has one other number, and only if no other name has that.
    fn check_shadows(&mut self) {
        let placed = self.placed;
        let shadows: Set = placed.shadow.into();
        let refuse = self.before("shadow in a shadow", &shadows, placed.wrong);
        let too_many = self.before("no number left", &shadows, self.lexer.token(Token::TooManyNames));
        let counts = self.lexer.name_counts();
        let taken = (0..NAMES).map(|name| {
            let here = placed.shadow.range(name * LEVELS..(name + 1) * LEVELS);
            rule![here, counts.range(other_name(name) + 1..counts.len())].run(0, too_many)
        });
        let taken = taken.collect();
        let taken = self.gsub.rules("number is taken", Some(counts.into()), taken);

        let mut rules = Vec::new();
        for name in 0..NAMES {
            let first = name * LEVELS;
            let starts = placed.scope_start.range(first..first + LEVELS);
            let around = (0..LEVELS).map(|level| {
                let same = Set::from(placed.scope_start.at(first + level));
                rule![placed.shadow.at(first + level)]
                    .back([starts.minus(&same)])
                    .run(0, refuse)
            });
            let around = around.collect();
            let filter = set![starts, placed.scope_end.at(name)];
            let around = self.gsub.rules("already in a shadow", Some(filter), around);

            let here = placed.shadow.range(first..first + LEVELS);
            rules.push(rule![here].run(0, taken).run(0, around));
        }
        self.pass("check shadows", None, rules);
    }

    fn rename_shadows(&mut self) {
        let placed = self.placed;
        // some methods already have the name in their instructions, and so do patterns
        let uses = |name: usize| {
            let codes = [
                Code::Store(Tag::Name(name)),
                Code::Length(name),
                Code::HasItem(name),
                Code::Index(name),
            ];
            let codes = codes.map(|code| self.vm.glyph(code));
            [&[self.lexer.names.at(name)], codes.as_slice()].concat()
        };
        let entries = (0..NAMES).flat_map(|name| {
            let others = uses(other_name(name)).into_iter().map(|other| [other]);
            uses(name).into_iter().zip(others).collect::<Vec<_>>()
        });
        let rename = self.gsub.replace("other name", entries.collect::<Vec<_>>());
        let refuse = self.before("too many uses", &placed.scope_start.into(), placed.wrong);
        let mut rules = Vec::new();
        for name in 0..NAMES {
            let first = name * LEVELS;
            let start = placed.scope_start.range(first..first + LEVELS);
            let here: Set = uses(name).into_iter().collect();
            let filter = Some(set![here, placed.scope_end.at(name)]);
            let some = (1..=RENAMED_AT_ONCE).rev().map(|count| {
                let row = std::iter::once(start.clone()).chain(std::iter::repeat_n(here.clone(), count));
                (1..=count).fold(Rule::new(row), |rule, position| rule.run(position, rename))
            });
            let some = some.collect();
            let some = self.gsub.rules("rename uses", filter.clone(), some);
            let left = vec![rule![start, here].run(0, refuse)];
            let left = self.gsub.rules("uses that are left", filter, left);
            rules.push(rule![start].run_all(0, [some; 6]).run(0, left));
        }
        self.pass("rename shadows", None, rules);
    }

    /// Finds assignments to names that are not `mut`.
    fn mutability(&mut self) {
        let placed = self.placed;
        let names = self.lexer.names;
        let assigns = set![placed.assign, placed.compound_assign];
        let refuse = self.to("cannot assign twice", names, placed.immutable);
        let rules = (0..NAMES)
            .map(|name| {
                let (fixed, others) = (
                    placed.fixed.at(name),
                    set![placed.mutable.at(name), placed.late.at(name)],
                );
                let rules = vec![rule![names.at(name)].back([fixed.into()]).run(0, refuse)];
                let check = self.gsub.rules("check mutability", Some(set![fixed, others]), rules);
                rule![names.at(name)].ahead([assigns.clone()]).run(0, check)
            })
            .collect();
        self.pass("mutability", None, rules);

        let mut entries = vec![
            (self.lexer.token(Token::Let), vec![]),
            (self.lexer.token(Token::Mut), vec![]),
        ];
        for (index, name) in names.iter().enumerate() {
            entries.push((placed.fixed.at(index), vec![name]));
            entries.push((placed.mutable.at(index), vec![name]));
            entries.push((placed.late.at(index), vec![]));
        }
        let scopes = set![placed.scope_start, placed.scope_end];
        entries.extend(scopes.iter().map(|glyph| (glyph, vec![])));
        self.change("no declarations", entries);
    }

    /// The numbers, strings and so on that can be a pattern, as they are once strings are one glyph.
    fn values_in_patterns(&self, minus: Glyph) -> Vec<Vec<Set>> {
        let var = self.cells.var;
        let values = [vec![Set::from(var.small)], var.wide().map(Set::from).to_vec()];
        let signed = values
            .iter()
            .map(|value| [&[Set::from(minus)], value.as_slice()].concat());
        values.iter().cloned().chain(signed).collect()
    }

    /// An arm that ends with a block does not need a comma after it, but the next pass counts on them.
    fn commas_between_arms(&mut self) {
        let close = self.lexer.token(Token::CloseBrace);
        let comma = self.lexer.token(Token::Comma);
        let insert = self.gsub.replace("comma after arm", [(close, [close, comma])]);
        let after_value = self.lexer.any(&[
            Token::FatArrow,
            Token::Bar,
            Token::Range,
            Token::RangeInclusive,
            Token::If,
        ]);
        let any = set![self.lexer.names, self.token(Token::Otherwise)];
        let after_any = self.lexer.any(&[Token::FatArrow, Token::If]);

        let mut patterns = self.values_in_patterns(self.placed.minus);
        for pattern in &mut patterns {
            pattern.push(after_value.clone());
        }
        patterns.push(vec![any, after_any]);
        let rules = patterns
            .into_iter()
            .map(|pattern| rule![close].ahead(pattern).run(0, insert))
            .collect();
        self.pass("commas between arms", None, rules);
    }

    /// Finds operators without something to work on, and values without an operator between them.
    fn grammar(&mut self) {
        let names: Set = self.lexer.names.into();
        let var = self.cells.var;
        let value = set![names, var.first()];
        let blocks = [Token::If, Token::Loop, Token::Match, Token::OpenBrace];
        let opens = [
            Token::OpenParen,
            Token::OpenBracket,
            Token::Not,
            Token::Vector,
            Token::StringStart,
        ];
        let starts = set![
            value,
            self.lexer.any(&blocks),
            self.lexer.any(&opens),
            self.placed.minus
        ];
        let closes = self.lexer.any(&[Token::CloseParen, Token::CloseBracket]);
        let binary: Vec<Token> = BINARY.iter().map(|(token, _)| *token).collect();
        let unary = set![self.placed.minus, self.token(Token::Not)];
        let assigns = set![self.token(Token::Assign), self.lexer.any(&COMPOUND)];
        let operators = set![
            self.lexer.any(&binary),
            unary,
            assigns,
            self.lexer.any(&[Token::Range, Token::RangeInclusive])
        ];

        let anything = set![self.visible, self.lexer.gap];
        let wrong = self.placed.wrong;
        let end: Vec<_> = set![operators, value, var.groups[0], closes]
            .iter()
            .map(|glyph| (glyph, [wrong]))
            .collect();
        let refuse = self.gsub.replace("wrong grammar", end);
        let rules = vec![
            rule![operators].ahead([anything.minus(&starts)]).run(0, refuse),
            rule![set![var.top]].ahead([var.groups[2].into()]),
            rule![set![value, var.groups[0], closes]].ahead([value]).run(0, refuse),
        ];
        self.pass("grammar", None, rules);
    }

    /// Tells signs from operators, and turns strings that are values into one glyph.
    fn operands(&mut self) {
        let names: Set = self.lexer.names.into();
        let var = self.cells.var;
        let delete = self.cells.delete;
        let ends = [
            Token::CloseParen,
            Token::CloseBracket,
            Token::StringEnd,
            Token::Length,
            Token::Absolute,
            Token::IsEmpty,
            Token::Sum,
        ];
        let operand = set![names, var.small, var.groups[0], self.lexer.any(&ends)];
        let (minus, star, reference) = (
            self.token(Token::Sub),
            self.token(Token::Mul),
            self.token(Token::Ampersand),
        );
        let to_sign = self.to("to sign", minus.clone(), self.placed.minus);

        let (strings, same) = (self.lexer.piece_tokens, self.lexer.same_tokens);
        let to_value = self.gsub.shift(
            "string value",
            [strings, same]
                .map(|family| {
                    let distance = i32::from(var.special(STRING)) - i32::from(family.at(0));
                    (family.into(), distance)
                })
                .into(),
        );
        let start = self.token(Token::StringStart);
        let prints = self.lexer.any(&[Token::PrintLine, Token::Print]);
        let value = rule![start, strings, self.token(Token::StringEnd)];

        let rules = vec![
            rule![set![minus, star, reference]].back([operand]),
            rule![minus].run(0, to_sign),
            rule![star].run(0, delete),
            rule![reference].run(0, delete),
            rule![start].back([self.token(Token::OpenParen), prints]),
            value.run(2, delete).run(1, to_value).run(0, delete),
            rule![start, strings, same, self.token(Token::StringEnd)]
                .run(3, delete)
                .run(2, to_value)
                .run(1, delete)
                .run(0, delete),
        ];
        self.pass("operands", None, rules);
    }

    /// Each token of a kind gets a depth from the one before it. `after` has the glyphs that each depth can come after.
    fn chain(&mut self, name: &str, raw: &Set, after: Vec<Set>, tagged: Vec<Vec<(Glyph, Glyph)>>) {
        let end: Set = self.lexer.end.into();
        let unbalanced = self.before("unbalanced", &end, self.placed.wrong);
        let mut rules = vec![rule![end].back([Set::all(&after[1..])]).run(0, unbalanced)];
        let lookups: Vec<Lookup> = tagged
            .into_iter()
            .enumerate()
            .map(|(depth, entries)| {
                let entries = entries.into_iter().map(|(from, to)| (from, [to]));
                self.gsub
                    .replace(format!("{name} {depth}"), entries.collect::<Vec<_>>())
            })
            .collect();
        for (after, &lookup) in after.iter().zip(&lookups).skip(1) {
            rules.push(rule![raw].back([after.clone()]).run(0, lookup));
        }
        rules.push(rule![raw].run(0, lookups[0]));
        self.pass(name, Some(set![raw, Set::all(&after), end]), rules);
    }

    fn parentheses(&mut self) {
        let placed = self.placed;
        let one = |token| self.lexer.token(token);
        let tagged: Vec<Vec<(Glyph, Glyph)>> = (0..DEPTHS)
            .map(|depth| {
                let mut entries = vec![
                    (
                        one(Token::OpenParen),
                        if depth < PARENS {
                            placed.open.at(depth)
                        } else {
                            placed.wrong
                        },
                    ),
                    (
                        one(Token::CloseParen),
                        if depth > 0 {
                            placed.close.at(depth - 1)
                        } else {
                            placed.wrong
                        },
                    ),
                    (
                        one(Token::OpenBracket),
                        if depth < PARENS {
                            placed.open_bracket.at(depth)
                        } else {
                            placed.wrong
                        },
                    ),
                    (
                        one(Token::CloseBracket),
                        if depth > 0 {
                            placed.close_bracket.at(depth - 1)
                        } else {
                            placed.wrong
                        },
                    ),
                    (one(Token::Comma), placed.comma.at(depth)),
                    (one(Token::Range), placed.range.at(depth * 2)),
                    (one(Token::RangeInclusive), placed.range.at(depth * 2 + 1)),
                    (placed.minus, placed.unary.at(depth * 2)),
                    (one(Token::Not), placed.unary.at(depth * 2 + 1)),
                ];
                let operators = BINARY.iter().enumerate();
                entries
                    .extend(operators.map(|(index, (token, _))| (one(*token), placed.binary.at(binary(depth, index)))));
                entries
            })
            .collect();
        let raw: Set = tagged[0].iter().map(|(from, _)| *from).collect();
        let after = (0..DEPTHS)
            .map(|depth| {
                let mut after: Set = tagged[depth][4..].iter().map(|&(_, to)| to).collect();
                if depth > 0 {
                    after = set![after, placed.open.at(depth - 1), placed.open_bracket.at(depth - 1)];
                }
                if depth < PARENS {
                    after = set![after, placed.close.at(depth), placed.close_bracket.at(depth)];
                }
                after
            })
            .collect::<Vec<Set>>();
        self.chain("parentheses", &raw, after.clone(), tagged);

        let ends = self.lexer.any(&[Token::OpenBrace, Token::CloseBrace, Token::Semicolon]);
        let ends = set![ends, self.lexer.end];
        let mut rules = Vec::new();
        for (depth, after) in after.iter().enumerate().skip(1) {
            let insert = self.before("boundary", &ends, placed.boundary.at(depth));
            rules.push(rule![ends].back([after.clone()]).run(0, insert));
        }
        let insert = self.before("boundary", &ends, placed.boundary.at(0));
        rules.push(rule![ends].run(0, insert));
        // braces do not say how deep they are, so nothing may stop at them
        let insert = self.gsub.rules("boundary by depth", Some(Set::all(&after)), rules);
        self.pass("boundaries", None, vec![rule![ends].run(0, insert)]);
    }

    /// Turns the arms of a `match` into `if` and `else`. They are as deep as the `match` itself, which leaves its value
    /// where a `for` has its limit.
    fn arms(&mut self) {
        let placed = self.placed;
        let delete = self.cells.delete;
        let names = self.lexer.names;
        let boundary = placed.boundary.at(0);
        let [if_token, else_token, otherwise, arrow, bar, start] = [
            Token::If,
            Token::Else,
            Token::Otherwise,
            Token::FatArrow,
            Token::Bar,
            Token::OpenBrace,
        ]
        .map(|token| self.lexer.token(token));
        let operator = |token: Token| {
            let index = BINARY.iter().position(|(other, _)| *other == token);
            placed.binary.at(binary(0, index.expect("an operator")))
        };
        let [equal, from, below, up_to, and, or] =
            [Token::Eq, Token::Ge, Token::Lt, Token::Le, Token::And, Token::Or].map(operator);

        let (arm_end, subject) = (placed.comma.at(0), placed.subject);
        let mut head = |name: &str, then: &[Glyph]| {
            let next = [&[boundary, placed.close_arm, else_token], then].concat();
            self.gsub
                .replace(name, [(start, [&[start], then].concat()), (arm_end, next)])
        };
        let is_equal = head("arm for a value", &[if_token, subject, equal]);
        let is_from = head("arm for a range", &[if_token, subject, from]);
        let always = head("arm for anything", &[]);
        let always_named = head("arm for anything with a name", &[subject]);
        let if_named = head("arm with a guard", &[if_token, subject]);
        let or_equal = self.gsub.replace("or a value", [(bar, [or, subject, equal])]);
        let or_from = self.gsub.replace("or a range", [(bar, [or, subject, from])]);
        let end_of_range = [(placed.range.at(0), below), (placed.range.at(1), up_to)];
        let end_of_range = end_of_range.map(|(range, operator)| (range, [and, subject, operator]));
        let end_of_range = self.gsub.replace("end of range in pattern", end_of_range);
        let distance = i32::from(self.code(Code::Store(Tag::Name(0)))) - i32::from(names.at(0));
        let bind = self.gsub.shift("bind", vec![(names.into(), distance)]);
        let refuse = self.to("guard after a value", if_token, placed.wrong);
        let [to_if, to_else] = placed
            .open_arm
            .map(|open| self.gsub.replace("body of arm", [(arrow, [boundary, open])]));

        let ranges = placed.range.range(0..2);
        let first = set![start, arm_end];
        let mut rules = Vec::new();
        for pattern in self.values_in_patterns(placed.unary.at(0)) {
            let after = pattern.len() + 1;
            for (before, equal, from) in [(first.clone(), is_equal, is_from), (bar.into(), or_equal, or_from)] {
                let row = std::iter::once(before).chain(pattern.iter().cloned());
                let row = |last: Option<Set>| Rule::new(row.clone().chain(last));
                rules.push(row(Some(if_token.into())).run(after, refuse));
                rules.push(row(Some(ranges.clone())).run(after, end_of_range).run(0, from));
                rules.push(row(None).ahead([set![arrow, bar]]).run(0, equal));
            }
        }
        rules.extend([
            rule![first, otherwise, arrow]
                .run(2, to_else)
                .run(1, delete)
                .run(0, always),
            rule![first, otherwise, if_token].run(1, delete).run(0, always),
            rule![first, names, arrow]
                .run(2, to_else)
                .run(1, bind)
                .run(0, always_named),
            rule![first, names, if_token]
                .run(2, delete)
                .run(1, bind)
                .run(0, if_named),
            rule![arrow].run(0, to_if),
        ]);
        self.pass("arms", None, rules);
    }

    fn levels(&mut self) {
        let placed = self.placed;
        let one = |token| self.lexer.token(token);
        let tagged: Vec<Vec<(Glyph, Glyph)>> = (0..LEVELS)
            .map(|level| {
                // outside of all blocks these are wrong anyway
                let depth = level.saturating_sub(1);
                let [open_if, open_else] = [Block::If, Block::Else].map(|kind| placed.opened.at(block(kind, depth)));
                let mut entries = vec![
                    (
                        one(Token::OpenBrace),
                        if level < BLOCKS {
                            placed.open_brace.at(level)
                        } else {
                            placed.wrong
                        },
                    ),
                    (
                        one(Token::CloseBrace),
                        if level > 0 {
                            placed.close_brace.at(level - 1)
                        } else {
                            placed.wrong
                        },
                    ),
                    (one(Token::Semicolon), placed.semicolon.at(level)),
                    (one(Token::Assign), placed.assign.at(level)),
                    (one(Token::Return), placed.leave.at(level * 3)),
                    (one(Token::Break), placed.leave.at(level * 3 + 1)),
                    (one(Token::Continue), placed.leave.at(level * 3 + 2)),
                    (one(Token::While), placed.repeat.at(level * 2)),
                    (one(Token::Loop), placed.repeat.at(level * 2 + 1)),
                    (placed.subject, self.code(Code::Load(Tag::Limit(depth)))),
                    (placed.open_arm[0], open_if),
                    (placed.open_arm[1], open_else),
                    (placed.close_arm, placed.closed.at(block(Block::If, depth))),
                ];
                for kind in DECLARATIONS {
                    let to = placed.declared.at(declared(kind, level));
                    entries.push((placed.undeclared.at(kind as usize), to));
                }
                for (index, token) in COMPOUND.into_iter().enumerate() {
                    entries.push((one(token), placed.compound_assign.at(level * COMPOUND.len() + index)));
                }
                entries
            })
            .collect();
        let raw: Set = tagged[0].iter().map(|(from, _)| *from).collect();
        // these turn into the same for the first two levels, so nothing can tell its own from them
        let in_arms = [placed.subject, placed.open_arm[0], placed.open_arm[1], placed.close_arm];
        let after = (0..LEVELS)
            .map(|level| {
                let on_level = tagged[level][2..].iter().filter(|(from, _)| !in_arms.contains(from));
                let mut after: Set = on_level.map(|&(_, to)| to).collect();
                if level > 0 {
                    after = set![after, placed.open_brace.at(level - 1)];
                }
                if level < BLOCKS {
                    after = set![after, placed.close_brace.at(level)];
                }
                after
            })
            .collect();
        self.chain("levels", &raw, after, tagged);
    }

    /// Tells the parentheses and commas of `println!` from others.
    fn prints(&mut self) {
        let placed = self.placed;
        let delete = self.cells.delete;
        let (open, close, comma) = (placed.open.at(0), placed.close.at(0), placed.comma.at(1));
        let starts = [Token::PrintLine, Token::Print]
            .into_iter()
            .enumerate()
            .map(|(index, token)| {
                let start = self
                    .gsub
                    .replace("start of print", [(open, [placed.macro_open.at(index)])]);
                rule![self.lexer.token(token), open].run(1, start).run(0, delete)
            });
        let starts = starts.collect();
        self.pass("start of prints", None, starts);

        let mut rules = Vec::new();
        for index in 0..2 {
            let inside = set![placed.macro_open.at(index), placed.macro_comma.at(index)];
            let entries = [
                (comma, [placed.macro_comma.at(index)]),
                (close, [placed.macro_close.at(index)]),
            ];
            let change = self.gsub.replace("inside print", entries);
            rules.push(rule![set![comma, close]].back([inside]).run(0, change));
        }
        let filter = set![
            placed.macro_open,
            placed.macro_comma,
            placed.macro_close,
            open,
            close,
            comma
        ];
        self.pass("inside prints", Some(filter), rules);
    }

    /// Finds out what each block belongs to.
    fn blocks(&mut self) {
        let placed = self.placed;
        let words = [
            (self.token(Token::If), Block::If),
            (self.token(Token::Else), Block::Else),
            (
                (0..LEVELS).map(|level| placed.repeat.at(level * 2)).collect(),
                Block::While,
            ),
            (
                (0..LEVELS).map(|level| placed.repeat.at(level * 2 + 1)).collect(),
                Block::Loop,
            ),
            (self.token(Token::For), Block::For),
            (self.token(Token::Fn), Block::Function),
            (self.token(Token::Main), Block::Main),
            (self.token(Token::Match), Block::Match),
        ];
        let mut open_as = |kind: Block| {
            let distance = i32::from(placed.opened.at(block(kind, 0))) - i32::from(placed.open_brace.at(0));
            self.gsub
                .shift(format!("open {kind:?}"), vec![(placed.open_brace.into(), distance)])
        };
        let mut rules = Vec::new();
        let mut filter = set![placed.open_brace, placed.close_brace, placed.opened, placed.semicolon];
        for (word, kind) in words {
            rules.push(rule![placed.open_brace].back([word.clone()]).run(0, open_as(kind)));
            filter = set![filter, word];
        }
        rules.push(rule![placed.open_brace].run(0, open_as(Block::Bare)));
        self.pass("open blocks", Some(filter), rules);

        // a condition with a block of its own is not supported, and leaves the real block without a word before it
        let names: Set = self.lexer.names.into();
        let (var, closes) = (self.cells.var, set![placed.close, placed.close_bracket]);
        let values = set![names, var.small, var.groups[0], closes, self.vm.code];
        let bare = self.blocks_of(placed.opened, &[Block::Bare]);
        let matches = self.blocks_of(placed.opened, &[Block::Match]);
        let refuse = self.to("block in condition", set![bare, matches], placed.wrong);
        // commas between arms are not told from others in parentheses
        let in_parentheses = Set::from(placed.boundary).minus(&placed.boundary.at(0).into());
        self.pass(
            "blocks in conditions",
            None,
            vec![
                rule![bare].back([placed.boundary.into(), values]).run(0, refuse),
                rule![matches].back([in_parentheses]).run(0, refuse),
            ],
        );

        let closes = KINDS.map(|kind| {
            let entries =
                (0..BLOCKS).map(|depth| (placed.close_brace.at(depth), [placed.closed.at(block(kind, depth))]));
            self.gsub
                .replace(format!("close {kind:?}"), entries.collect::<Vec<_>>())
        });
        let rules = (0..BLOCKS)
            .map(|depth| {
                let close = placed.close_brace.at(depth);
                let opened = |kind| placed.opened.at(block(kind, depth));
                let rules = KINDS
                    .into_iter()
                    .zip(closes)
                    .map(|(kind, change)| rule![close].back([opened(kind).into()]).run(0, change))
                    .collect();
                let filter = KINDS.into_iter().map(opened).collect();
                rule![close].run(0, self.gsub.rules("close block", Some(filter), rules))
            })
            .collect();
        self.pass("close blocks", None, rules);
    }

    /// `return`, `break` and `continue`. The last two look for the loop they are in, from the inside out.
    fn leaving(&mut self) {
        let placed = self.placed;
        let by_level = |which: usize| (0..LEVELS).map(move |level| (level, placed.leave.at(level * 3 + which)));
        let returns = by_level(0).map(|(level, from)| (from, [placed.ending.at(level * ENDINGS + RETURNS)]));
        let returns = self.gsub.replace("return", returns.collect::<Vec<_>>());
        let leaves: Set = by_level(1).chain(by_level(2)).map(|(_, glyph)| glyph).collect();
        let wrong = self.to("not in a loop", leaves.clone(), placed.wrong);

        let mut outer = wrong;
        let mut rules = vec![
            rule![by_level(0).map(|(_, glyph)| glyph).collect::<Set>()].run(0, returns),
            rule![set![placed.leave.at(1), placed.leave.at(2)]].run(0, wrong),
        ];
        for depth in 0..BLOCKS {
            let breaks = by_level(1).map(|(level, from)| (from, [placed.ending.at(level * ENDINGS + BREAKS + depth)]));
            let continues = by_level(2).map(|(_, from)| (from, [self.code(Code::Continue(depth))]));
            let leave = self
                .gsub
                .replace("leave loop", breaks.chain(continues).collect::<Vec<_>>());
            let opened = |kind| placed.opened.at(block(kind, depth));
            let loops: Set = [Block::While, Block::Loop, Block::For]
                .into_iter()
                .map(opened)
                .collect();
            let any: Set = KINDS.into_iter().map(opened).collect();
            let find = vec![rule![leaves].back([loops]).run(0, leave), rule![leaves].run(0, outer)];
            let find = self.gsub.rules("find loop", Some(any), find);
            let level = depth + 1;
            rules.push(rule![set![placed.leave.at(level * 3 + 1), placed.leave.at(level * 3 + 2)]].run(0, find));
            outer = find;
        }
        self.pass("leaving", None, rules);
    }

    // ---- statements -------------------------------------------------------------------------------------------------

    fn functions(&mut self) {
        let placed = self.placed;
        let delete = self.cells.delete;
        let names = self.lexer.names;
        let function = self.token(Token::Fn);
        let (open, close, comma) = (placed.open.at(0), placed.close.at(0), placed.comma.at(1));
        let skip = self.to("skip function", function.clone(), self.code(Code::Skip));
        let shift = |builder: &mut Self, name: &str, from: Family, to: Code| {
            let distance = i32::from(builder.code(to)) - i32::from(from.at(0));
            builder.gsub.shift(name, vec![(from.into(), distance)])
        };
        let named = shift(self, "function name", names, Code::Function(0));
        let mark = self.to("parameter mark", set![open, close, comma], placed.parameter);
        let main = rule![function, self.token(Token::Main), open, close];
        let main = (0..4).rev().fold(main, |rule, position| rule.run(position, delete));
        let header = rule![function, names, open].run(2, mark).run(1, named).run(0, skip);
        self.pass("function headers", None, vec![main, header]);

        let bind = shift(self, "parameter name", names, Code::Parameter(0));
        let bound = Set::from(self.code(Code::Parameter(0))..=self.code(Code::Parameter(NAMES - 1)));
        let mark_set: Set = placed.parameter.into();
        let rules = vec![
            rule![names].back([mark_set.clone()]).run(0, bind),
            rule![set![comma, close]].back([set![bound, mark_set]]).run(0, mark),
        ];
        self.pass("parameters", None, rules);
        self.change("no parameter marks", vec![(placed.parameter, vec![])]);

        let start = self
            .gsub
            .shift("loop name", vec![(names.into(), names.distance_to(placed.loop_name))]);
        let (for_token, in_token) = (self.token(Token::For), self.token(Token::In));
        let mut rules = vec![
            rule![for_token, names, in_token]
                .run(2, delete)
                .run(1, start)
                .run(0, delete),
        ];
        // `for (i, x) in a.enumerate()`, where the index is what the loop counts with
        let enumerate = self.token(Token::Enumerate);
        let mark = self.lexer.token(Token::Enumerate);
        let twice = names.iter().map(|name| (name, [name, mark, name]));
        let twice = self.gsub.replace("array twice", twice.collect::<Vec<_>>());
        let twice = rule![names, enumerate].run(1, delete).run(0, twice);
        self.pass("enumerate", None, vec![twice]);
        let index = self.to("store index", enumerate.clone(), self.code(Code::Store(Tag::Name(0))));
        for (name, &by_name) in names.iter().zip(&self.cells.add) {
            let rule = rule![for_token, open, name, comma, names, close, in_token, names, enumerate];
            let rule = rule
                .run(8, index)
                .run(8, by_name)
                .run(6, delete)
                .run(5, delete)
                .run(4, start);
            rules.push((0..4).rev().fold(rule, |rule, position| rule.run(position, delete)));
        }
        self.pass("for headers", None, rules);
    }

    fn assignments(&mut self) {
        let placed = self.placed;
        let delete = self.cells.delete;
        let names = self.lexer.names;
        let to_ending = self
            .gsub
            .shift("store at end", vec![(names.into(), names.distance_to(placed.ending))]);
        let split = names
            .iter()
            .enumerate()
            .map(|(index, name)| (name, [placed.ending.at(index), name]));
        let split = self.gsub.replace("store at end and load", split.collect::<Vec<_>>());
        let compounds = (0..LEVELS * COMPOUND.len()).map(|index| {
            (
                placed.compound_assign.at(index),
                [placed.compound.at(index % COMPOUND.len())],
            )
        });
        let compounds = self.gsub.replace("compound operator", compounds.collect::<Vec<_>>());

        let mut rules = Vec::new();
        for level in 0..LEVELS {
            let row = level * COMPOUND.len()..(level + 1) * COMPOUND.len();
            let to_level = self.cells.add[level * ENDINGS];
            rules.push(
                rule![names, placed.assign.at(level)]
                    .run(1, delete)
                    .run(0, to_ending)
                    .run(0, to_level),
            );
            let compound = rule![names, placed.compound_assign.range(row)];
            rules.push(compound.run(1, compounds).run(0, split).run(0, to_level));
        }
        self.pass("assignments", None, rules);
    }

    /// Does what each statement ends with, once its value is there.
    fn endings(&mut self) {
        let placed = self.placed;
        let ends = set![placed.semicolon, placed.closed, self.lexer.end];
        let mut inserts = Vec::new();
        for ending in 0..ENDINGS {
            let code = match ending {
                RETURNS => Code::Return,
                BREAKS..PUTS => Code::Break(ending - BREAKS),
                PUTS..PARTS => Code::PutItem(ending - PUTS),
                PARTS.. => Code::Load(part(ending - PARTS)),
                name => Code::Store(Tag::Name(name)),
            };
            inserts.push(self.before(&format!("ending {code:?}"), &ends, self.code(code)));
        }

        let rules = (0..LEVELS)
            .map(|level| {
                let mut ends = Set::from(placed.semicolon.at(level));
                if level > 0 {
                    ends = set![
                        ends,
                        KINDS
                            .into_iter()
                            .map(|kind| placed.closed.at(block(kind, level - 1)))
                            .collect::<Set>()
                    ];
                } else {
                    ends = set![ends, self.lexer.end];
                }
                let here = |ending: usize| placed.ending.at(level * ENDINGS + ending);
                let rules = (0..ENDINGS)
                    .map(|ending| rule![here(ending), ends].run(1, inserts[ending]))
                    .collect();
                let find = self.gsub.rules("end of statement", Some(ends.clone()), rules);
                rule![placed.ending.range(level * ENDINGS..(level + 1) * ENDINGS)]
                    .run(0, find)
                    .run(0, self.cells.delete)
            })
            .collect();
        self.add_gaps(&placed.ending.into(), 1);
        self.pass("endings", None, rules);
        self.remove_gaps();
    }

    /// `.rev()` and `.step_by(x)`. These loops add to the name at the start of every turn, and count the turns that are
    /// left up to zero, with the instruction that loops over arrays also end with.
    fn steps(&mut self) {
        let placed = self.placed;
        let names = self.lexer.names;
        let delete = self.cells.delete;
        let [reverse, step_by] = [Token::Reverse, Token::StepBy].map(|token| self.lexer.token(token));

        let numbers = self.cells.var.small.range(1..1000);
        let atoms = numbers.iter().map(|number| (number, Step::Number(number)));
        let atoms: Vec<_> = atoms
            .chain(names.iter().enumerate().map(|(index, name)| (name, Step::Name(index))))
            .collect();
        let mut start = |name: &str, atoms: Vec<(Glyph, Step)>, is_reverse: bool| {
            let entries = atoms
                .into_iter()
                .map(|(from, step)| (from, self.start_of_steps(step, is_reverse)));
            let entries: Vec<_> = entries.collect();
            self.gsub.replace(name, entries)
        };
        let forwards = start("steps", atoms.clone(), false);
        let backwards = start("steps back", atoms, true);
        let one_by_one = start("one by one back", vec![(reverse, Step::One)], true);
        let atom = set![names, numbers];
        let rules = vec![
            rule![reverse, step_by, atom]
                .run(2, backwards)
                .run(1, delete)
                .run(0, delete),
            rule![step_by, atom].run(1, forwards).run(0, delete),
            rule![reverse].run(0, one_by_one),
        ];
        self.pass("starts of steps", None, rules);

        // the name comes from before the range, and the depth from the block
        let settle = WAITING.iter().map(|&code| (self.waiting(code), [self.code(code)]));
        let settle = self.gsub.replace("settle", settle.collect::<Vec<_>>());
        let first_store = self.to("store first", placed.range, self.code(Code::Store(Tag::Name(0))));
        let is_empty = [false, true].map(|is_inclusive| self.waiting(Code::ExitIfEmpty(0, is_inclusive)));
        let to_inclusive = self.to("with the end", is_empty[0], is_empty[1]);
        let place = |codes: &[Code]| -> Vec<Set> { codes.iter().map(|&code| self.waiting(code).into()).collect() };
        let layouts = [false, true].map(|is_reverse| steps_layout(is_reverse).concat());
        let mut by_name = Vec::new();
        let mut by_depth = Vec::new();
        for codes in &layouts {
            for (index, &add) in self.cells.add.iter().enumerate().take(NAMES) {
                for is_inclusive in [false, true] {
                    let ranges: Set = (0..DEPTHS)
                        .map(|paren| placed.range.at(paren * 2 + usize::from(is_inclusive)))
                        .collect();
                    let row = [placed.loop_name.at(index).into(), ranges]
                        .into_iter()
                        .chain(place(codes));
                    let mut rule = Rule::new(row).run(1, first_store).run(1, add);
                    for (position, code) in codes.iter().enumerate() {
                        if is_inclusive && *code == Code::ExitIfEmpty(0, false) {
                            rule = rule.run(position + 2, to_inclusive);
                        }
                        if has_name(*code) {
                            rule = rule.run(position + 2, settle).run(position + 2, add);
                        }
                    }
                    by_name.push(rule.run(0, delete));
                }
            }

            let codes: Vec<Code> = codes.iter().copied().filter(|&code| !has_name(code)).collect();
            for (depth, &add) in self.cells.add.iter().enumerate().take(BLOCKS) {
                let row = place(&codes).into_iter().map(|glyph| {
                    if glyph == is_empty[0].into() {
                        is_empty.into_iter().collect()
                    } else {
                        glyph
                    }
                });
                let row = row.chain([placed.opened.at(block(Block::For, depth)).into()]);
                let rule = Rule::new(row).run(codes.len(), delete);
                let positions = 0..codes.len();
                by_depth.push(positions.fold(rule, |rule, position| rule.run(position, settle).run(position, add)));
            }
        }
        let filter = set![placed.loop_name, placed.range, placed.waiting];
        self.pass("names of steps", Some(filter), by_name);
        let filter = set![placed.waiting, self.blocks_of(placed.opened, &[Block::For])];
        self.pass("depths of steps", Some(filter), by_depth);
    }

    fn waiting(&self, code: Code) -> Glyph {
        let index = WAITING.iter().position(|&other| other == code);
        self.placed.waiting.at(index.expect("something that waits"))
    }

    /// Everything between the end of the range and the body.
    fn start_of_steps(&self, step: Step, is_reverse: bool) -> Vec<Glyph> {
        let one = self.cells.var.small.at(1);
        let by_step = |op| match step {
            Step::One => vec![self.code(Code::OpNumber(op)), one],
            Step::Number(number) => vec![self.code(Code::OpNumber(op)), number],
            Step::Name(name) => vec![self.code(Code::Op(op, Tag::Name(name)))],
        };
        let (back, forth) = if is_reverse {
            (Op::Add, Op::Sub)
        } else {
            (Op::Sub, Op::Add)
        };
        let turns = if matches!(step, Step::One) {
            Vec::new()
        } else {
            by_step(Op::Div)
        };
        let count = vec![self.code(Code::Negate), self.code(Code::OpNumber(Op::Sub)), one];

        let [first, second, third, last] =
            steps_layout(is_reverse).map(|codes| codes.into_iter().map(|code| self.waiting(code)).collect());
        [
            first,
            [turns, count].concat(),
            second,
            by_step(back),
            third,
            by_step(forth),
            last,
        ]
        .concat()
    }

    fn for_loops(&mut self) {
        let placed = self.placed;
        let add = self.cells.add.clone();
        let delete = self.cells.delete;
        self.add_gaps(&placed.loop_name.into(), 6);

        let distances = Set::from(self.code(Code::Distance(0))..=self.code(Code::Distance(NAMES - 1)));
        let opened = |depth| placed.opened.at(block(Block::For, depth));
        let to_distance = (0..BLOCKS).map(|depth| (opened(depth), [self.code(Code::Distance(0))]));
        let to_distance = self.gsub.replace("length of range", to_distance.collect::<Vec<_>>());
        let first_store = self.to("store first", placed.range, self.code(Code::Store(Tag::Name(0))));
        let mut rules = Vec::new();
        for depth in 0..BLOCKS {
            for is_inclusive in [false, true] {
                // how many turns come after this one is where the loop counts from
                let head = [
                    self.code(Code::ExitIfEmpty(depth, is_inclusive)),
                    self.code(Code::Store(Tag::Limit(depth))),
                    self.code(Code::LoopStart(depth)),
                ];
                let head = distances.iter().map(|distance| {
                    (
                        distance,
                        [&[placed.loop_end_name.at(0), distance], head.as_slice()].concat(),
                    )
                });
                let head = self.gsub.replace("head of loop", head.collect::<Vec<_>>());
                let ranges: Set = (0..DEPTHS)
                    .map(|paren| placed.range.at(paren * 2 + usize::from(is_inclusive)))
                    .collect();
                for (name, &by_name) in add.iter().enumerate().take(NAMES) {
                    let rule = rule![placed.loop_name.at(name), ranges, opened(depth)]
                        .run(2, to_distance)
                        .run(2, by_name)
                        .run(2, head)
                        .run(2, by_name)
                        .run(1, first_store)
                        .run(1, by_name);
                    rules.push(rule);
                }
            }
        }
        let filter = set![placed.range, self.blocks_of(placed.opened, &[Block::For])];
        let expand = self.gsub.rules("start of for", Some(filter), rules);
        self.pass(
            "starts of for",
            None,
            vec![rule![placed.loop_name].run(0, expand).run(0, delete)],
        );

        // the end of the body gets to know the name from the start
        self.add_gaps(&placed.loop_end_name.into(), 3);
        let mut rules = Vec::new();
        for depth in 0..BLOCKS {
            let close = placed.closed.at(block(Block::For, depth));
            let tail = [Code::Step(depth, 0), Code::Back(depth, false)].map(|code| self.code(code));
            let tail = self.gsub.replace("end of loop", [(close, tail)]);
            let by_name = add
                .iter()
                .take(NAMES)
                .enumerate()
                .map(|(name, &by_name)| rule![placed.loop_end_name.at(name), close].run(1, tail).run(1, by_name));
            let by_name = by_name.collect();
            let find = self.gsub.rules("end of for", Some(close.into()), by_name);
            let start = [false, true].map(|is_inclusive| self.code(Code::ExitIfEmpty(depth, is_inclusive)));
            let start = Set::from_iter(start);
            rules.push(
                rule![placed.loop_end_name, distances, start]
                    .run(0, find)
                    .run(0, delete),
            );
        }
        self.pass("ends of for", Some(self.visible.clone()), rules);
        self.remove_gaps();
    }

    // ---- expressions ------------------------------------------------------------------------------------------------

    /// What ends the right side of an operator at a depth.
    fn ends(&self, depth: usize, level: Level) -> Set {
        let placed = self.placed;
        if level == Level::Compound {
            return placed.boundary.at(0).into();
        }

        let looser = BINARY.iter().enumerate().filter(|(_, (_, other))| *other >= level);
        let looser =
            looser.flat_map(|(index, _)| [placed.binary, placed.simple].map(|family| family.at(binary(depth, index))));
        let ranges = placed.range.range(depth * 2..depth * 2 + 2);
        let ends = set![
            looser.collect::<Set>(),
            placed.comma.at(depth),
            ranges,
            placed.boundary.at(depth)
        ];
        match depth {
            0 => ends,
            1 => {
                let brackets = set![placed.close_bracket.at(0), placed.separator, self.code(Code::Aside)];
                set![
                    ends,
                    brackets,
                    placed.close.at(0),
                    placed.macro_comma,
                    placed.macro_close
                ]
            }
            _ => set![ends, placed.close.at(depth - 1), placed.close_bracket.at(depth - 1)],
        }
    }

    fn all_ends(&self, level: Level) -> Set {
        Set::all(&(0..DEPTHS).map(|depth| self.ends(depth, level)).collect::<Vec<_>>())
    }

    fn unary(&mut self) {
        let placed = self.placed;
        let all = self.all_ends(Level::Product);
        let inserts = [Code::Negate, Code::Not].map(|code| self.before("after operand", &all, self.code(code)));
        let rules = (0..DEPTHS)
            .map(|depth| {
                let ends = self.ends(depth, Level::Product);
                let rules = [0, 1].map(|index| rule![placed.unary.at(depth * 2 + index), ends].run(1, inserts[index]));
                let find = self.gsub.rules("end of operand", Some(ends.clone()), rules.into());
                rule![placed.unary.range(depth * 2..depth * 2 + 2)]
                    .run(0, find)
                    .run(0, self.cells.delete)
            })
            .collect();
        self.pass("unary", None, rules);
    }

    fn operators(&mut self) {
        let placed = self.placed;
        let var = self.cells.var;
        let names = self.lexer.names;
        // operators that have one name or number on their right, and nothing after that belongs to them
        let distances = vec![
            (placed.binary.into(), placed.binary.distance_to(placed.simple)),
            (
                placed.compound.into(),
                placed.compound.distance_to(placed.simple_compound),
            ),
        ];
        let to_simple = self.gsub.shift("simple operator", distances);
        let of_level = |level: Level| -> Set {
            if level == Level::Compound {
                return placed.compound.into();
            }
            let operators = BINARY.iter().enumerate().filter(|(_, (_, other))| *other == level);
            operators
                .flat_map(|(index, _)| (0..DEPTHS).map(move |depth| placed.binary.at(binary(depth, index))))
                .collect()
        };
        self.method_operators();
        let levels = [Level::Product, Level::Sum, Level::Comparison, Level::Compound];
        let mut rules = Vec::new();
        for level in levels {
            let (operators, ends) = (of_level(level), self.all_ends(level));
            for atom in [Set::from(names), var.small.into()] {
                rules.push(rule![operators, atom].ahead([ends.clone()]).run(0, to_simple));
            }
            let wide = Rule::new(std::iter::once(operators).chain(var.wide())).ahead([ends]);
            rules.push(wide.run(0, to_simple));
        }
        self.pass("simple operators", None, rules);

        // the others put their left side aside, and take it back where their right side ends
        let every = [levels.as_slice(), &[Level::And, Level::Or]].concat();
        let remaining = Set::all(&every.iter().map(|&level| of_level(level)).collect::<Vec<_>>());
        self.add_gaps(&remaining, 3);
        for level in [
            Level::Product,
            Level::Sum,
            Level::Comparison,
            Level::And,
            Level::Or,
            Level::Compound,
        ] {
            let is_jump = matches!(level, Level::And | Level::Or);
            let depths = if level == Level::Compound { 1 } else { DEPTHS };
            let all_ends = self.all_ends(level);
            let decided = self.before("decided", &all_ends, self.code(Code::Decided(0)));
            let operate = self.before("operate", &all_ends, self.code(Code::Op(Op::Add, Tag::Right)));
            let operations = Op::ALL
                .map(|op| self.code(Code::Op(op, Tag::Right)))
                .into_iter()
                .collect();
            let load = self.before("take back", &operations, self.code(Code::Load(Tag::Pending(0))));
            let last = Tag::Pending(PENDING - 1);
            let loads = Set::from(self.code(Code::Load(Tag::Pending(0)))..=self.code(Code::Load(last)));
            let store = self.before("right side", &loads, self.code(Code::Store(Tag::Right)));

            let mut rules = Vec::new();
            for depth in 0..depths {
                let ends = self.ends(depth, level);
                let members: Vec<(Glyph, usize)> = if level == Level::Compound {
                    placed
                        .compound
                        .iter()
                        .enumerate()
                        .map(|(index, glyph)| (glyph, index))
                        .collect()
                } else {
                    let members = BINARY.iter().enumerate().filter(|(_, (_, other))| *other == level);
                    members
                        .map(|(index, _)| (placed.binary.at(binary(depth, index)), index))
                        .collect()
                };
                let slot = depth * PENDING_PER_DEPTH
                    + match level {
                        Level::Product | Level::And => 0,
                        Level::Sum | Level::Or => 1,
                        Level::Comparison => 2,
                        Level::Compound => 3,
                        Level::Method => METHOD,
                    };
                let here: Set = members.iter().map(|&(glyph, _)| glyph).collect();
                let aside = match level {
                    Level::And => Code::And(slot),
                    Level::Or => Code::Or(slot),
                    _ => Code::Store(Tag::Pending(slot)),
                };
                let aside = self.to("put aside", here.clone(), self.code(aside));
                let to_slot = self.cells.add[slot];
                let find = members
                    .iter()
                    .map(|&(glyph, index)| {
                        let rule = rule![glyph, ends];
                        if is_jump {
                            return rule.run(1, decided).run(1, to_slot);
                        }
                        rule.run(1, operate)
                            .run(1, self.cells.add[index])
                            .run(1, load)
                            .run(1, to_slot)
                            .run(1, store)
                    })
                    .collect();
                let find = self.gsub.rules(format!("{level:?} {depth}"), Some(ends), find);
                rules.push(rule![here].run(0, find).run(0, aside));
            }
            self.pass(&format!("{level:?} operators"), None, rules);
        }
        self.remove_gaps();
        self.simple_operators();
    }

    /// `a.min(b)` and the like. These hold on to their sides more than anything else.
    fn method_operators(&mut self) {
        let placed = self.placed;
        let methods = || (0..BINARY.len()).filter(|&index| BINARY[index].1 == Level::Method);
        let all = (0..DEPTHS).flat_map(|depth| methods().map(move |index| placed.binary.at(binary(depth, index))));
        let longest = methods().map(|index| self.method(BINARY[index].0, 0).len()).max();
        self.add_gaps(&all.collect(), longest.expect("there are methods"));

        let all_ends = self.all_ends(Level::Method);
        let mut rules = Vec::new();
        for depth in 0..DEPTHS {
            let slot = depth * PENDING_PER_DEPTH + METHOD;
            let ends = self.ends(depth, Level::Method);
            let find = methods().map(|index| {
                let codes = self.method(BINARY[index].0, slot);
                let entries = all_ends.iter().map(|end| (end, [codes.as_slice(), &[end]].concat()));
                let insert = self.gsub.replace("do method", entries.collect::<Vec<_>>());
                rule![placed.binary.at(binary(depth, index)), ends].run(1, insert)
            });
            let find = find.collect();
            let find = self.gsub.rules(format!("Method {depth}"), Some(ends), find);
            let here: Set = methods().map(|index| placed.binary.at(binary(depth, index))).collect();
            let aside = self.to("put aside", here.clone(), self.code(Code::Store(Tag::Pending(slot))));
            rules.push(rule![here].run(0, find).run(0, aside));
        }
        self.pass("Method operators", None, rules);
        self.remove_gaps();
    }

    /// Nothing looks for the ends of operators any more, so the simple ones can take their right sides in.
    fn simple_operators(&mut self) {
        let placed = self.placed;
        let names = self.lexer.names;
        let mut to_name = Vec::new();
        let mut to_number = Vec::new();
        let binary = (0..DEPTHS).flat_map(|depth| {
            Op::ALL
                .into_iter()
                .enumerate()
                .map(move |(index, op)| (placed.simple.at(binary(depth, index)), op))
        });
        for (from, op) in binary.chain(placed.simple_compound.iter().zip(Op::ALL)) {
            to_name.push((from, [self.code(Code::Op(op, Tag::Name(0)))]));
            to_number.push((from, [self.code(Code::OpNumber(op))]));
        }
        let to_name = self.gsub.replace("operate on name", to_name);
        let to_number = self.gsub.replace("operate on number", to_number);
        let simple = set![placed.simple, placed.simple_compound];

        let mut rules: Vec<Rule> = names
            .iter()
            .enumerate()
            .map(|(index, name)| {
                rule![simple, name]
                    .run(1, self.cells.delete)
                    .run(0, to_name)
                    .run(0, self.cells.add[index])
            })
            .collect();
        rules.push(rule![simple].run(0, to_number));
        self.pass("take right sides in", None, rules);
        self.change(
            "no boundaries",
            placed.boundary.iter().map(|glyph| (glyph, vec![])).collect(),
        );
    }

    fn calls(&mut self) {
        let placed = self.placed;
        let names = self.lexer.names;
        let delete = self.cells.delete;
        self.add_gaps(&placed.open.into(), 1);

        let calls = Set::from(self.code(Code::Call(0, 0))..=self.code(Code::Call(NAMES - 1, PARENS - 1)));
        let argument = self.before("last argument", &calls, self.code(Code::Argument));
        let begin = placed
            .open
            .iter()
            .enumerate()
            .map(|(depth, open)| (open, [self.code(Code::Begin(depth))]));
        let begin = self.gsub.replace("begin call", begin.collect::<Vec<_>>());
        let to_call = placed
            .close
            .iter()
            .enumerate()
            .map(|(depth, close)| (close, [self.code(Code::Call(0, depth))]));
        let to_call = self.gsub.replace("call", to_call.collect::<Vec<_>>());
        let mut empty = Vec::new();
        let mut others = Vec::new();
        for depth in 0..PARENS {
            let (open, close) = (placed.open.at(depth), placed.close.at(depth));
            let mut with_arguments = Vec::new();
            for name in 0..NAMES {
                let to_name = self.cells.add[name * PARENS];
                let rule = rule![names.at(name), open, close].run(2, to_call).run(2, to_name);
                empty.push(rule.run(1, begin).run(0, delete));
                with_arguments.push(
                    rule![names.at(name), close]
                        .run(1, to_call)
                        .run(1, to_name)
                        .run(1, argument),
                );
            }
            let find = self.gsub.rules("end of call", Some(close.into()), with_arguments);
            others.push(rule![names, open].run(0, find).run(1, begin).run(0, delete));
        }
        self.pass("calls", Some(self.visible.clone()), [empty, others].concat());
        self.remove_gaps();
        self.change(
            "arguments",
            placed
                .comma
                .iter()
                .map(|comma| (comma, vec![self.code(Code::Argument)]))
                .collect(),
        );
    }

    // ---- printing ---------------------------------------------------------------------------------------------------

    /// `println!("a {} b {}", x, y)` prints "a ", x, " b " and then y, so the parts of the string go in between the
    /// arguments.
    fn format(&mut self) {
        let placed = self.placed;
        let lexer = self.lexer;
        let delete = self.cells.delete;
        let print = self.code(Code::Print);
        let load = i32::from(self.code(Code::Load(Tag::Name(0)))) - i32::from(lexer.names.at(0));
        let load = self.gsub.shift("load for string", vec![(lexer.names.into(), load)]);
        let to_print = self.to("print name", self.token(Token::PrintNamed), print);
        let start = set![self.token(Token::StringStart), placed.macro_close];
        self.pass(
            "starts of format strings",
            None,
            vec![rule![placed.macro_open].ahead([start]).run(0, delete)],
        );
        let first_mark = self.code(Code::PrintMark(0));
        let marks = Set::from(first_mark..=self.code(Code::PrintMark(Mark::Close(true).index())));
        let named = vec![
            rule![lexer.names, self.token(Token::PrintNamed)]
                .run(1, to_print)
                .run(0, load),
            rule![lexer.names, marks, self.token(Token::PrintNamed)]
                .run(2, to_print)
                .run(0, load),
        ];
        self.pass("names in strings", None, named);
        let breaks = self.code(Code::NewLine);
        self.change("line breaks", vec![(lexer.token(Token::LineBreak), vec![breaks])]);

        let pieces: Vec<_> = (0..STRINGS)
            .map(|index| (lexer.piece_tokens.at(index), vec![self.code(Code::PrintString(index))]))
            .collect();
        self.change("print pieces", pieces);

        let targets = set![placed.macro_comma, placed.macro_close];
        let insert = self.before("print argument", &targets, print);
        let rules = vec![rule![targets].back([placed.macro_comma.into()]).run(0, insert)];
        self.pass("print arguments", Some(targets.clone()), rules);

        // the ones of each kind are in a row, so adding to the first one gives the others
        let in_a_row = |first: Code, count: usize| {
            let first = self.code(first);
            (first, Set::from(first..=first + count as Glyph - 1))
        };
        let parts = [
            in_a_row(Code::PrintString(0), STRINGS),
            in_a_row(Code::Load(Tag::Name(0)), NAMES),
            in_a_row(Code::Print, 1),
            in_a_row(Code::NewLine, 1),
            in_a_row(Code::PrintMark(0), marks.len()),
        ];
        let all_parts = Set::all(parts.iter().map(|(_, set)| set));
        self.add_gaps(&all_parts, 1);
        let (start, hole, end) = (
            self.token(Token::StringStart),
            self.token(Token::Hole),
            self.token(Token::StringEnd),
        );
        let filter = set![start, hole, end, targets];
        // for each part, the holes after it and then every argument
        let row = |first: Set, holes: usize, arguments: usize| {
            let holes = std::iter::repeat_n(hole.clone(), holes);
            let commas = std::iter::repeat_n(Set::from(placed.macro_comma), arguments);
            let close = Set::from(placed.macro_close);
            Rule::new(
                std::iter::once(first)
                    .chain(holes)
                    .chain([end.clone()])
                    .chain(commas)
                    .chain([close]),
            )
        };
        let moves: Vec<Lookup> = parts
            .iter()
            .map(|&(first, _)| self.before("move part", &targets, first))
            .collect();
        let moves: Vec<Lookup> = (1..=FORMAT_ARGUMENTS)
            .map(|arguments| {
                let any = &set![hole, end, targets];
                let rules = parts.iter().zip(&moves).flat_map(|((_, set), &insert)| {
                    set.iter().zip(&self.cells.add).map(move |(part, &add)| {
                        let rest = std::iter::repeat_n(any.clone(), arguments + 2);
                        let rule = Rule::new(std::iter::once(part.into()).chain(rest));
                        rule.run(arguments + 2, insert).run(arguments + 2, add)
                    })
                });
                self.gsub.rules("move any part", Some(filter.clone()), rules.collect())
            })
            .collect();
        let mut rules = Vec::new();
        for arguments in 1..=FORMAT_ARGUMENTS {
            for holes in 0..arguments {
                rules.push(
                    row(all_parts.clone(), holes, arguments)
                        .run(0, moves[arguments - 1])
                        .run(0, delete),
                );
            }
        }
        let find = self.gsub.rules("place of part", Some(filter.clone()), rules);
        self.pass("parts", None, vec![rule![all_parts].run(0, find)]);
        self.remove_gaps();

        let mut rules = Vec::new();
        for arguments in 0..=FORMAT_ARGUMENTS {
            let rule = row(start.clone(), arguments, arguments);
            // everything but the closing parenthesis, which can still print a line break
            let rule = (0..arguments * 2 + 2)
                .rev()
                .fold(rule, |rule, position| rule.run(position, delete));
            rules.push(rule);
        }
        self.pass("format strings", Some(filter), rules);
        let ends = vec![
            (placed.macro_close.at(0), vec![breaks]),
            (placed.macro_close.at(1), vec![]),
        ];
        self.change("ends of prints", ends);
    }

    // ---- the rest ---------------------------------------------------------------------------------------------------

    /// Turns what is left into instructions one by one.
    fn instructions(&mut self) {
        let placed = self.placed;
        let var = self.cells.var;
        let delete = self.cells.delete;
        let (after_if, after_else) = (self.token(Token::If), self.token(Token::Else));
        let vm = self.vm;
        let mut change = |name: &str, kinds: &[Block], to: fn(usize) -> Code| {
            let entries = kinds.iter().flat_map(|&kind| {
                (0..BLOCKS).map(move |depth| (placed.closed.at(block(kind, depth)), [vm.glyph(to(depth))]))
            });
            self.gsub.replace(name, entries.collect::<Vec<_>>())
        };
        let to_else = change("else", &[Block::If], Code::Else);
        let to_end = change("end of if", &[Block::If, Block::Else], Code::End);
        let closed = self.blocks_of(placed.closed, &[Block::If]);
        let rules = vec![
            rule![closed, after_else, after_if]
                .run(2, delete)
                .run(1, delete)
                .run(0, to_else),
            rule![closed, after_else].run(1, delete).run(0, to_else),
            rule![self.blocks_of(placed.closed, &[Block::If, Block::Else])].run(0, to_end),
        ];
        self.pass("else", None, rules);

        let mut entries: Vec<_> = [Token::If, Token::Match]
            .map(|token| (self.lexer.token(token), vec![]))
            .into();
        for depth in 0..BLOCKS {
            let limit = Tag::Limit(depth);
            let [number, store, start, load, exit] = [
                Code::LoadNumber,
                Code::Store(limit),
                Code::LoopStart(depth),
                Code::Load(limit),
                Code::ExitIfFalse(depth),
            ]
            .map(|code| self.code(code));
            entries.push((
                placed.array_loop.at(depth),
                vec![number, var.small.at(0), store, start, load],
            ));
            entries.push((placed.array_check.at(depth), vec![exit, load]));
            let mut both = |kind: Block, opened: &[Code], closed: &[Code]| {
                let glyphs = |codes: &[Code]| codes.iter().map(|&code| vm.glyph(code)).collect::<Vec<_>>();
                entries.push((placed.opened.at(block(kind, depth)), glyphs(opened)));
                if !matches!(kind, Block::If | Block::Else) {
                    entries.push((placed.closed.at(block(kind, depth)), glyphs(closed)));
                }
            };
            both(Block::If, &[Code::IfFalse(depth)], &[]);
            both(Block::Else, &[], &[]);
            both(Block::While, &[Code::ExitIfFalse(depth)], &[Code::Back(depth, false)]);
            both(Block::Loop, &[], &[Code::Back(depth, true)]);
            both(Block::Function, &[], &[Code::Return, Code::FunctionEnd]);
            both(Block::Main, &[], &[]);
            both(Block::For, &[], &[Code::NextItem(depth), Code::Back(depth, false)]);
            both(Block::Bare, &[], &[]);
            both(Block::Match, &[Code::Store(limit)], &[]);
            let start = self.code(Code::LoopStart(depth));
            entries.push((placed.repeat.at(depth * 2), vec![start]));
            entries.push((placed.repeat.at(depth * 2 + 1), vec![start]));
        }
        entries.extend(
            placed
                .semicolon
                .iter()
                .chain(placed.open.iter())
                .chain(placed.close.iter())
                .map(|glyph| (glyph, vec![])),
        );
        for (index, name) in self.lexer.names.iter().enumerate() {
            entries.push((name, vec![self.code(Code::Load(Tag::Name(index)))]));
        }
        self.change("instructions", entries);
        self.print_arrays();

        let operations = Op::ALL
            .map(|op| self.code(Code::OpNumber(op)))
            .into_iter()
            .collect::<Set>();
        let operations = set![operations, self.code(Code::LoadNumber)];
        let load = self.before("load number", &var.first(), self.code(Code::LoadNumber));
        let rules = vec![rule![var.first()].back([operations]), rule![var.first()].run(0, load)];
        self.pass("numbers", None, rules);

        self.fuse_statements();
        self.fuse_loads();
    }

    /// `{:?}` for a name that is an array or a tuple by then goes through its items.
    fn print_arrays(&mut self) {
        let placed = self.placed;
        let delete = self.cells.delete;
        let mark = |mark: Mark| Code::PrintMark(mark.index());
        let [before, print, after] =
            [mark(Mark::QuoteBefore), Code::Print, mark(Mark::QuoteAfter)].map(|code| self.code(code));
        let mut rules = Vec::new();
        for name in 0..NAMES {
            let [load, store, parameter, array, tuple] = [
                Code::Load(Tag::Name(name)),
                Code::Store(Tag::Name(name)),
                Code::Parameter(name),
                Code::NewArray(name),
                Code::NewTuple(name),
            ]
            .map(|code| self.code(code));
            let to_all = [placed.print_array, placed.print_tuple].map(|to| self.to("print all", load, to.at(name)));
            // whatever got the name last
            let last = vec![
                rule![load].back([array.into()]).run(0, to_all[0]),
                rule![load].back([tuple.into()]).run(0, to_all[1]),
            ];
            let last = self.gsub.rules(
                "last with the name",
                Some(set![load, store, parameter, array, tuple]),
                last,
            );
            rules.push(rule![before, load, print, after].run(1, last));
            rules.push(rule![load, before, print, after].run(0, last));
        }
        self.pass("arrays to print", None, rules);

        let all = set![placed.print_array, placed.print_tuple];
        let rules = vec![
            rule![before, all, print, after]
                .run(3, delete)
                .run(2, delete)
                .run(0, delete),
            rule![all, before, print, after]
                .run(3, delete)
                .run(2, delete)
                .run(1, delete),
        ];
        self.pass("only the array", None, rules);

        let item = [
            mark(Mark::QuoteBefore),
            Code::Print,
            mark(Mark::QuoteAfter),
            mark(Mark::Separator),
        ];
        let mut entries = Vec::new();
        for (family, is_tuple) in [(placed.print_array, false), (placed.print_tuple, true)] {
            let [open, close] = [Mark::Open(is_tuple), Mark::Close(is_tuple)].map(|end| self.code(mark(end)));
            for (name, glyph) in family.iter().enumerate() {
                let items = self.each_item(name, &item);
                entries.push((glyph, [&[open], items.as_slice(), &[close]].concat()));
            }
        }
        self.change("print items", entries);
    }

    fn change_code(&mut self, name: &str, changes: impl IntoIterator<Item = (Code, Code)>) -> Lookup {
        let changes = changes.into_iter().map(|(from, to)| (self.code(from), [self.code(to)]));
        let changes: Vec<_> = changes.collect();
        self.gsub.replace(name, changes)
    }

    /// Turns instructions that often follow each other into one that does it all, on one trip to the memory.
    fn fuse_statements(&mut self) {
        let var = self.cells.var;
        let delete = self.cells.delete;
        let zero = Set::from(var.small.at(0));
        let mut rules = Vec::new();

        let add: Set = self.code(Code::OpNumber(Op::Add)).into();
        let to_into = self.change_code(
            "change variable",
            Op::ARITHMETIC.map(|op| (Code::OpNumber(op), Code::Into(op, 0))),
        );
        let operations: Set = Op::ARITHMETIC
            .map(|op| self.code(Code::OpNumber(op)))
            .into_iter()
            .collect();
        let to_print = self.change_code(
            "print name",
            (0..NAMES).map(|name| (Code::Load(Tag::Name(name)), Code::PrintName(name))),
        );
        let to_print_line = self.change_code(
            "print name on line",
            (0..NAMES).map(|name| (Code::Load(Tag::Name(name)), Code::PrintNameLine(name))),
        );
        let [print, new_line] = [Code::Print, Code::NewLine].map(|code| self.code(code));
        for name in 0..NAMES {
            let [load, store] = [Code::Load(Tag::Name(name)), Code::Store(Tag::Name(name))].map(|code| self.code(code));
            let to_increment = self.change_code("increment", [(Code::Load(Tag::Name(name)), Code::Increment(name))]);
            rules.extend([
                rule![load, add, var.small.at(1), store]
                    .run(3, delete)
                    .run(2, delete)
                    .run(1, delete)
                    .run(0, to_increment),
                rule![load, operations, var.number(), store]
                    .run(3, delete)
                    .run(1, to_into)
                    .run(1, self.cells.add[name])
                    .run(0, delete),
                rule![load, print, new_line]
                    .run(2, delete)
                    .run(1, delete)
                    .run(0, to_print_line),
                rule![load, print].run(1, delete).run(0, to_print),
            ]);
        }
        let to_line = self.change_code("print on line", [(Code::Print, Code::PrintLine)]);
        rules.push(rule![print, new_line].run(1, delete).run(0, to_line));
        let strings = (0..STRINGS).map(|index| (Code::PrintString(index), Code::PrintStringLine(index)));
        let to_line = self.change_code("print string on line", strings);
        let strings: Set = (0..STRINGS).map(|index| self.code(Code::PrintString(index))).collect();
        rules.push(rule![strings, new_line].run(1, delete).run(0, to_line));

        // comparing to zero, and to a thousand, which is the first number that does not fit in one glyph
        let branches: Set = (0..BLOCKS)
            .flat_map(|depth| [Code::IfFalse(depth), Code::ExitIfFalse(depth)])
            .map(|code| self.code(code))
            .collect();
        let unless = [
            (
                Op::Eq,
                Code::IfNonzero as fn(usize) -> Code,
                Code::ExitIfNonzero as fn(usize) -> Code,
            ),
            (Op::Ne, Code::IfZero, Code::ExitIfZero),
        ];
        for (op, if_code, exit_code) in unless {
            let changes = (0..BLOCKS).flat_map(|depth| {
                [
                    (Code::IfFalse(depth), if_code(depth)),
                    (Code::ExitIfFalse(depth), exit_code(depth)),
                ]
            });
            let to_unless = self.change_code("compare to zero", changes);
            rules.push(
                rule![self.code(Code::OpNumber(op)), zero, branches]
                    .run(2, to_unless)
                    .run(1, delete)
                    .run(0, delete),
            );
        }
        let order = [(Op::Lt, Op::Le), (Op::Ge, Op::Gt)].map(|(from, to)| (Code::OpNumber(from), Code::OpNumber(to)));
        let compared: Set = order.iter().map(|&(from, _)| self.code(from)).collect();
        let to_other = self.change_code("compare to less", order);
        let wide_zero = var.wide_zero();
        let to_less = self
            .gsub
            .replace("one less than a thousand", [(wide_zero[3], [var.small.at(999)])]);
        rules.push(
            rule![compared, wide_zero[0], wide_zero[1], var.groups[1].at(1), wide_zero[3]]
                .run(4, to_less)
                .run(3, delete)
                .run(2, delete)
                .run(1, delete)
                .run(0, to_other),
        );

        let to_operation = self.change_code(
            "operate on pending",
            Op::ALL.map(|op| (Code::Op(op, Tag::Right), Code::OpPending(op, 0))),
        );
        let operations: Set = Op::ALL
            .map(|op| self.code(Code::Op(op, Tag::Right)))
            .into_iter()
            .collect();
        let store_right = self.code(Code::Store(Tag::Right));
        for index in 0..PENDING {
            rules.push(
                rule![store_right, self.code(Code::Load(Tag::Pending(index))), operations]
                    .run(2, to_operation)
                    .run(2, self.cells.add[index])
                    .run(1, delete)
                    .run(0, delete),
            );
        }

        // the last part of a tuple does not have to wait for the others
        let names: Vec<Code> = (0..NAMES).map(|name| Code::Store(Tag::Name(name))).collect();
        let stores: Set = names.iter().map(|&code| self.code(code)).collect();
        for parts in 2..=TUPLE {
            let last = part(parts - 1);
            let between = (0..parts - 1).flat_map(|index| [self.code(Code::Load(part(index))).into(), stores.clone()]);
            let row = std::iter::once(Set::from(self.code(Code::Store(last))))
                .chain(between)
                .chain([self.code(Code::Load(last)).into()]);
            let row: Vec<Set> = row.collect();
            let to_store = self.change_code("store last part", [(Code::Store(last), names[0])]);
            for (&name, &by_name) in names.iter().zip(&self.cells.add) {
                let rule = Rule::new(row.iter().cloned().chain([self.code(name).into()]));
                rules.push(
                    rule.run(2 * parts, delete)
                        .run(2 * parts - 1, delete)
                        .run(0, to_store)
                        .run(0, by_name),
                );
            }
        }
        self.pass("fuse statements", None, rules);
    }

    /// Leaves out loading what is still there, and loads together with what comes next.
    fn fuse_loads(&mut self) {
        let var = self.cells.var;
        let delete = self.cells.delete;
        let mut rules = Vec::new();
        for name in 0..NAMES {
            let [load, store] = [Code::Load(Tag::Name(name)), Code::Store(Tag::Name(name))].map(|code| self.code(code));
            let into: Set = Op::ARITHMETIC
                .map(|op| self.code(Code::Into(op, name)))
                .into_iter()
                .collect();
            rules.push(rule![store, load].run(1, delete));
            rules.push(rule![into, var.small, load].run(2, delete));
        }

        for depth in 0..BLOCKS {
            let [store, load] =
                [Code::Store(Tag::Limit(depth)), Code::Load(Tag::Limit(depth))].map(|code| self.code(code));
            rules.push(rule![store, load].run(1, delete));
        }

        let pairs = Op::ALL
            .into_iter()
            .flat_map(|op| (0..PAIRED).map(move |right| (Code::Op(op, Tag::Name(right)), Code::LoadOp(op, 0, right))));
        let operations: Set = pairs.clone().map(|(from, _)| self.code(from)).collect();
        let to_pair = self.change_code("load and operate", pairs);
        for name in 0..PAIRED {
            rules.push(
                rule![self.code(Code::Load(Tag::Name(name))), operations]
                    .run(1, to_pair)
                    .run(1, self.cells.add[name * PAIRED])
                    .run(0, delete),
            );
        }
        // `x + 1`, and `1 + x` too when that is the same
        let to_then = self.change_code(
            "load and then",
            Op::ALL.map(|op| (Code::OpNumber(op), Code::LoadThen(op, 0))),
        );
        let on_numbers: Set = Op::ALL.map(|op| self.code(Code::OpNumber(op))).into_iter().collect();
        for name in 0..NAMES {
            rules.push(
                rule![self.code(Code::Load(Tag::Name(name))), on_numbers, var.number()]
                    .run(1, to_then)
                    .run(1, self.cells.add[name])
                    .run(0, delete),
            );
        }
        for op in [Op::Add, Op::Mul, Op::Eq, Op::Ne] {
            let to_then = self.change_code("then load", [(Code::LoadNumber, Code::LoadThen(op, 0))]);
            for name in 0..NAMES {
                let operation = self.code(Code::Op(op, Tag::Name(name)));
                rules.push(
                    rule![self.code(Code::LoadNumber), var.number(), operation]
                        .run(2, delete)
                        .run(0, to_then)
                        .run(0, self.cells.add[name]),
                );
            }
        }

        let names = || (0..NAMES).map(Tag::Name);
        let stores: Set = names().map(|name| self.code(Code::Store(name))).collect();
        let to_take = (0..NAMES).map(|name| (Code::Store(Tag::Name(name)), Code::TakePart(name)));
        let to_take = self.change_code("take part", to_take);
        rules.push(
            rule![self.code(Code::Load(part(0))), stores]
                .run(1, to_take)
                .run(0, delete),
        );
        self.pass("fuse loads", None, rules);
    }

    /// Anything that is still a token was not used right.
    fn finish(&mut self) {
        let Placed { wrong, immutable, .. } = self.placed;
        let better = set![immutable, self.lexer.any(&[Token::TooLong, Token::TooManyNames])];
        let finished = set![self.vm.code, self.cells.var.all(), self.lexer.end, wrong, better];
        let left = self.visible.minus(&finished);
        self.change("what is left", left.iter().map(|glyph| (glyph, vec![wrong])).collect());

        // the rest of a bad assignment is always left over too, and the first error is the better one
        let rules = vec![rule![wrong].back([better.clone()]).run(0, self.cells.delete)];
        self.pass("first error", Some(set![wrong, better]), rules);
    }
}
