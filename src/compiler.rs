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
use crate::vm::{BLOCKS, Code, FIRST_PART, NAMES, PAIRED, PARENS, PENDING, PENDING_PER_DEPTH, Tag, Vm};
use crate::{rule, set};

/// How many arguments a format string can take.
const FORMAT_ARGUMENTS: usize = 6;
const DEPTHS: usize = PARENS + 1;
const LEVELS: usize = BLOCKS + 1;

/// Binary operators, in the order of their glyphs.
const BINARY: [(Token, Level); 13] = [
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
}

const KINDS: [Block; 8] = [
    Block::If,
    Block::Else,
    Block::While,
    Block::Loop,
    Block::For,
    Block::Function,
    Block::Main,
    Block::Bare,
];

/// What happens at the end of a statement: storing to a name, returning, leaving a loop, storing to an array, or taking
/// one of the values of a tuple back.
const RETURNS: usize = NAMES;
const BREAKS: usize = RETURNS + 1;
const PUTS: usize = BREAKS + BLOCKS;
const PARTS: usize = PUTS + NAMES;
/// How many values a tuple can have.
const TUPLE: usize = 4;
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
    tuple_comma: Family,
    tuple_close: Family,
    /// The parts of a `for` over an array that depend on its depth.
    array_loop: Family,
    array_check: Family,
    loop_name: Family,
    loop_end_name: Family,
    /// Names where they are declared: once and for all, with `mut`, or without a value.
    fixed: Family,
    mutable: Family,
    late: Family,
    /// Something that is not right. The program does not start if there is one.
    wrong: Glyph,
    /// A second assignment to a name without `mut`.
    immutable: Glyph,
}

