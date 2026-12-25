//! The characters of a program. Each one has a glyph for every role it can have, so that later steps can tell them apart
//! without looking further, and so that code gets its colours.

use crate::glyphs::{Family, Glyphs};
use crate::otl::{Gsub, Lookup};
use crate::set::{Glyph, Set};

/// Characters past ASCII that strings can have.
const EXTRA: &str = "£§°±²³µ·¹º»¼½¾¿ÀÁÂÃÄÅÆÇÈÉÊËÌÍÎÏÐÑÒÓÔÕÖ×ØÙÚÛÜÝÞßàáâãäåæçèéêëìíîïðñòóôõö÷øùúûüýþÿ–—‘’“”•…€←↑→↓↔⇒√∞≈≠≤≥─│┌┐└┘├┤┬┴┼═║█▀▄░▒▓■□▪▲▶▼◀◆●○✓✗╱╲╳╭╮╰╯";

/// How many spaces after the program become one glyph.
pub const FUEL_BLOCK: usize = 50;

pub fn characters() -> Vec<char> {
    (' '..='~').chain(EXTRA.chars()).collect()
}

/// What a character is part of.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Role {
    /// Nothing special, or not known yet.
    Plain,
    Text,
    /// Part of a string, but not of what it prints.
    Escape,
    /// Between the braces of a format string.
    Hole,
    LineComment,
    BlockComment,
    Number,
    Keyword,
    Kind,
    Call,
}

impl Role {
    pub const ALL: [Role; 10] = [
        Role::Plain,
        Role::Text,
        Role::Escape,
        Role::Hole,
        Role::LineComment,
        Role::BlockComment,
        Role::Number,
        Role::Keyword,
        Role::Kind,
        Role::Call,
    ];
}

pub struct Text {
    characters: Vec<char>,
    roles: Vec<Family>,
    changes: Vec<Lookup>,
    pub quote_open: Glyph,
    pub quote_close: Glyph,
    /// Closes a hole that takes the next argument.
    pub hole_end: Glyph,
    /// Closes a hole with a name in it.
    pub named_hole_end: Glyph,
    /// Closes a hole that says how wide it is.
    pub wide_hole_end: Glyph,
    /// Closes a hole with something in it that is not supported.
    pub bad_hole_end: Glyph,
    pub new_line: Glyph,
    pub block_comment_end: Glyph,
    /// Spaces that nothing comes after.
    pub fuel: Glyph,
    /// Takes the place of [`FUEL_BLOCK`] of those.
    pub fuel_block: Glyph,
}

impl Text {
    pub fn new(glyphs: &mut Glyphs, gsub: &mut Gsub) -> Self {
        let characters = characters();
        let roles: Vec<Family> = Role::ALL
            .iter()
            .map(|role| glyphs.bases(&format!("{role:?}"), characters.len()))
            .collect();
        let plain = roles[Role::Plain as usize];
        let changes = Role::ALL
            .iter()
            .map(|&role| {
                let distance = plain.distance_to(roles[role as usize]);
                gsub.shift(format!("to {role:?}"), vec![(plain.into(), distance)])
            })
            .collect();

        Self {
            characters,
            roles,
            changes,
            quote_open: glyphs.base("open quote"),
            quote_close: glyphs.base("close quote"),
            hole_end: glyphs.base("hole end"),
            named_hole_end: glyphs.base("named hole end"),
            wide_hole_end: glyphs.base("wide hole end"),
            bad_hole_end: glyphs.base("bad hole end"),
            new_line: glyphs.base("new line escape"),
            block_comment_end: glyphs.base("comment end"),
            fuel: glyphs.base("fuel"),
            fuel_block: glyphs.base("block of fuel"),
        }
    }

    /// Changes the role of a plain character.
    pub fn change(&self, role: Role) -> Lookup {
        self.changes[role as usize]
    }

    pub fn family(&self, role: Role) -> Family {
        self.roles[role as usize]
    }

    fn index(&self, character: char) -> usize {
        let found = self.characters.iter().position(|&other| other == character);
        found.unwrap_or_else(|| panic!("{character:?} is not one of the characters"))
    }

    pub fn glyph(&self, role: Role, character: char) -> Glyph {
        self.family(role).at(self.index(character))
    }

    pub fn all(&self, role: Role) -> Set {
        self.family(role).into()
    }

    pub fn some(&self, role: Role, wanted: impl Fn(char) -> bool) -> Set {
        let matching = self
            .characters
            .iter()
            .enumerate()
            .filter(|(_, character)| wanted(**character));
        matching.map(|(index, _)| self.family(role).at(index)).collect()
    }

    /// Every glyph that can be in the text.
    pub fn bases(&self) -> Set {
        Set::from(self.family(Role::Plain).at(0)..=self.fuel_block)
    }

    /// The ones in the program, and not the ones after it.
    pub fn spaces(&self) -> Set {
        Role::ALL.into_iter().map(|role| self.glyph(role, ' ')).collect()
    }

    /// Letters, digits and underscores.
    pub fn word(&self, role: Role) -> Set {
        self.some(role, is_word)
    }

    pub fn digits(&self, role: Role) -> Set {
        self.some(role, |character| character.is_ascii_digit())
    }

    /// Glyphs that look like a character without being one of the families, for the font to draw.
    pub fn lookalikes(&self) -> Vec<(Glyph, char, Role)> {
        vec![
            (self.quote_open, '"', Role::Text),
            (self.quote_close, '"', Role::Text),
            (self.hole_end, '}', Role::Escape),
            (self.named_hole_end, '}', Role::Escape),
            (self.wide_hole_end, '}', Role::Escape),
            (self.bad_hole_end, '}', Role::Escape),
            (self.new_line, 'n', Role::Escape),
            (self.block_comment_end, '/', Role::BlockComment),
            (self.fuel, ' ', Role::Plain),
        ]
    }

    pub fn list(&self) -> &[char] {
        &self.characters
    }
}

pub fn is_word(character: char) -> bool {
    character.is_ascii_alphanumeric() || character == '_'
}
