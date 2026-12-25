//! Turns the text of a program into tokens.
//!
//! Characters only ever change what they look like. Tokens are invisible glyphs that appear next to them, and then all
//! move to right after the program's last character, where the compiler and the machine have them close together.

use std::collections::BTreeMap;

use crate::cargo::{Cargo, LETTERS};
use crate::cells::{Amount, Cells, FALSE, STRINGS, TOP_ZERO, TRUE};
use crate::glyphs::{Family, Glyphs};
use crate::otl::{Gsub, Lookup, Rule};
use crate::output::LONGEST;
use crate::set::{Glyph, Set};
use crate::text::{FUEL_BLOCK, Role, Text, is_word};
use crate::vm::NAMES;
use crate::{rule, set};

/// Names are told apart by this many letters from their end.
const NAME_LETTERS: usize = 12;
/// Names with the same hash in the same group are looked for together.
const GROUPS: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Token {
    Let,
    Mut,
    Fn,
    Main,
    If,
    Else,
    While,
    Loop,
    Match,
    For,
    In,
    Break,
    Continue,
    Return,
    As,
    Kind,
    Vector,
    PrintLine,
    Print,
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
    Not,
    Ampersand,
    Assign,
    AddAssign,
    SubAssign,
    MulAssign,
    DivAssign,
    RemAssign,
    Range,
    RangeInclusive,
    Arrow,
    /// Between a pattern and what happens when it fits.
    FatArrow,
    /// Between patterns.
    Bar,
    /// `_`, when it is a pattern.
    Otherwise,
    OpenParen,
    CloseParen,
    OpenBrace,
    CloseBrace,
    OpenBracket,
    CloseBracket,
    Comma,
    Semicolon,
    Colon,
    Dot,
    /// Around the parts of a string.
    StringStart,
    StringEnd,
    /// Where a format string takes the next argument.
    Hole,
    /// After a name in a format string.
    PrintNamed,
    /// How a hole wants its value: a width comes after these.
    PadLeft,
    PadZeros,
    PadNumber,
    /// These come after the hole.
    PadRight,
    PadText,
    /// Before and after a hole that shows strings in quotes.
    QuoteBefore,
    QuoteAfter,
    LineBreak,
    /// `.len()`, `.push`, `.swap` and `.abs()`, without the dot.
    Length,
    Push,
    Swap,
    Absolute,
    IsEmpty,
    Contains,
    Sum,
    /// `.min(x)` and the like, which are operators here.
    Min,
    Max,
    Power,
    /// What can come after the range of a `for`, or after its array.
    Reverse,
    StepBy,
    Enumerate,
    /// `.iter()`, which does nothing here.
    Iterate,
    /// `::`.
    Path,
    /// There are too many pieces of strings, or one has too many characters.
    TooLong,
    TooManyNames,
    /// Something that is not part of the language.
    Wrong,
}

pub const WORDS: [(&str, Role, Token); 40] = [
    ("let", Role::Keyword, Token::Let),
    ("const", Role::Keyword, Token::Let),
    ("mut", Role::Keyword, Token::Mut),
    ("fn", Role::Keyword, Token::Fn),
    ("main", Role::Call, Token::Main),
    ("if", Role::Keyword, Token::If),
    ("else", Role::Keyword, Token::Else),
    ("while", Role::Keyword, Token::While),
    ("loop", Role::Keyword, Token::Loop),
    ("match", Role::Keyword, Token::Match),
    ("for", Role::Keyword, Token::For),
    ("in", Role::Keyword, Token::In),
    ("break", Role::Keyword, Token::Break),
    ("continue", Role::Keyword, Token::Continue),
    ("return", Role::Keyword, Token::Return),
    ("as", Role::Keyword, Token::As),
    ("println!", Role::Call, Token::PrintLine),
    ("print!", Role::Call, Token::Print),
    ("i8", Role::Kind, Token::Kind),
    ("i16", Role::Kind, Token::Kind),
    ("i32", Role::Kind, Token::Kind),
    ("i64", Role::Kind, Token::Kind),
    ("i128", Role::Kind, Token::Kind),
    ("isize", Role::Kind, Token::Kind),
    ("u8", Role::Kind, Token::Kind),
    ("u16", Role::Kind, Token::Kind),
    ("u32", Role::Kind, Token::Kind),
    ("u64", Role::Kind, Token::Kind),
    ("u128", Role::Kind, Token::Kind),
    ("usize", Role::Kind, Token::Kind),
    ("bool", Role::Kind, Token::Kind),
    ("str", Role::Kind, Token::Kind),
    // these are words so that using them is an error, and not a variable that does not exist
    ("struct", Role::Keyword, Token::Wrong),
    ("enum", Role::Keyword, Token::Wrong),
    ("impl", Role::Keyword, Token::Wrong),
    ("use", Role::Keyword, Token::Wrong),
    ("static", Role::Keyword, Token::Wrong),
    ("unsafe", Role::Keyword, Token::Wrong),
    ("f32", Role::Kind, Token::Wrong),
    ("f64", Role::Kind, Token::Wrong),
];

/// Words that only mean something after a dot. They can be names anywhere else.
pub const METHODS: [(&str, Token); 14] = [
    ("len", Token::Length),
    ("push", Token::Push),
    ("swap", Token::Swap),
    ("abs", Token::Absolute),
    ("iter", Token::Iterate),
    ("is_empty", Token::IsEmpty),
    ("contains", Token::Contains),
    ("sum", Token::Sum),
    ("min", Token::Min),
    ("max", Token::Max),
    ("pow", Token::Power),
    ("rev", Token::Reverse),
    ("step_by", Token::StepBy),
    ("enumerate", Token::Enumerate),
];

/// Longer ones come before the ones they start with.
pub const SYMBOLS: [(&str, Token); 42] = [
    ("..=", Token::RangeInclusive),
    ("..", Token::Range),
    ("==", Token::Eq),
    ("!=", Token::Ne),
    ("<=", Token::Le),
    (">=", Token::Ge),
    ("&&", Token::And),
    ("||", Token::Or),
    ("+=", Token::AddAssign),
    ("-=", Token::SubAssign),
    ("*=", Token::MulAssign),
    ("/=", Token::DivAssign),
    ("%=", Token::RemAssign),
    ("->", Token::Arrow),
    ("=>", Token::FatArrow),
    ("::", Token::Path),
    ("+", Token::Add),
    ("-", Token::Sub),
    ("*", Token::Mul),
    ("/", Token::Div),
    ("%", Token::Rem),
    ("<", Token::Lt),
    (">", Token::Gt),
    ("!", Token::Not),
    ("&", Token::Ampersand),
    ("=", Token::Assign),
    ("(", Token::OpenParen),
    (")", Token::CloseParen),
    ("{", Token::OpenBrace),
    ("}", Token::CloseBrace),
    ("[", Token::OpenBracket),
    ("]", Token::CloseBracket),
    (",", Token::Comma),
    (";", Token::Semicolon),
    (":", Token::Colon),
    (".", Token::Dot),
    ("|", Token::Bar),
    ("^", Token::Wrong),
    ("#", Token::Wrong),
    ("@", Token::Wrong),
    ("?", Token::Wrong),
    ("'", Token::Wrong),
];

