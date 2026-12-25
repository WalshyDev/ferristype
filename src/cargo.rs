//! Moves tokens out of the text in as few trips as it can.
//!
//! What a trip costs is how far it goes, and not what it takes along. So tokens that are often next to each other first
//! turn into one glyph, which can also take a short name or a small number with it. That moves, and then turns back into
//! the tokens it stands for.

use crate::cells::{Cells, FALSE, STRINGS, TRUE};
use crate::glyphs::{Family, Glyphs};
use crate::lexer::{METHODS, SYMBOLS, Token, WORDS};
use crate::otl::{Gsub, Lookup, Rule};
use crate::set::{Glyph, Set};
use crate::vm::NAMES;
use crate::{rule, set};

/// Names with one of these letters and nothing else do not need a hash.
pub const LETTERS: &str = "abcdefghijklmnopqrstuvwxyz_";
/// Numbers below this can go along with the token before them.
const NUMBERS: usize = 100;
/// The most that a lookup can add to a glyph.
const REACH: usize = 1000;
const TOKENS: usize = Token::Wrong as usize + 1;

/// Tokens that become one. `<"` and `">` are the ends of a string, and `{x}` is what comes after a name in one.
const PACKS: [&str; 150] = [
    "fn main ( ) {",
    r#"println! ( <""#,
    r#"print! ( <""#,
    "println! ( ) ;",
    "println! ( ) ; }",
    r#"{ println! ( <""#,
    r#"{ print! ( <""#,
    r#"; println! ( <""#,
    r#"; print! ( <""#,
    r#"} println! ( <""#,
    "} println! ( ) ;",
    "} println! ( ) ; }",
    r#"} } println! ( <""#,
    r#""> ) ;"#,
    r#""> ) ; }"#,
    r#"{x} "> ) ;"#,
    r#"{x} "> ) ; }"#,
    r#"{x} "> ) ; } }"#,
    r#"{} "> ,"#,
    ") ;",
    ") ; }",
    ") ; } }",
    ") {",
    ") ) ;",
    ") )",
    ") = (",
    ") = ( 0 , 1 ) ;",
    "} else {",
    "} else if",
    r#"} else { println! ( <""#,
    "; }",
    "; } }",
    "; } } }",
    "; } else {",
    "; } else if",
    "; } if",
    "; } for",
    "; } while",
    r#"; } println! ( <""#,
    "; if",
    "; for",
    "; while",
    "; let",
    "; let mut",
    "; break ; }",
    "; break ; } }",
    "; break ; } } if",
    "{ if",
    "{ for",
    "{ while",
    "{ let",
    "{ let mut",
    "{ break ; }",
    "{ continue ; }",
    "{ return",
    "} }",
    "} } }",
    "} for",
    "} if",
    "} while",
    "let mut",
    "let ( mut",
    ", mut",
    "in 0 ..",
    "in 1 ..",
    "in 2 ..",
    "in 0 ..=",
    "in 1 ..=",
    "in 2 ..=",
    "== 0 {",
    "== 1 {",
    "!= 0 {",
    "!= 1 {",
    "> 0 {",
    "> 1 {",
    "< 0 {",
    "< 2 {",
    "== 0 &&",
    "== 0 ||",
    "% 2 == 0 {",
    "% 2 == 1 {",
    "{ return 1 ; }",
    "{ return 0 ; }",
    "+= 1 ;",
    "+= 1 ; }",
    "+= 1 ; } }",
    "-= 1 ;",
    "-= 1 ; }",
    "/= 2 ;",
    "/= 2 ; }",
    "/= 2 ; } else {",
    "*= 2 ;",
    "+ 1",
    "- 1",
    "+ 1 ;",
    "- 1 ;",
    "+ 1 ; }",
    "+ 1 )",
    "- 1 )",
    "- 1 ) }",
    "+ 1 ) ;",
    "+ 1 ) ; }",
    "+ 1 ]",
    "- 1 ]",
    "+ 1 ] {",
    "* 2",
    "/ 2",
    "% 2",
    "= 0 ;",
    "= 1 ;",
    "= 0 ; for",
    "= true ;",
    "= true ; for",
    "= false ;",
    "= false ; }",
    "= false ; break ; }",
    "= false ; break ; } } if",
    ", 1 )",
    ", 0 )",
    ", 1 ) ;",
    ", 0 ) ;",
    ", 1",
    ", 0",
    "0 ,",
    "1 ,",
    "1 , 1 ,",
    "0 , 0 ,",
    "= [",
    "= [ 0 ;",
    "= vec! [",
    "] ; for",
    "] ;",
    "] {",
    "] =",
    "] [",
    "] +=",
    "] += 1 ;",
    "] ) ;",
    ". len ( )",
    ". len ( ) {",
    ". len ( ) -",
    ". swap (",
    ". push (",
    ". abs ( )",
    "= -",
    "( -",
    "= (",
    "* (",
    "+ (",
    "- (",
];