pub struct Compiler {
    placed: Placed,
    pub addable: Set,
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
            tuple_comma: glyphs.marks("tuple comma", TUPLE),
            tuple_close: glyphs.marks("tuple )", TUPLE),
            array_loop: glyphs.marks("array loop", BLOCKS),
            array_check: glyphs.marks("array check", BLOCKS),
            loop_name: glyphs.marks("loop name", NAMES),
            loop_end_name: glyphs.marks("loop end name", NAMES),
            fixed: glyphs.marks("fixed name", NAMES),
            mutable: glyphs.marks("mutable name", NAMES),
            late: glyphs.marks("late name", NAMES),
            wrong: glyphs.mark("wrong"),
            immutable: glyphs.mark("immutable"),
        };
        let addable = set![placed.ending, placed.loop_end_name, placed.array_check];
        let first = placed.minus;
        let tokens = set![
            lexer.all_tokens(),
            lexer.names,
            lexer.piece_tokens,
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
        builder.methods();
        builder.declarations();
        builder.operands();
        builder.grammar();
        builder.separators();
        builder.parentheses();
        builder.levels();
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

    /// Takes away the punctuation of methods.
    fn methods(&mut self) {
        let delete = self.cells.delete;
        let [dot, open, close] = [Token::Dot, Token::OpenParen, Token::CloseParen].map(|token| self.token(token));
        let without = self.lexer.any(&[Token::Length, Token::Absolute]);
        let with = self.lexer.any(&[Token::Push, Token::Swap]);
        let nothing = rule![dot, self.token(Token::Iterate), open, close];
        let rules = vec![
            rule![dot, without, open, close]
                .run(3, delete)
                .run(2, delete)
                .run(0, delete),
            rule![dot, with].run(0, delete),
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
        let trailing =
            rule![self.token(Token::Comma), set![close, self.token(Token::CloseParen)]].run(0, self.cells.delete);
        self.pass("commas at the end", None, vec![trailing]);

        let names = self.lexer.names;
        let length = i32::from(self.code(Code::Length(0))) - i32::from(names.at(0));
        let length = self.gsub.shift("length of", vec![(names.into(), length)]);
        let rule = rule![names, self.token(Token::Length)]
            .run(1, self.cells.delete)
            .run(0, length);
        self.pass("lengths", None, vec![rule]);
        self.change(
            "absolute",
            vec![(self.lexer.token(Token::Absolute), vec![self.code(Code::Absolute)])],
        );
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
        for (index, name) in names.iter().enumerate() {
            let begin = self.to("start of array", open.clone(), placed.array_open.at(index));
            rules.push(
                rule![name, assign, vector, open]
                    .run(3, begin)
                    .run(2, delete)
                    .run(1, delete)
                    .run(0, make),
            );
            rules.push(rule![name, assign, open].run(2, begin).run(1, delete).run(0, make));

            let ending = |level: usize| placed.ending.at(level * ENDINGS + PUTS + index);
            let put = (0..LEVELS).map(|level| (placed.assign.at(level), [ending(level)]));
            let put = self.gsub.replace("put at end", put.collect::<Vec<_>>());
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
                rule![close, assign].run(1, put).run(0, aside),
                rule![close, placed.compound_assign].run(1, compounds).run(0, aside),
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
        for name in 0..NAMES {
            let entries = [
                (comma, [placed.array_comma.at(name)]),
                (close_bracket, [placed.array_close.at(name)]),
                (separator, [placed.array_separator.at(name)]),
            ];
            let next = self.gsub.replace("part of array", entries);
            let fill = self
                .gsub
                .replace("end of fill", [(close_bracket, [placed.array_fill.at(name)])]);
            let before = set![placed.array_open.at(name), placed.array_comma.at(name)];
            rules.push(rule![any].back([before]).run(0, next));
            rules.push(
                rule![close_bracket]
                    .back([placed.array_separator.at(name).into()])
                    .run(0, fill),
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
        let mut rules = Vec::new();
        for (index, name) in names.iter().enumerate() {
            let to_index = self.to("index", placed.close_bracket, self.code(Code::Index(index)));
            let push = self.to("push", close.clone(), self.code(Code::Push(index)));
            let swap = self.to("swap", close.clone(), self.code(Code::SwapItems(index)));
            let push = self.gsub.rules(
                "end of push",
                Some(close.clone()),
                vec![rule![name, close].run(1, push)],
            );
            let swap = vec![rule![name, comma, close].run(2, swap).run(1, aside)];
            let swap = self.gsub.rules("end of swap", Some(set![comma, close]), swap);
            for (token, end) in [(Token::Push, push), (Token::Swap, swap)] {
                let rule = rule![name, self.token(token), open].run(0, end);
                rules.push(rule.run(2, delete).run(1, delete).run(0, delete));
            }
            for depth in 0..PARENS {
                let close: Set = placed.close_bracket.at(depth).into();
                let find = vec![rule![name, close].run(1, to_index)];
                let find = self.gsub.rules("end of index", Some(close), find);
                rules.push(
                    rule![name, placed.open_bracket.at(depth)]
                        .run(0, find)
                        .run(1, delete)
                        .run(0, delete),
                );
            }
        }
        self.pass("indexes", None, rules);
    }

    /// `for x in array {`, with a hidden index where other loops have their limit.
    fn array_loops(&mut self) {
        let placed = self.placed;
        let names = self.lexer.names;
        let opened = |depth| placed.opened.at(block(Block::For, depth));
        self.add_gaps(&self.blocks_of(placed.opened, &[Block::For]), 3);

        let item = |name| {
            [
                self.vm.glyph(Code::HasItem(name)),
                placed.array_check.at(0),
                self.vm.glyph(Code::Index(name)),
            ]
        };
        let item = names.iter().enumerate().map(|(index, name)| (name, item(index)));
        let item = self.gsub.replace("next item", item.collect::<Vec<_>>());
        let headers = self.blocks_of(placed.opened, &[Block::For]);
        let stores: Vec<Lookup> = (0..NAMES)
            .map(|name| self.to("store item", headers.clone(), self.code(Code::Store(Tag::Name(name)))))
            .collect();
        let mut rules = Vec::new();
        for depth in 0..BLOCKS {
            let start = self.to("start of array loop", placed.loop_name, placed.array_loop.at(depth));
            for (name, &store) in stores.iter().enumerate() {
                let rule = rule![placed.loop_name.at(name), names, placed.boundary, opened(depth)];
                rules.push(
                    rule.run(3, store)
                        .run(1, item)
                        .run(2, self.cells.add[depth])
                        .run(0, start),
                );
            }
        }
        self.pass("array loops", None, rules);
        self.remove_gaps();
    }

    /// Finds assignments to names that are not `mut`.
    fn declarations(&mut self) {
        let placed = self.placed;
        let names = self.lexer.names;
        let (start, mutable, end) = (
            self.token(Token::Let),
            self.token(Token::Mut),
            self.token(Token::Semicolon),
        );
        let [fix, make_mutable, make_late] = [placed.fixed, placed.mutable, placed.late]
            .map(|to| self.gsub.shift("declare", vec![(names.into(), names.distance_to(to))]));
        let rules = vec![
            rule![start, names, end].run(1, make_late),
            rule![start, mutable, names, end].run(2, make_late),
            rule![set![start, self.token(Token::For)], names].run(1, fix),
            rule![mutable, names].run(1, make_mutable),
        ];
        self.pass("declarations", None, rules);

        let assigns = set![self.token(Token::Assign), self.lexer.any(&COMPOUND)];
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
        self.change("no declarations", entries);
    }

    /// Finds operators without something to work on, and values without an operator between them.
    fn grammar(&mut self) {
        let names: Set = self.lexer.names.into();
        let var = self.cells.var;
        let value = set![names, var.first()];
        let blocks = [Token::If, Token::Loop, Token::OpenBrace];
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
        ];
        let operand = set![names, var.small, var.groups[0], self.lexer.any(&ends)];
        let (minus, star, reference) = (
            self.token(Token::Sub),
            self.token(Token::Mul),
            self.token(Token::Ampersand),
        );
        let to_sign = self.to("to sign", minus.clone(), self.placed.minus);

        let strings = self.lexer.piece_tokens;
        let to_value = self.gsub.shift(
            "string value",
            vec![(
                strings.into(),
                i32::from(var.special(STRING)) - i32::from(strings.at(0)),
            )],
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

    fn levels(&mut self) {
        let placed = self.placed;
        let one = |token| self.lexer.token(token);
        let tagged: Vec<Vec<(Glyph, Glyph)>> = (0..LEVELS)
            .map(|level| {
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
                ];
                for (index, token) in COMPOUND.into_iter().enumerate() {
                    entries.push((one(token), placed.compound_assign.at(level * COMPOUND.len() + index)));
                }
                entries
            })
            .collect();
        let raw: Set = tagged[0].iter().map(|(from, _)| *from).collect();
        let after = (0..LEVELS)
            .map(|level| {
                let mut after: Set = tagged[level][2..].iter().map(|&(_, to)| to).collect();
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
        let refuse = self.to("block in condition", bare.clone(), placed.wrong);
        self.pass(
            "blocks in conditions",
            None,
            vec![rule![bare].back([placed.boundary.into(), values]).run(0, refuse)],
        );

        let rules = (0..BLOCKS)
            .map(|depth| {
                let close = placed.close_brace.at(depth);
                let opened = |kind| placed.opened.at(block(kind, depth));
                let rules = KINDS
                    .into_iter()
                    .map(|kind| {
                        let to = placed.closed.at(block(kind, depth));
                        let change = self.gsub.replace(format!("close {kind:?}"), [(close, [to])]);
                        rule![close].back([opened(kind).into()]).run(0, change)
                    })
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
        let rule = rule![self.token(Token::For), names, self.token(Token::In)];
        self.pass(
            "for headers",
            None,
            vec![rule.run(2, delete).run(1, start).run(0, delete)],
        );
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
        let named = rule![lexer.names, self.token(Token::PrintNamed)]
            .run(1, to_print)
            .run(0, load);
        self.pass("names in strings", None, vec![named]);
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

        let parts: Vec<Glyph> = (0..STRINGS)
            .map(Code::PrintString)
            .chain((0..NAMES).map(|name| Code::Load(Tag::Name(name))))
            .chain([Code::Print, Code::NewLine])
            .map(|code| self.code(code))
            .collect();
        let all_parts: Set = parts.iter().copied().collect();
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
            .map(|&part| self.before("move part", &targets, part))
            .collect();
        let moves: Vec<Lookup> = (1..=FORMAT_ARGUMENTS)
            .map(|arguments| {
                let any = set![hole, end, targets];
                let rules = parts.iter().zip(&moves).map(|(&part, &insert)| {
                    let rest = std::iter::repeat_n(any.clone(), arguments + 2);
                    Rule::new(std::iter::once(part.into()).chain(rest)).run(arguments + 2, insert)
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

        let mut entries = vec![(self.lexer.token(Token::If), vec![])];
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
            for &name in &names {
                let to_store = self.change_code("store last part", [(Code::Store(last), name)]);
                let rule = Rule::new(row.iter().cloned().chain([self.code(name).into()]));
                rules.push(rule.run(2 * parts, delete).run(2 * parts - 1, delete).run(0, to_store));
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