pub struct Lexer {
    cargo: Cargo,
    /// Tokens in the text, and the ones the compiler gets.
    raw: Family,
    tokens: Family,
    /// Names, once they are told apart.
    pub names: Family,
    /// Right before each part of a string that prints as it is. These stay in the text.
    pub pieces: Family,
    /// The same parts, where the tokens are.
    pub piece_tokens: Family,
    /// The first string that is the same as one before the end of it.
    same: Family,
    pub same_tokens: Family,
    /// The start of a string that is a value, while it gets its hash.
    valued: Family,
    /// Says that the program ran out of fuel, unless it gets to its end and takes this away.
    pub out_of_fuel: Glyph,
    /// Comes before the first token.
    pub entry: Glyph,
    /// Comes after the last token.
    pub end: Glyph,
    /// Means nothing. After a rule that makes the line longer somewhere else, HarfBuzz goes on that much further to the
    /// right than it should, and this is there to be skipped.
    pub gap: Glyph,
    hash: Family,
    check: Family,
    known: Known,
    /// Glyphs that `Cells::add` has to work on.
    pub addable: Set,
}

/// The table of names, right after the last token: a hash, a second one, and which name it is.
#[derive(Clone, Copy)]
struct Known {
    hash: Family,
    check: Family,
    /// The second hash of a name whose first one is what is being looked for.
    candidate: Family,
    name: Family,
    found: Family,
    /// Comes before the first name.
    start: Glyph,
    /// How many names there are.
    count: Family,
    fresh: [Glyph; 2],
}

/// What one letter adds to the two hashes of a name, by its distance from the end.
fn letter_hash(letter: char, from_end: usize) -> [usize; 2] {
    let position = ('0'..='z')
        .filter(|&other| is_word(other))
        .position(|other| other == letter)
        .expect("a word");
    [(389, 7), (571, 11)].map(|(factor, start)| {
        let scale = (0..from_end).fold(start, |scale, _| scale * factor % 1000);
        (position + 1) * scale % 1000
    })
}

/// A way to say how wide a hole is.
struct Width {
    /// `<`, `>`, or `0` for zeros instead of spaces.
    flag: Option<char>,
    before: Vec<Set>,
}

struct Builder<'a> {
    gsub: &'a mut Gsub,
    cells: &'a Cells,
    text: &'a Text,
    lexer: Lexer,
}

impl Lexer {
    pub fn new(glyphs: &mut Glyphs, gsub: &mut Gsub, cells: &Cells, text: &Text, entry: Glyph) -> Self {
        let cargo = Cargo::new(glyphs);
        let [raw, tokens] = cargo.tokens();
        let names = glyphs.marks("name", NAMES);
        let piece_tokens = glyphs.marks("piece token", STRINGS);
        let same = glyphs.marks("same string", STRINGS);
        let same_tokens = glyphs.marks("same string token", STRINGS);
        let hash = glyphs.marks("hash", 2000);
        let check = glyphs.marks("second hash", 2000);
        let known = Known {
            hash: glyphs.marks("known hash", 1000),
            check: glyphs.marks("known second hash", 1000),
            candidate: glyphs.marks("candidate", 1000),
            name: glyphs.marks("known name", NAMES),
            found: glyphs.marks("found name", NAMES),
            start: glyphs.mark("known names start"),
            count: glyphs.marks("known names", NAMES + 1),
            fresh: [glyphs.mark("fresh hash"), glyphs.mark("fresh second hash")],
        };
        let addable = set![
            cargo.addable(),
            same,
            names,
            piece_tokens,
            same_tokens,
            hash.range(0..1000),
            check.range(0..1000),
            known.hash,
            known.check
        ];
        let lexer = Self {
            cargo,
            raw,
            tokens,
            names,
            pieces: glyphs.marks("piece", STRINGS),
            piece_tokens,
            same,
            same_tokens,
            valued: glyphs.marks("string that is a value", STRINGS),
            out_of_fuel: glyphs.mark("out of fuel"),
            entry,
            gap: glyphs.mark("gap"),
            end: glyphs.mark("end"),
            hash,
            check,
            known,
            addable,
        };

        let mut builder = Builder {
            gsub,
            cells,
            text,
            lexer,
        };
        builder.roles();
        builder.edges();
        builder.words();
        builder.numbers();
        builder.names();
        builder.symbols();
        builder.strings();
        builder.same_strings();
        builder.kinds();
        builder.pack();
        builder.gather();
        builder.lexer
    }

    /// The table of names, which only the lexer needs.
    pub fn table(&self) -> Set {
        let known = self.known;
        let parts = set![
            known.hash,
            known.check,
            known.candidate,
            known.name,
            known.found,
            known.start,
            known.count
        ];
        set![parts, self.cargo.known_letters(), known.fresh[0], known.fresh[1]]
    }

    /// How many names there are, which comes after the end.
    pub fn name_counts(&self) -> Family {
        self.known.count
    }

    pub fn token(&self, token: Token) -> Glyph {
        self.tokens.at(token as usize)
    }

    fn raw(&self, token: Token) -> Glyph {
        self.raw.at(token as usize)
    }

    pub fn any(&self, tokens: &[Token]) -> Set {
        tokens.iter().map(|&token| self.token(token)).collect()
    }

    pub fn all_tokens(&self) -> Set {
        self.tokens.into()
    }
}