/// Statements that are only a string. Each one also has a glyph for every string there can be.
const STATEMENTS: [Token; 2] = [Token::PrintLine, Token::Print];

/// What takes a name along.
const BEFORE_NAMES: [&str; 58] = [
    "for",
    "(",
    ",",
    "*",
    "if",
    "[",
    "{ if",
    "} else if",
    r#"{} "> ,"#,
    "+",
    "let mut",
    "=",
    "{",
    "-",
    r#"{ println! ( <""#,
    ", mut",
    "while",
    "{ let mut",
    "fn",
    "{ let",
    r#"} else { println! ( <""#,
    "let ( mut",
    "; }",
    "; if",
    ";",
    "in 0 ..",
    ") = (",
    "= true ; for",
    "{ for",
    "in 2 ..",
    "%",
    "== 0 {",
    "let",
    "in",
    "] ; for",
    "; for",
    "; while",
    "= (",
    "= 0 ; for",
    "}",
    "+=",
    "} if",
    "; let",
    "; let mut",
    "] ;",
    r#"println! ( <""#,
    r#"print! ( <""#,
    "} for",
    "<",
    "/",
    "==",
    "&&",
    "..",
    "+= 1 ;",
    "= -",
    "return",
    "{ while",
    r#"{x} "> ) ;"#,
];

/// What takes a number along.
const BEFORE_NUMBERS: [&str; 23] = [
    "%", "in 1 ..=", "<", "=", "*", "in 0 ..", "(", "in 2 ..=", ",", "-", "/", ">", "= [ 0 ;", "..=", "==", "..", "+",
    "<=", ">=", "+=", "-=", "= [", "[",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Part {
    Token(Token),
    Number(usize),
    Bool(bool),
}

fn part(name: &str) -> Part {
    let token = match name {
        "true" | "false" => return Part::Bool(name == "true"),
        r#"<""# => Token::StringStart,
        r#"">"# => Token::StringEnd,
        "{}" => Token::Hole,
        "{x}" => Token::PrintNamed,
        "vec!" => Token::Vector,
        _ if name.starts_with(|first: char| first.is_ascii_digit()) => {
            return Part::Number(name.parse().expect("a small number"));
        }
        _ => {
            let words = WORDS.iter().map(|&(word, _, token)| (word, token));
            let mut all = words.chain(METHODS).chain(SYMBOLS);
            all.find(|&(other, _)| other == name).expect("a token").1
        }
    };
    Part::Token(token)
}

fn parts(pack: &str) -> Vec<Part> {
    pack.split(' ').map(part).collect()
}

/// Where each kind of cargo starts.
const PACKED: usize = TOKENS;
const NAMED: usize = PACKED + PACKS.len();
const NUMBERED: usize = NAMED + (BEFORE_NAMES.len() + 1) * LETTERS.len();
const STATED: usize = NUMBERED + BEFORE_NUMBERS.len() * NUMBERS;
const KINDS: usize = STATED + STATEMENTS.len() * STRINGS;

#[derive(Clone, Copy)]
pub struct Cargo {
    /// In the text. The tokens themselves come first.
    text: Family,
    /// After the text.
    here: Family,
    /// What takes a name along, once that is one of the [`NAMES`].
    named: Family,
    /// The strings that are all of a statement, in the text.
    statements: Family,
    /// The table of short names: each letter with each number that it can have.
    letters: Family,
}

/// The cargo that is a name after one of [`BEFORE_NAMES`], or after nothing if `before` is 0.
fn with_name(before: usize, letter: usize) -> usize {
    NAMED + before * LETTERS.len() + letter
}

/// The cargo for some tokens.
fn packed(pack: &str) -> usize {
    match PACKS.iter().position(|&other| other == pack) {
        Some(index) => PACKED + index,
        None => match parts(pack)[..] {
            [Part::Token(token)] => token as usize,
            _ => panic!("{pack} is not a pack"),
        },
    }
}

impl Cargo {
    pub fn new(glyphs: &mut Glyphs) -> Self {
        Self {
            text: glyphs.marks("cargo", KINDS),
            here: glyphs.marks("cargo at the end", KINDS),
            named: glyphs.marks("cargo with a name", (BEFORE_NAMES.len() + 1) * NAMES),
            statements: glyphs.marks("statement piece", STATEMENTS.len() * STRINGS),
            letters: glyphs.marks("known letter", LETTERS.len() * NAMES),
        }
    }

    /// Tokens in the text, and the ones the compiler gets.
    pub fn tokens(&self) -> [Family; 2] {
        [self.text, self.here].map(|family| family.part(0..TOKENS))
    }

    /// A short name in the text.
    pub fn letter(&self, letter: char) -> Glyph {
        let letter = LETTERS.find(letter).expect("a letter of a short name");
        self.text.at(with_name(0, letter))
    }

    pub fn in_text(&self) -> Set {
        set![self.text, self.statements]
    }

    pub fn known_letters(&self) -> Set {
        self.letters.into()
    }

    /// What `Cells::add` has to work on.
    pub fn addable(&self) -> Set {
        self.here.into()
    }

    /// Turns tokens that are next to each other into one. `visible` is everything that is not text.
    pub fn load(&self, gsub: &mut Gsub, cells: &Cells, pieces: Family, visible: &Set) {
        let out = cells.out;
        let glyph = |part: Part| match part {
            Part::Token(token) => self.text.at(token as usize),
            Part::Number(value) => out.small.at(value),
            Part::Bool(value) => out.special(if value { TRUE } else { FALSE }),
        };

        let mut rules = Vec::new();
        for (index, statement) in STATEMENTS.into_iter().enumerate() {
            let row = [
                statement,
                Token::OpenParen,
                Token::StringStart,
                Token::StringEnd,
                Token::CloseParen,
            ];
            let mut row: Vec<Set> = row.into_iter().map(|token| glyph(Part::Token(token)).into()).collect();
            row.insert(3, pieces.into());
            row.push(glyph(Part::Token(Token::Semicolon)).into());
            let to = self.statements.part(index * STRINGS..(index + 1) * STRINGS);
            let take = gsub.shift("statement piece", vec![(pieces.into(), pieces.distance_to(to))]);
            let rule = Rule::new(row)
                .run(6, cells.delete)
                .run(5, cells.delete)
                .run(4, cells.delete)
                .run(3, take);
            rules.push(rule.run(2, cells.delete).run(1, cells.delete).run(0, cells.delete));
        }
        let mut packs: Vec<(usize, Vec<Part>)> = PACKS.iter().map(|pack| parts(pack)).enumerate().collect();
        packs.sort_by_key(|(_, parts)| std::cmp::Reverse(parts.len()));
        let firsts = by_first(
            gsub,
            packs
                .iter()
                .map(|(index, parts)| (glyph(parts[0]), self.text.at(PACKED + index))),
        );
        for ((_, parts), first) in packs.iter().zip(firsts) {
            let rule = Rule::new(parts.iter().map(|&part| Set::from(glyph(part))));
            let rule = (1..parts.len())
                .rev()
                .fold(rule, |rule, position| rule.run(position, cells.delete));
            rules.push(rule.run(0, first));
        }
        let pack = gsub.rules("pack", Some(visible.clone()), rules);
        gsub.pass(pack);

        let alone = self.text.part(with_name(0, 0)..with_name(1, 0));
        let mut rules = Vec::new();
        for (index, before) in BEFORE_NAMES.into_iter().enumerate() {
            let take = gsub.shift(
                "take name along",
                vec![(alone.into(), ((index + 1) * LETTERS.len()) as i32)],
            );
            rules.push(
                rule![self.text.at(packed(before)), alone]
                    .run(1, take)
                    .run(0, cells.delete),
            );
        }
        let small = out.small.part(0..NUMBERS);
        for (index, before) in BEFORE_NUMBERS.into_iter().enumerate() {
            let start = NUMBERED + index * NUMBERS;
            let to = self.text.part(start..start + NUMBERS);
            let take = gsub.shift("take number along", vec![(small.into(), small.distance_to(to))]);
            rules.push(
                rule![self.text.at(packed(before)), small]
                    .run(1, take)
                    .run(0, cells.delete),
            );
        }
        let pack = gsub.rules("pack operands", Some(visible.clone()), rules);
        gsub.pass(pack);
    }

    /// The rules that move cargo to right before the end. `count` is the end of the table of names, and says how many there
    /// are.
    pub fn haul(
        &self,
        gsub: &mut Gsub,
        cells: &Cells,
        pieces: Family,
        end: Glyph,
        count: Family,
        too_many: Glyph,
    ) -> Vec<Rule> {
        let find = self.find_letters(gsub, count, too_many);
        let to_end = Some(Set::from(end));
        let spaces: Vec<Lookup> = (0..KINDS)
            .step_by(REACH)
            .map(|start| gsub.replace("space for cargo", [(end, [self.here.at(start), end])]))
            .collect();
        let mut haul = |from: &mut dyn Iterator<Item = (Glyph, usize)>| {
            let rules = from.map(|(glyph, index)| {
                let rule = rule![glyph, end].run(1, spaces[index / REACH]);
                let rule = if index % REACH > 0 {
                    rule.run(1, cells.add[index % REACH])
                } else {
                    rule
                };
                if (NAMED..NUMBERED).contains(&index) {
                    rule.run(1, find[(index - NAMED) % LETTERS.len()])
                } else {
                    rule
                }
            });
            gsub.rules("haul", to_end.clone(), rules.collect())
        };

        let mut rules = Vec::new();
        for start in (0..STATED).step_by(REACH) {
            let part = start..(start + REACH).min(STATED);
            let copy = haul(&mut part.clone().map(|index| (self.text.at(index), index)));
            rules.push(rule![self.text.range(part)].run(0, copy).run(0, cells.delete));
        }
        let copy = haul(
            &mut self
                .statements
                .iter()
                .enumerate()
                .map(|(index, glyph)| (glyph, STATED + index)),
        );
        let back = (0..STATEMENTS.len()).map(|index| {
            let from = self.statements.part(index * STRINGS..(index + 1) * STRINGS);
            (from.into(), from.distance_to(pieces))
        });
        // this is how the output finds the characters
        let back = gsub.shift("piece again", back.collect());
        rules.push(rule![self.statements].run(0, copy).run(0, back));
        rules
    }

    /// Lookups that find out which name each letter is. A letter that is not in the table yet goes there.
    fn find_letters(&self, gsub: &mut Gsub, count: Family, too_many: Glyph) -> Vec<Lookup> {
        let cargo = |letter: usize| (0..=BEFORE_NAMES.len()).map(move |before| self.here.at(with_name(before, letter)));
        let is: Vec<Lookup> = (0..NAMES)
            .map(|name| {
                let entries = (0..LETTERS.len()).flat_map(|letter| {
                    let named = (0..=BEFORE_NAMES.len()).map(|before| [self.named.at(before * NAMES + name)]);
                    cargo(letter).zip(named).collect::<Vec<_>>()
                });
                gsub.replace("is name", entries)
            })
            .collect();
        let refuse = (0..LETTERS.len()).flat_map(|letter| cargo(letter).map(|glyph| (glyph, [too_many])));
        let refuse = gsub.replace("no room for name", refuse.collect::<Vec<_>>());

        (0..LETTERS.len())
            .map(|letter| {
                let known = self.letters.part(letter * NAMES..(letter + 1) * NAMES);
                let grow = (0..NAMES).map(|name| (count.at(name), [known.at(name), count.at(name + 1)]));
                let grow = gsub.replace("new letter", grow);
                let cargo: Set = cargo(letter).collect();
                let found = (0..NAMES).map(|name| rule![cargo, known.at(name)].run(0, is[name]));
                let new = (0..NAMES).map(|name| rule![cargo, count.at(name)].run(1, grow).run(0, is[name]));
                let full = rule![cargo, count.at(NAMES)].run(0, refuse);
                let rules = found.chain(new).chain([full]).collect();
                gsub.rules("find letter", Some(set![known, count]), rules)
            })
            .collect()
    }

    /// Turns cargo back into tokens.
    pub fn unload(&self, gsub: &mut Gsub, cells: &Cells, names: Family, pieces: Family) {
        let var = cells.var;
        let glyphs = |pack: &str| -> Vec<Glyph> {
            let glyph = |part| match part {
                Part::Token(token) => self.here.at(token as usize),
                Part::Number(value) => var.small.at(value),
                Part::Bool(value) => var.special(if value { TRUE } else { FALSE }),
            };
            parts(pack).into_iter().map(glyph).collect()
        };

        let mut entries: Vec<(Glyph, Vec<Glyph>)> = Vec::new();
        for (index, pack) in PACKS.into_iter().enumerate() {
            entries.push((self.here.at(PACKED + index), glyphs(pack)));
        }
        let before_names = std::iter::once(Vec::new()).chain(BEFORE_NAMES.map(glyphs));
        for (index, before) in before_names.enumerate() {
            let named = (0..NAMES).map(|name| {
                let row = [before.as_slice(), &[names.at(name)]].concat();
                (self.named.at(index * NAMES + name), row)
            });
            entries.extend(named);
        }
        for (index, before) in BEFORE_NUMBERS.map(glyphs).into_iter().enumerate() {
            let numbered = (0..NUMBERS).map(|value| {
                let row = [before.as_slice(), &[var.small.at(value)]].concat();
                (self.here.at(NUMBERED + index * NUMBERS + value), row)
            });
            entries.extend(numbered);
        }
        for (index, statement) in STATEMENTS.into_iter().enumerate() {
            let token = |token: Token| self.here.at(token as usize);
            let start = [statement, Token::OpenParen, Token::StringStart].map(token);
            let end = [Token::StringEnd, Token::CloseParen, Token::Semicolon].map(token);
            let stated = (0..STRINGS).map(|string| {
                let row = [start.as_slice(), &[pieces.at(string)], &end].concat();
                (self.here.at(STATED + index * STRINGS + string), row)
            });
            entries.extend(stated);
        }
        let unpack = gsub.replace("unpack", entries);
        gsub.pass(unpack);
    }
}

/// Lookups that each turn one glyph into another. Pairs that start with different glyphs share one.
fn by_first(gsub: &mut Gsub, pairs: impl Iterator<Item = (Glyph, Glyph)>) -> Vec<Lookup> {
    let mut groups: Vec<Vec<(Glyph, [Glyph; 1])>> = Vec::new();
    let mut places = Vec::new();
    for (from, to) in pairs {
        let place = groups
            .iter()
            .position(|group| group.iter().all(|&(other, _)| other != from));
        let place = place.unwrap_or(groups.len());
        if place == groups.len() {
            groups.push(Vec::new());
        }
        groups[place].push((from, [to]));
        places.push(place);
    }
    let lookups: Vec<Lookup> = groups.into_iter().map(|group| gsub.replace("packed", group)).collect();
    places.into_iter().map(|place| lookups[place]).collect()
}