impl Builder<'_> {
    fn plain(&self, character: char) -> Set {
        self.text.glyph(Role::Plain, character).into()
    }

    fn insert_after(&mut self, name: &str, at: Glyph, looks: Glyph, inserted: &[Glyph]) -> Lookup {
        self.gsub.replace(name, [(at, [&[looks], inserted].concat())])
    }

    fn pass(&mut self, name: &str, filter: Option<Set>, rules: Vec<Rule>) {
        let lookup = self.gsub.rules(name, filter, rules);
        self.gsub.pass(lookup);
    }

    /// Every glyph that is not in a set, whether it is text or not.
    fn anything_but(&self, not: &Set) -> Set {
        let last = self.lexer.end;
        Set::from(0..=last).minus(not)
    }

    /// Finds strings and comments. Each character decides by what the one before it turned out to be.
    fn roles(&mut self) {
        let text = self.text;
        let any = text.all(Role::Plain);
        let one = |character| Set::from(text.glyph(Role::Plain, character));
        let to = |role| text.change(role);
        let mut single = |from: char, to: Glyph| {
            self.gsub
                .replace("special character", [(text.glyph(Role::Plain, from), [to])])
        };
        let open = single('"', text.quote_open);
        let close = single('"', text.quote_close);
        let hole_end = single('}', text.hole_end);
        let named_hole_end = single('}', text.named_hole_end);
        let wide_hole_end = single('}', text.wide_hole_end);
        let bad_hole_end = single('}', text.bad_hole_end);
        let new_line = single('n', text.new_line);
        let comment_end = single('/', text.block_comment_end);

        let hole = text.all(Role::Hole);
        let hole_start: Set = text.glyph(Role::Hole, '{').into();
        let [colon, question] = [':', '?'].map(|character| Set::from(text.glyph(Role::Hole, character)));
        let word = text.word(Role::Hole);
        let string = set![
            text.quote_open,
            text.all(Role::Text),
            text.hole_end,
            text.named_hole_end,
            text.wide_hole_end,
            text.bad_hole_end,
            text.new_line
        ];
        let escape = |character| Set::from(text.glyph(Role::Escape, character));
        let line_comment = text.all(Role::LineComment);
        let star: Set = text.glyph(Role::BlockComment, '*').into();

        let mut rules = vec![
            rule![one('/')].back([star]).run(0, comment_end),
            rule![any]
                .back([text.all(Role::BlockComment)])
                .run(0, to(Role::BlockComment)),
            rule![any].back([line_comment]).run(0, to(Role::LineComment)),
            rule![one('n')].back([escape('\\')]).run(0, new_line),
            rule![any]
                .back([set![escape('\\'), escape('{'), escape('}')]])
                .run(0, to(Role::Text)),
            rule![one('}')]
                .back([question.clone(), colon.clone(), hole_start.clone()])
                .run(0, hole_end),
            rule![one('}')].back([word.clone()]).run(0, named_hole_end),
            rule![one('}')]
                .back([question, colon, word.clone()])
                .run(0, named_hole_end),
            rule![one('}')].back([hole.clone()]).run(0, bad_hole_end),
            rule![any].back([hole]).run(0, to(Role::Hole)),
            rule![one('"')].back([string.clone()]).run(0, close),
            rule![one('\\')].back([string.clone()]).run(0, to(Role::Escape)),
            rule![one('{')]
                .back([string.clone()])
                .ahead([one('{')])
                .run(0, to(Role::Escape)),
            rule![one('{')].back([string.clone()]).run(0, to(Role::Hole)),
            rule![one('}')].back([string.clone()]).run(0, to(Role::Escape)),
            rule![any].back([string]).run(0, to(Role::Text)),
            rule![one('"')].run(0, open),
            rule![one('/')].ahead([one('/')]).run(0, to(Role::LineComment)),
            rule![one('/')].ahead([one('*')]).run(0, to(Role::BlockComment)),
        ];
        let widths = self.widths().into_iter().map(|width| {
            let end = set![hole_start, word];
            rule![one('}')]
                .back(width.before.into_iter().chain([end]))
                .run(0, wide_hole_end)
        });
        // most characters are next to others of the same kind, and nothing that is looked for below starts there
        let after_plain = any.minus(&set![one('"'), one('/')]);
        let after_text = any.minus(&set![one('"'), one('\\'), one('{'), one('}')]);
        let code = [8, 4, 2, 1].map(|count| {
            Rule::new(std::iter::repeat_n(after_plain.clone(), count))
                .back([any.clone()])
                .consume()
        });
        let quick = code
            .into_iter()
            .chain([rule![after_text].back([text.all(Role::Text)]).run(0, to(Role::Text))]);
        let first = quick
            .chain(widths)
            .chain([rule![one('}')].back([hole_start.clone()]).run(0, hole_end)]);
        rules.splice(0..0, first);
        self.pass("roles", None, rules);
    }

    /// Every way to say how wide a hole is, with what comes before its end, from the end.
    fn widths(&self) -> Vec<Width> {
        let text = self.text;
        let one = |character| Set::from(text.glyph(Role::Hole, character));
        let digits = text.digits(Role::Hole);
        let above_zero = digits.minus(&one('0'));
        let mut widths = Vec::new();
        for flag in [Some('<'), Some('>'), Some('0'), None] {
            for count in 1..=2 {
                let digits = std::iter::repeat_n(digits.clone(), count - 1).chain([above_zero.clone()]);
                let before = digits.chain(flag.map(one)).chain([one(':')]).collect();
                widths.push(Width { flag, before });
            }
        }
        widths
    }

    /// Makes the line shorter, because every pass goes over all of it. How much fuel there is was decided before this.
    ///
    /// All matches are as long as a block, so blocks start at a multiple of that, which [`crate::output`] counts on.
    fn fold_fuel(&mut self, bases: Set) {
        let text = self.text;
        let widen = self.gsub.replace("widen fuel", [(text.fuel, [text.fuel_block])]);
        let delete = self.gsub.replace("delete fuel", [(text.fuel, [])]);
        let row = |glyphs: Set| Rule::new(std::iter::repeat_n(glyphs, FUEL_BLOCK));
        let fold = (1..FUEL_BLOCK)
            .rev()
            .fold(row(text.fuel.into()), |rule, position| rule.run(position, delete));

        // there is no whole block in what is left at the end, and trying to find one at each place is slow
        let rest = [32, 16, 8, 4, 2, 1].map(|count| Rule::new(std::iter::repeat_n(bases.clone(), count)).consume());
        let rules = [fold.run(0, widen), row(bases.clone()).consume()];
        self.pass("fold fuel", None, rules.into_iter().chain(rest).collect());
    }

    /// Puts glyphs where the program starts and ends. What comes after that is fuel.
    fn edges(&mut self) {
        let text = self.text;
        let space = text.glyph(Role::Plain, ' ');
        let bases: Set = Set::from(0..=text.fuel);
        let past = set![text.fuel, text.all(Role::LineComment)];
        let spaces = self.gsub.backwards(
            "fuel",
            None,
            vec![
                (Some(bases.minus(&past)), BTreeMap::from([(space, space)])),
                (None, BTreeMap::from([(space, text.fuel)])),
            ],
        );
        self.gsub.pass(spaces);
        self.fold_fuel(set![bases, text.fuel_block]);

        let program = bases.minus(&set![past, space]);
        let more = bases.minus(&past);
        let known = self.lexer.known;
        let after = [self.lexer.entry, self.lexer.end, known.start, known.count.at(0)];
        let end: Vec<_> = program
            .iter()
            .map(|glyph| (glyph, [&[glyph], after.as_slice()].concat()))
            .collect();
        let end = self.gsub.replace("end", end);
        self.pass(
            "find end",
            None,
            [16, 4, 1]
                .map(|count| {
                    let row = std::iter::repeat_n(more.clone(), count);
                    Rule::new(row).ahead([more.clone()]).consume()
                })
                .into_iter()
                .chain([rule![program].run(0, end)])
                .collect(),
        );

        let before = [self.lexer.out_of_fuel];
        let first = set![program, space];
        let start: Vec<_> = first
            .iter()
            .map(|glyph| (glyph, [before.as_slice(), &[glyph]].concat()))
            .collect();
        let start = self.gsub.replace("start", start);
        let anything = Set::from(0..=self.lexer.end);
        self.pass(
            "find start",
            None,
            [16, 4, 1]
                .map(|count| {
                    let row = std::iter::repeat_n(anything.clone(), count);
                    Rule::new(row).back([anything.clone()]).consume()
                })
                .into_iter()
                .chain([rule![first].run(0, start)])
                .collect(),
        );
    }

    fn words(&mut self) {
        let text = self.text;
        let inside = set![text.word(Role::Plain)];
        let outside = self.anything_but(&inside);
        let (yes, no) = (self.cells.out.special(TRUE), self.cells.out.special(FALSE));
        let gap = self.lexer.gap;
        let [low, middle, upper] = self.cells.out.groups;
        let constant = |name, top: usize, rest: [usize; 3]| {
            let top = self.cells.out.top.at(top);
            let rest = [upper.at(rest[0]), gap, middle.at(rest[1]), gap, low.at(rest[2])];
            (name, Role::Kind, [&[top, gap], rest.as_slice()].concat())
        };
        let mut words: Vec<(&str, Role, Vec<Glyph>)> = vec![
            constant("i32::MAX", TOP_ZERO + 2, [147, 483, 647]),
            constant("i32::MIN", TOP_ZERO - 3, [852, 516, 352]),
        ];
        words.extend(
            WORDS
                .iter()
                .map(|(word, role, token)| (*word, *role, vec![self.lexer.raw(*token)])),
        );
        words.push(("true", Role::Number, vec![yes]));
        words.push(("false", Role::Number, vec![no]));
        words.push(("vec!", Role::Call, vec![self.lexer.raw(Token::Vector)]));
        let [open, close] = [Token::OpenBracket, Token::CloseBracket].map(|token| self.lexer.raw(token));
        let empty = [open, self.lexer.gap, close];
        words.push(("Vec::new()", Role::Kind, empty.into()));
        words.push(("Vec", Role::Kind, vec![self.lexer.raw(Token::Kind)]));

        let dot = self.plain('.');
        let words = words
            .into_iter()
            .map(|(word, role, tokens)| (word, role, tokens, outside.minus(&dot)));
        let methods = METHODS.map(|(word, token)| (word, Role::Call, vec![self.lexer.raw(token)], dot.clone()));
        let mut rules = Vec::new();
        for (word, role, tokens, before) in words.chain(methods) {
            let letters: Vec<char> = word.chars().collect();
            let last = letters[letters.len() - 1];
            let finish = self.insert_after(word, text.glyph(Role::Plain, last), text.glyph(role, last), &tokens);
            let rule = Rule::new(letters.iter().map(|&letter| self.plain(letter))).back([before]);
            let rule = if is_word(last) {
                rule.ahead([outside.clone()])
            } else {
                rule
            };
            let rule = rule.run(letters.len() - 1, finish);
            let colour = text.change(role);
            rules.push((0..letters.len() - 1).fold(rule, |rule, position| rule.run(position, colour)));
        }
        self.pass("words", None, rules);
    }

    fn numbers(&mut self) {
        let text = self.text;
        // numbers in the text use glyphs that are for output, so that they are not mistaken for ones that already moved
        let out = self.cells.out;
        let digits = text.digits(Role::Plain);
        let letters = text.word(Role::Plain).minus(&digits);
        let inside = set![text.word(Role::Plain), text.word(Role::Number), text.word(Role::Kind)];
        let outside = self.anything_but(&inside);
        let number = text.word(Role::Number);
        let suffix = text.word(Role::Kind);
        let rules = vec![
            rule![digits]
                .back([set![outside, number]])
                .run(0, text.change(Role::Number)),
            rule![self.plain('_')]
                .back([number.clone()])
                .run(0, text.change(Role::Number)),
            rule![letters].back([number.clone()]).run(0, text.change(Role::Kind)),
            rule![digits].back([suffix]).run(0, text.change(Role::Kind)),
        ];
        self.pass("number characters", None, rules);

        let digits = text.digits(Role::Number);
        let digit = |value: usize| {
            let character = char::from_digit(value as u32, 10).expect("one digit");
            text.glyph(Role::Number, character)
        };
        let underscore: Set = text.glyph(Role::Number, '_').into();
        // the digit in a place of the number, with or without underscores between groups
        let gap: Set = self.lexer.gap.into();
        let mut place = |place: usize, cells: usize, cell: usize| {
            let mut rules = Vec::new();
            for has_underscores in [false, true] {
                if place == 0 && has_underscores {
                    continue;
                }
                for value in 1..10 {
                    let mut before = Vec::new();
                    for index in 1..=place {
                        if index % 3 == 0 && has_underscores {
                            before.push(underscore.clone());
                        }
                        before.push(if index == place {
                            digit(value).into()
                        } else {
                            digits.clone()
                        });
                    }
                    let first = if place == 0 {
                        digit(value).into()
                    } else {
                        digits.clone()
                    };
                    let row = std::iter::once(first).chain((0..cells).map(|_| set![out.all(), gap]));
                    let add = match place {
                        9 => self.gsub.replace(
                            "top digit",
                            [(out.top.at(TOP_ZERO), [out.top.at(TOP_ZERO + value.min(7))])],
                        ),
                        _ => self.cells.add[value * 10usize.pow(place as u32 % 3)],
                    };
                    rules.push(Rule::new(row).back(before).run(cell, add));
                }
                if place < 3 {
                    break;
                }
            }
            self.gsub.rules(format!("digit {place}"), None, rules)
        };
        let short: Vec<Lookup> = (0..3).map(|index| place(index, 1, 1)).collect();
        let long: Vec<Lookup> = (0..10).map(|index| place(index, 7, 7 - index / 3 * 2)).collect();

        let space_for = |gsub: &mut Gsub, cells: &[Glyph]| {
            let entries: Vec<_> = digits.iter().map(|digit| (digit, [&[digit], cells].concat())).collect();
            gsub.replace("space for number", entries)
        };
        let short_space = space_for(self.gsub, &[out.small.at(0)]);
        let [top, upper, middle, low] = out.wide_zero();
        let gap = self.lexer.gap;
        let long_space = space_for(self.gsub, &[top, gap, upper, gap, middle, gap, low]);
        let wrong = space_for(self.gsub, &[self.lexer.raw(Token::Wrong)]);
        let more = set![digits, underscore];
        let rules = vec![
            rule![digits].ahead([self.plain('.'), digits.clone()]).run(0, wrong),
            rule![digits].ahead([more.clone()]),
            rule![digits].back(vec![more.clone(); 13]).run(0, wrong),
            rule![digits].back(vec![digits.clone(); 10]).run(0, wrong),
            rule![digits].back(vec![more; 3]).run(0, long_space).run_all(0, long),
            rule![digits].run(0, short_space).run_all(0, short),
        ];
        self.pass("numbers", None, rules);

        let wrong = self.lexer.raw(Token::Wrong);
        let wrong = self
            .gsub
            .replace("literal too big", out.top.iter().map(|top| (top, [wrong])));
        let [low, middle, upper] = out.groups;
        let two = out.top.at(TOP_ZERO + 2);
        let rules = vec![
            rule![out.top.range(TOP_ZERO + 3..TOP_ZERO + 8)].run(0, wrong),
            rule![two, upper.range(148..1000)].run(0, wrong),
            rule![two, upper.at(147), middle.range(484..1000)].run(0, wrong),
            rule![two, upper.at(147), middle.at(483), low.range(648..1000)].run(0, wrong),
        ];
        self.pass("literals too big", Some(out.all()), rules);
    }

    /// Works out a hash for every name that is left.
    fn names(&mut self) {
        let text = self.text;
        let word = set![text.word(Role::Plain), text.word(Role::Hole)];
        let Lexer { hash, check, gap, .. } = self.lexer;
        let space: Vec<_> = word
            .iter()
            .map(|letter| (letter, [letter, hash.at(0), gap, check.at(0), gap, gap]))
            .collect();
        let space = self.gsub.replace("space for hash", space);
        let wrap = self.gsub.shift(
            "wrap hash",
            vec![(set![hash.range(1000..2000), check.range(1000..2000)], -1000)],
        );
        let letters: Vec<char> = text.list().iter().copied().filter(|&letter| is_word(letter)).collect();
        let places: Vec<Lookup> = (0..NAME_LETTERS)
            .map(|place| {
                let rules = letters
                    .iter()
                    .map(|&letter| {
                        let this = set![text.glyph(Role::Plain, letter), text.glyph(Role::Hole, letter)];
                        let [first, second] = letter_hash(letter, place);
                        rule![this, hash, check]
                            .run(1, self.cells.add[first])
                            .run(1, wrap)
                            .run(2, self.cells.add[second])
                            .run(2, wrap)
                    })
                    .collect();
                // from the letter itself, which picks the rule. The next hashes are always the ones of its name
                self.gsub
                    .rules(format!("letter {place}"), Some(set![hash, check]), rules)
            })
            .collect();
        let short = |role| self.text.some(role, |letter| LETTERS.contains(letter));
        let short = set![short(Role::Plain), short(Role::Hole)];
        let letter = LETTERS.chars().flat_map(|letter| {
            let token = self.lexer.cargo.letter(letter);
            [Role::Plain, Role::Hole].map(|role| (text.glyph(role, letter), [text.glyph(role, letter), token, gap]))
        });
        let letter = self.gsub.replace("short name", letter);
        // trying more letters than a name has takes longer than everything else about it
        // a width is not a name
        let digit = text.digits(Role::Hole);
        let before_width = text.some(Role::Hole, |character| ":<>".contains(character));
        let mut rules: Vec<Rule> = (1..=3)
            .rev()
            .map(|count| {
                Rule::new(vec![digit.clone(); count])
                    .back([before_width.clone()])
                    .consume()
            })
            .collect();
        rules.push(rule![word].ahead(vec![word.clone(); NAME_LETTERS]));
        for letters in (1..=NAME_LETTERS).rev() {
            if letters == 1 {
                rules.push(rule![short].run(0, letter));
            }
            let rule = Rule::new(vec![word.clone(); letters]).run(letters - 1, space);
            let each = places[..letters].iter().enumerate();
            rules.push(each.fold(rule, |rule, (place, &lookup)| rule.run(letters - 1 - place, lookup)));
        }
        self.pass("names", None, rules);
    }

    fn symbols(&mut self) {
        let mut rules = Vec::new();
        for (symbol, token) in SYMBOLS {
            let characters: Vec<char> = symbol.chars().collect();
            let last = characters.len() - 1;
            let glyph = self.text.glyph(Role::Plain, characters[last]);
            let token = self.lexer.raw(token);
            let insert = self.insert_after(symbol, glyph, glyph, &[token]);
            let rule = Rule::new(characters.iter().map(|&character| self.plain(character)));
            rules.push(rule.run(last, insert).consume());
        }
        // characters that no part of the language uses
        let known = |character: char| {
            is_word(character) || character == ' ' || SYMBOLS.iter().any(|(symbol, _)| symbol.contains(character))
        };
        let strange = self.text.some(Role::Plain, |character| !known(character));
        let wrong = self.lexer.raw(Token::Wrong);
        let insert: Vec<_> = strange.iter().map(|glyph| (glyph, [glyph, wrong])).collect();
        let insert = self.gsub.replace("strange character", insert);
        rules.push(rule![strange].run(0, insert));
        self.pass("symbols", None, rules);
    }

    fn strings(&mut self) {
        let text = self.text;
        let lexer = &self.lexer;
        let entries = [
            (text.quote_open, Token::StringStart),
            (text.quote_close, Token::StringEnd),
            (text.hole_end, Token::Hole),
            (text.named_hole_end, Token::PrintNamed),
            (text.bad_hole_end, Token::Wrong),
            (text.new_line, Token::LineBreak),
        ];
        let entries: Vec<_> = entries
            .iter()
            .map(|&(glyph, token)| (glyph, [glyph, lexer.raw(token), lexer.gap]))
            .collect();
        let marks = self.gsub.replace("string marks", entries);
        self.holes(marks);

        // escapes do not print, but the character after them does
        let inside = text.all(Role::Text);
        let first = self.lexer.pieces.at(0);
        let space: Vec<_> = inside.iter().map(|glyph| (glyph, [first, glyph])).collect();
        let space = self.gsub.replace("start of piece", space);
        // Safari gives everything that comes from a space the width of one, so this comes from what is before it
        let gap = self.lexer.gap;
        let before_space = self.gsub.replace("start of piece with a space", [(gap, [gap, first])]);
        let escape = text.all(Role::Escape);
        let rules = vec![
            rule![inside].back([inside.clone()]),
            rule![inside].back([escape, inside.clone()]),
            rule![gap, text.glyph(Role::Text, ' ')].run(0, before_space).consume(),
            rule![inside].run(0, space),
        ];
        self.pass("pieces", None, rules);

        let pieces = self.lexer.pieces;
        let too_long = self.lexer.raw(Token::TooLong);
        let refuse = self.gsub.replace("piece is too long", [(first, [too_long, first])]);
        let characters = set![inside, text.all(Role::Escape)];
        let row = std::iter::once(first.into()).chain(std::iter::repeat_n(characters, LONGEST + 1));
        self.pass("long pieces", None, vec![Rule::new(row).run(0, refuse)]);

        let refuse = self.gsub.replace("too many pieces", [(first, [too_long])]);
        let numbers: Vec<Lookup> = (1..STRINGS)
            .map(|number| self.gsub.replace("piece number", [(pieces.at(0), [pieces.at(number)])]))
            .collect();
        // forwards, so that the number that is known already picks the rule
        let count_on = self.gsub.declare("number pieces");
        let rules = (1..STRINGS).map(|number| {
            rule![pieces.at(number - 1), first]
                .run(1, numbers[number - 1])
                .run(1, count_on)
        });
        let last = rule![pieces.at(STRINGS - 1), first].run(1, refuse);
        self.gsub
            .define(count_on, Some(pieces.into()), rules.chain([last]).collect());
        self.gsub.pass(count_on);
    }

    /// Holes that say how wide they are, or that show strings in quotes.
    /// The others only get their token.
    fn holes(&mut self, token: Lookup) {
        let text = self.text;
        let gap = self.lexer.gap;
        let question = Set::from(text.glyph(Role::Hole, '?'));
        let start = Set::from(text.glyph(Role::Hole, '{'));
        // names already have tokens after them, so holes with one are the ones that are left
        let ends = [
            (text.hole_end, Token::Hole, Some(start)),
            (text.named_hole_end, Token::PrintNamed, None),
        ];
        let [ones, tens] = [0, 1].map(|place| self.width_digit(place));

        let mut rules = Vec::new();
        for (end, hole, start) in ends {
            let quoted = [Token::QuoteBefore, hole, Token::QuoteAfter].map(|token| [self.lexer.raw(token), gap]);
            let quoted = self.insert_after("hole with quotes", end, end, quoted.as_flattened());
            rules.push(rule![end].back([question.clone()]).run(0, quoted));

            for Width { flag, before } in self.widths() {
                let (first, last) = match flag {
                    Some('<') => (None, Some(Token::PadRight)),
                    Some('0') => (Some(Token::PadZeros), None),
                    Some(_) => (Some(Token::PadLeft), None),
                    // text starts at the left, and numbers end at the right
                    None => (Some(Token::PadNumber), Some(Token::PadText)),
                };
                let pad = |token| [self.lexer.raw(token), gap, self.cells.out.small.at(0), gap];
                let row = first.into_iter().flat_map(pad).chain([self.lexer.raw(hole), gap]);
                let row: Vec<Glyph> = row.chain(last.into_iter().flat_map(pad)).collect();
                let insert = self.insert_after("hole with a width", text.wide_hole_end, text.wide_hole_end, &row);
                let has_tens = before.len() > 2 + usize::from(flag.is_some());
                let before = before.into_iter().chain(start.clone());
                rules.push(
                    rule![text.wide_hole_end]
                        .back(before)
                        .run(0, insert)
                        .run(0, ones)
                        .run_all(0, has_tens.then_some(tens)),
                );
            }
        }
        let others = [
            text.quote_open,
            text.quote_close,
            text.hole_end,
            text.named_hole_end,
            text.bad_hole_end,
            text.new_line,
        ];
        rules.push(rule![others.into_iter().collect::<Set>()].run(0, token));
        self.pass("holes", None, rules);
    }

    /// Adds a digit of a width to the numbers after the end of its hole. There is one on each side of the hole, or both.
    fn width_digit(&mut self, place: usize) -> Lookup {
        let (text, gap) = (self.text, Set::from(self.lexer.gap));
        let small = Set::from(self.cells.out.small);
        let token = Set::from(self.lexer.raw);
        let digits = text.digits(Role::Hole);
        let end = Set::from(text.wide_hole_end);
        let before = [end, token.clone(), gap.clone(), small.clone()];
        let after = [gap.clone(), token.clone(), gap.clone(), small];
        let both = [before.as_slice(), &[gap.clone(), token], &after].concat();
        let after = [&before[..2], &after].concat();
        let layouts = [(both, vec![3, 9]), (before.to_vec(), vec![3]), (after, vec![5])];

        let mut rules = Vec::new();
        for (row, places) in layouts {
            for value in 1..10 {
                let digit = text.glyph(Role::Hole, char::from_digit(value, 10).expect("one digit"));
                let before = std::iter::repeat_n(digits.clone(), place).chain([digit.into()]);
                let add = self.cells.add[value as usize * 10_usize.pow(place as u32)];
                let rule = Rule::new(row.iter().cloned()).back(before);
                rules.push(places.iter().fold(rule, |rule, &position| rule.run(position, add)));
            }
        }
        self.gsub.rules(format!("digit {place} of width"), None, rules)
    }

    /// Strings that are the same have to be equal, so each one that is a value finds the first one like it.
    fn same_strings(&mut self) {
        let Lexer {
            pieces,
            same,
            valued,
            hash,
            check,
            known,
            ..
        } = self.lexer;
        let raw = |token| Set::from(self.lexer.raw(token));
        let delete = self.cells.delete;

        // the hashes go before the end of the string, with a place for the number of another one, and its own number
        let to_valued = self
            .gsub
            .shift("string is a value", vec![(pieces.into(), pieces.distance_to(valued))]);
        let string_end = self.lexer.raw(Token::StringEnd);
        let mut rules = vec![
            rule![raw(Token::StringStart)]
                .back([raw(Token::OpenParen), set![raw(Token::PrintLine), raw(Token::Print)]]),
        ];
        let parts = [
            hash.at(0),
            check.at(0),
            known.name.at(0),
            same.at(0),
            self.lexer.gap,
            string_end,
        ];
        let space = self.gsub.replace("space for hash of string", [(string_end, parts)]);
        let number = valued.iter().enumerate();
        let number = number.map(|(number, string)| rule![string, same.at(0)].run(1, self.cells.add[number]));
        let number = number.collect();
        let number = self
            .gsub
            .rules("own number of string", Some(set![valued, same]), number);
        rules.push(
            rule![raw(Token::StringStart), pieces, string_end]
                .run(2, space)
                .run(1, to_valued)
                .run(1, number),
        );
        let visible = self.not_text();
        self.pass("strings that are values", Some(visible), rules);

        let add_character = self.hash_character();
        let settle = vec![
            (hash.range(0..1000), hash.distance_to(known.hash)),
            (check.range(0..1000), check.distance_to(known.check)),
        ];
        let settle = self.gsub.shift("settle hash", settle);
        let settle = vec![rule![valued, hash, check].run(2, settle).run(1, settle)];
        let settle = self.gsub.rules("settle hashes", Some(set![hash, check]), settle);
        let to_piece = self
            .gsub
            .shift("string has a hash", vec![(valued.into(), valued.distance_to(pieces))]);
        let inside = set![self.text.all(Role::Text), self.text.all(Role::Escape)];
        let rules = (1..=LONGEST).rev().map(|length| {
            let row = std::iter::once(valued.into()).chain(std::iter::repeat_n(inside.clone(), length));
            let rule = (1..=length).fold(Rule::new(row), |rule, position| rule.run(position, add_character));
            rule.run(0, settle).run(0, to_piece)
        });
        let rules = rules.collect();
        self.pass("hashes of strings", None, rules);

        // each one gives its number to the next one that is the same, and that goes on
        let [find, compare] = self.finders();
        let unsettle = vec![
            (known.hash.into(), known.hash.distance_to(hash)),
            (known.check.into(), known.check.distance_to(check)),
        ];
        let unsettle = self.gsub.shift("look for hash", unsettle);
        let hide = vec![(known.candidate.into(), known.candidate.distance_to(known.check))];
        let hide = self.gsub.shift("hide candidate", hide);
        let clear = vec![
            rule![same, known.candidate, known.candidate].run(1, hide).run(2, hide),
            rule![same, known.candidate].run(1, hide),
        ];
        let clear = self
            .gsub
            .rules("clear candidates", Some(set![known.candidate, known.count]), clear);
        let to_same = self
            .gsub
            .replace("number of string", [(known.found.at(0), [same.at(0)])]);
        let give = same
            .iter()
            .enumerate()
            .map(|(number, glyph)| rule![glyph, known.found].run(1, to_same).run(1, self.cells.add[number]));
        let give = give.collect();
        let give = self
            .gsub
            .rules("give number", Some(set![known.found, known.count]), give);
        let row = |other: Set| rule![known.hash, known.check, other, same];
        let search = |rule: Rule, number: usize| {
            rule.run(0, unsettle)
                .run(1, unsettle)
                .run(0, find)
                .run(1, compare)
                .run(number, clear)
                .run(number, give)
        };
        let end = |rule: Rule| rule.run(1, delete).run(0, delete);
        let rules = vec![
            end(search(row(known.name.into()), 3).run(3, delete).run(2, delete)),
            end(search(row(same.into()), 2).run(3, delete)),
        ];
        self.pass("same strings", None, rules);
    }

    /// Works a character of a string into the hashes after it.
    fn hash_character(&mut self) -> Lookup {
        let Lexer { hash, check, .. } = self.lexer;
        let [scale_hash, scale_check] = [(hash, 389), (check, 571)].map(|(family, factor)| {
            let scaled = (0..1000).map(|value| (family.at(value), [family.at(value * factor % 1000)]));
            self.gsub.replace("scale hash", scaled.collect::<Vec<_>>())
        });
        let wrap = vec![(set![hash.range(1000..2000), check.range(1000..2000)], -1000)];
        let wrap = self.gsub.shift("wrap hash", wrap);

        let characters = self.text.family(Role::Text);
        let rules = characters.iter().enumerate().map(|(index, character)| {
            let value = index + 1;
            rule![character, hash, check]
                .run(1, scale_hash)
                .run(1, self.cells.add[value])
                .run(1, wrap)
                .run(2, scale_check)
                .run(2, self.cells.add[value * 7 % 1000])
                .run(2, wrap)
        });
        let rules = rules.collect();
        self.gsub.rules("hash character", Some(set![hash, check]), rules)
    }

    /// Takes away types, which nothing needs.
    fn kinds(&mut self) {
        let lexer = &self.lexer;
        let one = |token| Set::from(lexer.raw(token));
        let kind = one(Token::Kind);
        let out = self.cells.out;
        let kinds: Vec<Vec<Set>> = vec![
            vec![kind.clone(), one(Token::Lt), kind.clone(), one(Token::Gt)],
            vec![kind.clone()],
            vec![one(Token::OpenBracket), kind.clone(), one(Token::CloseBracket)],
            vec![
                one(Token::OpenBracket),
                kind.clone(),
                one(Token::Semicolon),
                out.small.into(),
                one(Token::CloseBracket),
            ],
        ];
        let references = [
            vec![],
            vec![one(Token::Ampersand)],
            vec![one(Token::Ampersand), one(Token::Mut)],
        ];
        let mut rules = Vec::new();
        for start in [Token::Colon, Token::Arrow, Token::As] {
            for reference in &references {
                for kind in &kinds {
                    let row = [vec![one(start)], reference.clone(), kind.clone()].concat();
                    let positions = 0..row.len();
                    let delete = self.cells.delete;
                    rules.push(
                        positions
                            .rev()
                            .fold(Rule::new(row), |rule, position| rule.run(position, delete)),
                    );
                }
            }
        }
        // `sum::<i32>`
        let kind_of_sum = rule![one(Token::Sum), one(Token::Path), one(Token::Lt), kind, one(Token::Gt)];
        rules.push(
            (1..5)
                .rev()
                .fold(kind_of_sum, |rule, position| rule.run(position, self.cells.delete)),
        );

        let ignored = self.lexer.cargo.letter('_');
        let otherwise = self
            .gsub
            .replace("any pattern", [(ignored, [self.lexer.raw(Token::Otherwise)])]);
        let after = [Token::FatArrow, Token::If].map(|token| self.lexer.raw(token));
        rules.push(rule![ignored].ahead([Set::from_iter(after)]).run(0, otherwise));
        self.pass("types", Some(self.not_text()), rules);
    }

    /// Everything that means something and is still in the text.
    fn not_text(&self) -> Set {
        let lexer = &self.lexer;
        set![
            lexer.cargo.in_text(),
            self.cells.out.all(),
            lexer.hash,
            lexer.check,
            lexer.pieces,
            lexer.same,
            lexer.end
        ]
    }

    fn pack(&mut self) {
        let visible = self.not_text();
        self.lexer
            .cargo
            .load(self.gsub, self.cells, self.lexer.pieces, &visible);
    }

    // ---- moving -----------------------------------------------------------------------------------------------------

    /// Copies every token to right before the end, in order.
    fn gather(&mut self) {
        let end: Set = self.lexer.end.into();
        let to_end = Some(end.clone());
        let Lexer {
            pieces,
            piece_tokens,
            same,
            same_tokens,
            end: end_glyph,
            ..
        } = self.lexer;
        let delete = self.cells.delete;
        let (var, out) = (self.cells.var, self.cells.out);

        // a trip for each one, with a rule for each value
        let mut haul = |name: &str, from: Family, zero: Glyph, count: usize| {
            let space = self.gsub.replace("space for token", [(end_glyph, [zero, end_glyph])]);
            let rules = (0..count).map(|value| {
                let rule = rule![from.at(value), end].run(1, space);
                if value > 0 {
                    rule.run(1, self.cells.add[value])
                } else {
                    rule
                }
            });
            (
                from.range(0..count),
                self.gsub.rules(name, to_end.clone(), rules.collect()),
            )
        };
        let mut copies = vec![
            haul("haul piece", pieces, piece_tokens.at(0), pieces.len()),
            haul("haul same string", same, same_tokens.at(0), same.len()),
            haul("haul number", out.small, var.small.at(0), 1000),
        ];

        let sum = self.cells.sum;
        let space = self
            .gsub
            .replace("space for number", [(end_glyph, [sum.at(0), end_glyph])]);
        let add = self.cells.add_to_next(self.gsub, "copy number", sum, Amount::Value);
        for (from, to) in out.groups.into_iter().zip(var.groups) {
            let to_token = self
                .gsub
                .shift("number to token", vec![(sum.range(0..1000), sum.distance_to(to))]);
            let from = from.range(0..1000);
            let rule = rule![from, end].run(1, space).run(0, add).run(1, to_token);
            copies.push((from, self.gsub.rules("copy number token", to_end.clone(), vec![rule])));
        }
        let mut others = Vec::new();
        let specials = [TRUE, FALSE].map(|value| (out.special(value), var.special(value)));
        for (from, to) in out.top.iter().zip(var.top.iter()).chain(specials) {
            let insert = self.gsub.replace("copy of token", [(end_glyph, [to, end_glyph])]);
            others.push(rule![from, end].run(1, insert));
        }
        let copied = set![out.top, out.special(TRUE), out.special(FALSE)];
        copies.push((copied, self.gsub.rules("copy other token", to_end.clone(), others)));

        let too_many = self.lexer.token(Token::TooManyNames);
        let count = self.lexer.known.count;
        let cargo = self.lexer.cargo;
        let mut rules = cargo.haul(self.gsub, self.cells, pieces, end_glyph, count, too_many);
        for (from, copy) in copies {
            let rule = rule![from].run(0, copy);
            // the start of a piece also has to be found later
            rules.push(if from == Set::from(pieces) {
                rule
            } else {
                rule.run(0, delete)
            });
        }

        let resolve = self.resolve();
        let (hash, check) = (self.lexer.hash, self.lexer.check);
        let start = self.lexer.known.start;
        for (family, then) in [(hash, None), (check, Some(resolve))] {
            let space = self
                .gsub
                .replace("space for hash", [(end_glyph, [end_glyph, family.at(0)])]);
            let copies = (0..1000).map(|value| {
                let rule = rule![family.at(value), end, start].run(1, space);
                rule.run(2, self.cells.add[value]).run_all(1, then)
            });
            let copy = self.gsub.rules("haul hash", Some(set![end, start]), copies.collect());
            rules.push(rule![family.range(0..1000)].run(0, copy).run(0, delete));
        }
        self.pass("gather", None, rules);
        cargo.unload(self.gsub, self.cells, self.lexer.names, piece_tokens);

        // nothing needs the letters of names any more, so functions can get their colour
        let text = self.text;
        let distance = text.family(Role::Plain).distance_to(text.family(Role::Call));
        let word = text.word(Role::Plain);
        let coloured = word
            .iter()
            .map(|glyph| (glyph, (i32::from(glyph) + distance) as Glyph))
            .collect();
        let next = set![self.plain('('), text.all(Role::Call)];
        let colour = self.gsub.backwards("colour calls", None, vec![(Some(next), coloured)]);
        self.gsub.pass(colour);
    }

    /// Lookups that look to the right for a hash that is the same, and then for a second one. That gives the name after
    /// those two as found.
    fn finders(&mut self) -> [Lookup; 2] {
        let Lexer { hash, check, known, .. } = self.lexer;
        let show = self.gsub.shift(
            "show candidate",
            vec![(known.check.into(), known.check.distance_to(known.candidate))],
        );
        let show = self
            .gsub
            .rules("candidate", None, vec![rule![known.hash, known.check].run(1, show)]);
        // one lookup for each group, so that it sees next to nothing else
        let groups: Vec<Rule> = (0..GROUPS)
            .map(|group| {
                let members = || (group..1000).step_by(GROUPS);
                let sees: Set = members().map(|value| known.hash.at(value)).collect();
                let rules = members()
                    .flat_map(|value| {
                        let (from, same) = (hash.at(value), known.hash.at(value));
                        [
                            rule![from, same, same].run(1, show).run(2, show),
                            rule![from, same].run(1, show),
                            rule![from, sees, same].run(2, show),
                        ]
                    })
                    .collect();
                let find = self.gsub.rules("find hash", Some(set![sees, known.count]), rules);
                rule![members().map(|value| hash.at(value)).collect::<Set>()].run(0, find)
            })
            .collect();
        let find = self.gsub.rules("find any hash", None, groups);

        let pick = self.gsub.shift(
            "pick name",
            vec![(known.name.into(), known.name.distance_to(known.found))],
        );
        let pick = self.gsub.rules(
            "pick candidate",
            None,
            vec![rule![known.candidate, known.name].run(1, pick)],
        );
        let compare = (0..1000)
            .flat_map(|value| {
                let (from, same) = (check.at(value), known.candidate.at(value));
                [
                    rule![from, same].run(1, pick),
                    rule![from, known.candidate, same].run(2, pick),
                ]
            })
            .collect();
        let compare = self
            .gsub
            .rules("compare second hash", Some(set![known.candidate, known.count]), compare);

        [find, compare]
    }

    /// Finds out which name the hashes after the end are for, and puts it before the end.
    fn resolve(&mut self) -> Lookup {
        let Lexer {
            names,
            end,
            hash,
            check,
            known,
            ..
        } = self.lexer;
        let delete = self.cells.delete;
        let sum = self.cells.sum;
        let add = self.cells.add_to_next(self.gsub, "add hash", sum, Amount::Value);
        let hide = self.gsub.shift(
            "hide candidate",
            vec![(known.candidate.into(), known.candidate.distance_to(known.check))],
        );

        let [find, compare] = self.finders();

        // a name that is not in the table yet
        let [fresh_hash, fresh_check] = known.fresh;
        let grow = (0..NAMES).map(|name| {
            (
                known.count.at(name),
                vec![fresh_hash, fresh_check, known.found.at(name), known.count.at(name + 1)],
            )
        });
        let grow = self.gsub.replace("new name", grow);
        let mut fill = |from: Family, fresh: Glyph, to: Family| {
            let start = self.gsub.replace("start of hash", [(fresh, [sum.at(0)])]);
            let to_known = self
                .gsub
                .shift("sum to known", vec![(sum.range(0..1000), sum.distance_to(to))]);
            let [to_digit, _] = self.cells.as_digit(self.gsub, from);
            let rule = rule![from, fresh]
                .run(1, start)
                .run(0, to_digit)
                .run(0, add)
                .run(1, to_known);
            self.gsub
                .rules("remember hash", Some(set![fresh, known.count]), vec![rule])
        };
        let fill_hash = fill(hash, fresh_hash, known.hash);
        let fill_check = fill(check, fresh_check, known.check);
        let new = rule![end, known.count.range(0..NAMES)].run(1, grow);
        let found = rule![end, known.found];
        let new = self
            .gsub
            .rules("unless found", Some(set![known.found, known.count]), vec![found, new]);

        let forget = self.gsub.shift(
            "forget name",
            vec![(known.found.into(), known.found.distance_to(known.name))],
        );
        let emit = (0..NAMES)
            .map(|name| {
                let insert = self.gsub.replace("name", [(end, [names.at(name), end])]);
                rule![end, known.found.at(name)].run(1, forget).run(0, insert)
            })
            .collect::<Vec<Rule>>();
        // a name that was not found and is not new either
        let wrong = self.gsub.replace(
            "too many names",
            [(end, [self.lexer.tokens.at(Token::TooManyNames as usize), end])],
        );
        let emit = emit
            .into_iter()
            .chain([rule![end, known.count].run(0, wrong)])
            .collect();
        let emit = self.gsub.rules("emit name", Some(set![known.found, known.count]), emit);

        let clear = rule![end, known.candidate, known.candidate].run(1, hide).run(2, hide);
        let clear = self.gsub.rules(
            "clear candidates",
            Some(set![known.candidate, known.count]),
            vec![clear, rule![end, known.candidate].run(1, hide)],
        );
        let rule = rule![end, check, hash]
            .run(2, find)
            .run(1, compare)
            .run(0, clear)
            .run(0, new)
            .run(2, fill_hash)
            .run(1, fill_check)
            .run(2, delete)
            .run(1, delete)
            .run(0, emit);
        self.gsub.rules("resolve", None, vec![rule])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::Bench;

    #[test]
    fn hashes_tell_names_apart() {
        let letters: Vec<char> = ('0'..='z').filter(|&letter| is_word(letter)).collect();
        let hash = |name: &str| {
            let mut sums = [0; 2];
            for (place, letter) in name.chars().rev().take(NAME_LETTERS).enumerate() {
                let [first, second] = letter_hash(letter, place);
                sums = [(sums[0] + first) % 1000, (sums[1] + second) % 1000];
            }
            sums
        };

        let mut names: Vec<String> = letters.iter().map(char::to_string).collect();
        for first in &letters {
            names.extend(letters.iter().map(|second| format!("{first}{second}")));
        }
        for word in "answer area array average base best big bits carry cell char collatz column count counter current \
            data depth diff digit digits end even fact factor factorial fib fibonacci fizz flag found gcd half height high \
            index inner is_prime item iter left len length limit line low lower main max median mid min minimum next num \
            number numbers odd offset outer pivot pow power prev previous prime primes product quotient range rem remainder \
            result reverse reversed right root row score size sorted square start step steps sum swap swapped temp term \
            tmp top total tri triangle upper val value values width year"
            .split_whitespace()
        {
            names.push(word.to_owned());
        }

        let mut seen = BTreeMap::new();
        for name in names {
            if let Some(other) = seen.insert(hash(&name), name.clone()) {
                panic!("{name} and {other} have the same hash");
            }
        }
    }

    #[test]
    fn text_becomes_tokens() {
        let mut glyphs = Glyphs::default();
        let mut gsub = Gsub::default();
        glyphs.base("missing");
        let text = Text::new(&mut glyphs, &mut gsub);
        let cells = Cells::new(&mut glyphs, &mut gsub);
        let entry = glyphs.mark("entry");
        let lexer = Lexer::new(&mut glyphs, &mut gsub, &cells, &text, entry);
        cells.finish(&glyphs, &mut gsub, &lexer.addable);
        let characters: Vec<_> = text
            .list()
            .iter()
            .map(|&character| (character, text.glyph(Role::Plain, character)))
            .collect();
        let bench = Bench::with_text(&glyphs, &gsub, &characters);

        let tokens = |program: &str| {
            let (line, operations) = bench.run_text(program);
            println!("{operations} operations for {program}");
            if std::env::var("SHOW").is_ok() {
                println!("{}", bench.show(&line));
                bench.profile();
            }
            let at = |glyph| line.iter().position(|&other| other == glyph);
            let (Some(start), Some(end)) = (at(lexer.entry), at(lexer.end)) else {
                return "nothing".to_owned();
            };
            let shown = line[start + 1..end].iter().map(|&glyph| {
                let name = bench.show(&[glyph]);
                let (kind, index) = name.trim_matches(['[', ']']).rsplit_once('.').expect("a family");
                match kind {
                    "cargo at the end" => {
                        let symbol = SYMBOLS
                            .iter()
                            .find(|(_, token)| *token as usize == index.parse::<usize>().unwrap());
                        let word = WORDS
                            .iter()
                            .find(|(_, _, token)| *token as usize == index.parse::<usize>().unwrap());
                        let marks = [
                            (Token::StringStart, "<"),
                            (Token::StringEnd, ">"),
                            (Token::Hole, "_"),
                            (Token::PrintNamed, "^"),
                            (Token::QuoteBefore, "q"),
                            (Token::QuoteAfter, "q"),
                            (Token::LineBreak, "/n"),
                            (Token::Wrong, "wrong"),
                        ];
                        let mark = marks.iter().find(|(token, _)| lexer.token(*token) == glyph);
                        mark.map(|mark| mark.1)
                            .or(word.map(|word| word.0))
                            .or(symbol.map(|symbol| symbol.0))
                            .unwrap_or("?")
                            .to_owned()
                    }
                    "name" => format!("${index}"),
                    "piece token" => format!("'{index}"),
                    "var small" => index.to_owned(),
                    _ => format!("{kind}:{index}"),
                }
            });
            shown.collect::<Vec<_>>().join(" ")
        };

        assert_eq!(tokens("let x = 5;"), "let $0 = 5 ;");
        assert_eq!(
            tokens("fn main() { let mut total: i32 = 0; for i in 1..=10 { total += i * total1; } }    "),
            "fn main ( ) { let mut $0 = 0 ; for $1 in 1 ..= 10 { $0 += $1 * $2 ; } }"
        );
        assert_eq!(tokens("a b ab ba a ab b ba  // a b"), "$0 $1 $2 $3 $0 $2 $1 $3");
        assert_eq!(
            tokens(r#"println!("a{{b}} {} c{x}\n{y:?}\"", x/* no "x" */)"#),
            "println! ( < '0 _ '1 $0 ^ /n $1 q ^ q '2 > , $0 )"
        );
        assert_eq!(
            tokens("7 42 999 1000 1_234_567 2147483647 2147483648 0u8 true 1.5"),
            "7 42 999 var top:8 var upper:0 var middle:1 var low:0 \
             var top:8 var upper:1 var middle:234 var low:567 \
             var top:10 var upper:147 var middle:483 var low:647 \
             wrong var upper:147 var middle:483 var low:648 0 var small:TRUE wrong . 5"
                .replace("var small:TRUE", &(1000 + TRUE).to_string())
        );
        assert_eq!(
            tokens("fn f(a: &mut [i32], b: &str) -> [i32; 3] { a as usize }"),
            "fn $0 ( $1 , $2 ) { $1 }"
        );
        assert_eq!(tokens("// nothing"), "nothing");
        assert_eq!(tokens(r#""a" "b" "c""#), "< '0 > < '1 > < '2 >");
    }
}
