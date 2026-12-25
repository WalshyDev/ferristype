//! Numbers as glyphs, and the arithmetic on them.
//!
//! A number from 0 to 999 is one glyph. Any other is four: a top digit and three groups of three digits, where the top one
//! goes below zero for negative numbers (-1 is -1, 999, 999, 999). That makes adding and subtracting the same for every
//! sign, and it is why an `i32` overflows here exactly when it would in Rust.
//!
//! Glyphs are numbered so that adding is moving: one tiny lookup for each number up to 999 adds it to whatever it runs at.
//! Everything else is built from those.
//!
//! The right-hand side of an operation is always to the left of the accumulator, so that a rule starts at it and HarfBuzz
//! can go straight to the rules for that value.

use std::collections::BTreeMap;

use crate::glyphs::{Family, Glyphs};
use crate::otl::{Gsub, Lookup, Rule};
use crate::set::{Glyph, Set};
use crate::vm::{LABELS_BLOCK, Marks};
use crate::{rule, set};

pub const STRINGS: usize = 24;
/// Values that are not numbers come after the numbers in the families for small ones.
pub const FALSE: usize = 0;
pub const TRUE: usize = 1;
pub const UNIT: usize = 2;
pub const STRING: usize = 3;
/// What the accumulator has when a loop is over.
pub const DONE: usize = STRING + STRINGS;
pub const SPECIALS: usize = DONE + 1;
/// The top digit starts here, because it can go below zero.
pub const TOP_ZERO: usize = 8;
const TOPS: usize = 2 * TOP_ZERO;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Op {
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
}

impl Op {
    /// Operators that give another number.
    pub const ARITHMETIC: [Op; 5] = [Op::Add, Op::Sub, Op::Mul, Op::Div, Op::Rem];
    pub const ALL: [Op; 11] = [
        Op::Add,
        Op::Sub,
        Op::Mul,
        Op::Div,
        Op::Rem,
        Op::Eq,
        Op::Ne,
        Op::Lt,
        Op::Le,
        Op::Gt,
        Op::Ge,
    ];

    fn holds(self, order: std::cmp::Ordering) -> Option<bool> {
        match self {
            Op::Eq => Some(order.is_eq()),
            Op::Ne => Some(order.is_ne()),
            Op::Lt => Some(order.is_lt()),
            Op::Le => Some(order.is_le()),
            Op::Gt => Some(order.is_gt()),
            Op::Ge => Some(order.is_ge()),
            _ => None,
        }
    }
}

/// Where the numbers of variables and of the output start, which is after the blocks of the instructions that run.
const NUMBERS_BLOCK: usize = 53;

/// How many values one lookup copies.
const COPY_BLOCK: usize = 40;

/// What a program can stop with while it runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Panic {
    Add,
    Sub,
    Mul,
    Div,
    Neg,
    DivideByZero,
    RemainderByZero,
    Types,
    Unset,
    Depth,
    Bounds,
    Function,
    Syntax,
    Immutable,
    Time,
    TooMany,
    Strings,
    Lines,
    Names,
}

impl Panic {
    pub const ALL: [(Panic, &'static str); 19] = [
        (Panic::Add, "panicked: attempt to add with overflow"),
        (Panic::Sub, "panicked: attempt to subtract with overflow"),
        (Panic::Mul, "panicked: attempt to multiply with overflow"),
        (Panic::Div, "panicked: attempt to divide with overflow"),
        (Panic::Neg, "panicked: attempt to negate with overflow"),
        (Panic::DivideByZero, "panicked: attempt to divide by zero"),
        (Panic::RemainderByZero, "panicked: remainder with a divisor of zero"),
        (Panic::Types, "error[E0308]: mismatched types"),
        (Panic::Unset, "error[E0425]: cannot find value in this scope"),
        (Panic::Depth, "fatal runtime error: stack overflow"),
        (Panic::Bounds, "panicked: index out of bounds"),
        (Panic::Function, "error[E0425]: cannot find function in this scope"),
        (Panic::Syntax, "error: not valid Rust, or not supported"),
        (Panic::Immutable, "error[E0384]: cannot assign twice to immutable name"),
        (Panic::Time, "error: too many loops for one line"),
        (Panic::TooMany, "error: arrays have room for 128 items"),
        (Panic::Strings, "error: too many strings, or one is too long"),
        (Panic::Lines, "error: too many lines"),
        (Panic::Names, "error: there is only room for 16 names"),
    ];
}

/// The glyphs of one place that can hold a value.
#[derive(Clone, Copy)]
pub struct Value {
    /// 0 to 999, room for a sum if there is any, and then the values that are not numbers.
    pub small: Family,
    pub specials: usize,
    /// The groups of a number that needs all four, from the lowest up.
    pub groups: [Family; 3],
    pub top: Family,
}

impl Value {
    fn new(glyphs: &mut Glyphs, name: &str, room: usize) -> Self {
        let mut family = |part: &str, len: usize| glyphs.marks(&format!("{name} {part}"), len);
        Self {
            small: family("small", room + SPECIALS),
            specials: room,
            groups: ["low", "middle", "upper"].map(|part| family(part, room)),
            top: family("top", TOPS),
        }
    }

    pub fn special(&self, special: usize) -> Glyph {
        self.small.at(self.specials + special)
    }

    pub fn number(&self) -> Set {
        self.small.range(0..1000)
    }

    pub fn any_special(&self) -> Set {
        self.small.range(self.specials..self.specials + SPECIALS)
    }

    /// The first glyph of a value, whatever it is.
    pub fn first(&self) -> Set {
        set![self.small, self.top]
    }

    /// The four glyphs of a number that does not fit in one.
    pub fn wide(&self) -> [Set; 4] {
        [
            self.top.into(),
            self.groups[2].into(),
            self.groups[1].into(),
            self.groups[0].into(),
        ]
    }

    pub fn wide_zero(&self) -> [Glyph; 4] {
        [
            self.top.at(TOP_ZERO),
            self.groups[2].at(0),
            self.groups[1].at(0),
            self.groups[0].at(0),
        ]
    }

    pub fn all(&self) -> Set {
        set![self.small, self.top, self.groups[0], self.groups[1], self.groups[2]]
    }
}

pub struct Cells {
    /// Variables, and numbers in the program.
    pub var: Value,
    /// The accumulator, with room for one sum in each group.
    pub acc: Value,
    /// The right-hand side of an operation, right before the accumulator. It is 0 while there is none. The lookups that
    /// operate take it like a variable.
    pub operand: Family,
    /// Values in the program that fit in one glyph. They are apart from the ones of variables, so that a search for a
    /// variable does not see them.
    pub literal: Family,
    /// What was printed.
    pub out: Value,
    /// Searches for something before the output end here.
    pub wall: Glyph,
    /// What the machine looks for, which has to be next to the accumulator.
    pub marks: Marks,
    /// Always right before the accumulator.
    pub acc_head: Glyph,
    /// Appears when the program has to stop, and nothing past it runs.
    pub panics: Family,
    /// Copies a value to the accumulator, whatever was there.
    pub load: Lookup,
    pub ops: BTreeMap<Op, Lookup>,
    /// The same for a small number in the operand, which is 0 again after that.
    pub operand_ops: BTreeMap<Op, Lookup>,
    /// How far the accumulator is from a value below it, even if that does not fit in an `i32`.
    pub distance: Lookup,
    /// Makes a wide accumulator a small zero, starting at its top digit.
    pub collapse: Lookup,
    pub negate: Lookup,
    pub not: Lookup,
    /// Changes the sign of a wide accumulator, even if the result does not fit in an `i32`.
    pub magnitude: Lookup,
    /// Makes a wide accumulator small if it can be.
    pub narrow: Lookup,
    /// Adds each number up to 1000 to a glyph.
    pub add: Vec<Lookup>,
    add_top: Vec<Lookup>,
    /// Deletes any glyph of the machine.
    pub delete: Lookup,
    /// The groups of both sides of long multiplication and division.
    pub(crate) digit: Family,
    /// Where long multiplication adds one group of each side.
    pub(crate) sum: Family,
    /// Groups past the ones a number has, while a result is being worked out.
    pub(crate) high: [Family; 2],
    /// Show up before the head while the left or the right side was negative.
    pub(crate) signs: Family,
}

pub const fn panic_index(panic: Panic) -> usize {
    panic as usize
}

/// What a glyph adds to the next one.
#[derive(Clone, Copy)]
pub(crate) enum Amount {
    Value,
    /// This much minus the value.
    From(usize),
}

impl Cells {
    pub fn new(glyphs: &mut Glyphs, gsub: &mut Gsub) -> Self {
        glyphs.skip_to_block(LABELS_BLOCK, 2 + Panic::ALL.len() + Marks::BEFORE_LABELS);
        let wall = glyphs.mark("wall");
        let acc_head = glyphs.mark("acc");
        let panics = glyphs.marks("panic", Panic::ALL.len());
        let marks = Marks::new(glyphs);
        let literal = glyphs.marks("literal", 1000 + SPECIALS);
        glyphs.skip_to_block(NUMBERS_BLOCK, 0);
        let var = Value::new(glyphs, "var", 1000);
        let acc = Value::new(glyphs, "acc", 2000);
        glyphs.skip_to_block(NUMBERS_BLOCK, 0);
        let out = Value::new(glyphs, "out", 1000);
        let operand = glyphs.marks("operand", 1000);
        let digit = glyphs.marks("digit group", 1000);
        let sum = glyphs.marks("sum", 2000);
        let high = [glyphs.marks("high group 0", 2000), glyphs.marks("high group 1", 2000)];
        let signs = glyphs.marks("negative side", 2);

        let add = (0..=1000).map(|value| gsub.declare(format!("+{value}"))).collect();
        let add_top = (0..TOPS)
            .map(|top| {
                let entries = [acc.top, var.top, out.top].map(|family| {
                    (0..TOPS).filter_map(move |from| {
                        let to = (from + top).checked_sub(TOP_ZERO).filter(|to| *to < TOPS)?;
                        Some((family.at(from), [family.at(to)]))
                    })
                });
                gsub.replace(
                    format!("top {:+}", top as i32 - TOP_ZERO as i32),
                    entries.into_iter().flatten(),
                )
            })
            .collect();
        let delete = gsub.declare("delete");

        let mut cells = Self {
            var,
            acc,
            operand,
            literal,
            out,
            wall,
            marks,
            acc_head,
            panics,
            load: delete,
            ops: BTreeMap::new(),
            operand_ops: BTreeMap::new(),
            distance: delete,
            collapse: delete,
            negate: delete,
            not: delete,
            magnitude: delete,
            narrow: delete,
            add,
            add_top,
            delete,
            digit,
            sum,
            high,
            signs,
        };
        cells.add_arithmetic(gsub);
        cells
    }

    /// Fills in the lookups that work on glyphs of every part of the font. `addable` are the ones from outside of here that
    /// take numbers.
    pub fn finish(&self, glyphs: &Glyphs, gsub: &mut Gsub, addable: &Set) {
        // the ones with room can take a sum
        let mut sets: Vec<Set> = vec![
            self.acc.small.range(0..1000),
            self.sum.range(0..1000),
            self.digit.into(),
            self.operand.into(),
        ];
        for family in self
            .acc
            .groups
            .iter()
            .chain(&self.high)
            .chain(&self.var.groups)
            .chain(&self.out.groups)
        {
            sets.push(family.range(0..1000));
        }
        sets.push(self.var.number());
        sets.push(self.out.number());
        sets.push(addable.clone());
        let sets = Set::all(&sets);
        for (value, &add) in self.add.iter().enumerate() {
            gsub.define_shift(add, sets.clone(), value as i32);
        }

        let marks = (0..glyphs.len() as Glyph).filter(|&glyph| glyphs.is_mark(glyph));
        gsub.define_replace(self.delete, marks.map(|glyph| (glyph, [])));
    }

    /// Anything a rule that looks for the accumulator can see, so that the search always ends there.
    pub fn acc_first(&self) -> Set {
        self.acc.first()
    }

    /// The small numbers in a range where they can be the right-hand side of an operation.
    pub(crate) fn right(&self, range: std::ops::Range<usize>) -> Set {
        set![self.var.small.range(range.clone()), self.operand.range(range)]
    }

    /// Everything that the right-hand side of an operation can start with.
    pub(crate) fn right_first(&self) -> Set {
        set![self.var.first(), self.operand]
    }

    /// Runs the lookup that adds a value, unless there is nothing to add.
    fn plus(&self, rule: Rule, position: usize, value: usize) -> Rule {
        rule.run_all(position, (value > 0).then(|| self.add[value]))
    }

    /// Adds the value of a glyph to the next one that the filter lets through.
    ///
    /// Only the filters differ, so all of these share one big table.
    pub(crate) fn add_to_next(&self, gsub: &mut Gsub, name: &str, filter: impl Into<Set>, amount: Amount) -> Lookup {
        let (var, out) = (self.var, self.out);
        let mut from = vec![var.small, self.operand, self.literal, self.digit, out.small];
        from.extend(var.groups);
        from.extend(out.groups);
        let to = set![
            self.acc.small,
            self.acc.groups[0],
            self.acc.groups[1],
            self.acc.groups[2],
            self.high[0],
            self.high[1],
            self.sum
        ];
        let rules = (0..1000).map(|value| {
            let from: Set = from.iter().map(|family| family.at(value)).collect();
            let amount = match amount {
                Amount::Value => value,
                Amount::From(whole) => whole - value,
            };
            // even for 0, because a rule that does nothing would make the whole table a kind that starts slowly
            rule![from, to].run(1, self.add[amount])
        });
        gsub.rules(name, Some(filter.into()), rules.collect())
    }

    /// Rules that copy a value to a zero before it. `pattern` makes a rule that starts at the zero, and sees the value if it
    /// is in a set. `first` runs before any of that.
    ///
    /// Only the glyph that comes first can pick one of many rules, and that is not the value. So one lookup picks the block
    /// that the value is in, and one for that block picks the value.
    pub(crate) fn copy_back(
        &self,
        gsub: &mut Gsub,
        filter: Option<&Set>,
        from: Family,
        pattern: &dyn Fn(Set) -> Rule,
        first: Option<Lookup>,
    ) -> Vec<Rule> {
        let blocks = (0..1000).step_by(COPY_BLOCK).map(|start| {
            let values = start.max(1)..(start + COPY_BLOCK).min(1000);
            let rules = values
                .clone()
                .map(|value| pattern(from.at(value).into()).run(0, self.add[value]));
            let copy = gsub.rules("copy value", filter.cloned(), rules.collect());
            pattern(from.range(values)).run_all(0, first).run(0, copy)
        });
        let blocks: Vec<Rule> = blocks.collect();
        std::iter::once(pattern(from.at(0).into()).run_all(0, first))
            .chain(blocks)
            .collect()
    }

    /// Makes a glyph look like a digit, which [`Cells::add_to_next`] knows, and back.
    pub(crate) fn as_digit(&self, gsub: &mut Gsub, family: Family) -> [Lookup; 2] {
        [(family, self.digit), (self.digit, family)]
            .map(|(from, to)| gsub.shift("as digit", vec![(from.range(0..1000), from.distance_to(to))]))
    }

    /// Puts a panic before the head of the accumulator. Only the first one of a program counts.
    pub(crate) fn raise(&self, gsub: &mut Gsub, panic: Panic) -> Lookup {
        let (head, panics) = (Set::from(self.acc_head), Set::from(self.panics));
        let panic = self.panics.at(panic_index(panic));
        let insert = gsub.replace("panic", [(self.acc_head, [panic, self.acc_head])]);
        let rules = vec![rule![head].back([panics.clone()]), rule![head].run(0, insert)];
        gsub.rules("raise", Some(panics), rules)
    }

    pub(crate) fn acc_cells(&self) -> Vec<Set> {
        std::iter::once(self.acc_head.into()).chain(self.acc.wide()).collect()
    }

    /// Adds an exact amount to one glyph of a sum that can already be past 999.
    fn increment(&self, gsub: &mut Gsub) -> Lookup {
        let mut sums: Vec<Set> = self
            .acc
            .groups
            .iter()
            .chain(&self.high)
            .map(|family| family.range(0..1999))
            .collect();
        sums.push(self.acc.top.range(0..TOPS - 1));
        gsub.shift("carry in", vec![(Set::all(&sums), 1)])
    }

    /// Moves what does not fit in a group on to the next one.
    fn carries(&self, gsub: &mut Gsub) -> [Lookup; 3] {
        let increment = self.increment(gsub);
        let full: Vec<Set> = self
            .acc
            .groups
            .iter()
            .chain(&self.high)
            .map(|family| family.range(1000..2000))
            .collect();
        let wrap = gsub.shift("carry out", vec![(Set::all(&full), -1000)]);
        [
            (self.acc.groups[1], self.acc.groups[0]),
            (self.acc.groups[2], self.acc.groups[1]),
            (self.acc.top, self.acc.groups[2]),
        ]
        .map(|(to, from)| {
            gsub.rules(
                "carry",
                None,
                vec![rule![to, from.range(1000..2000)].run(0, increment).run(1, wrap)],
            )
        })
    }

    fn add_arithmetic(&mut self, gsub: &mut Gsub) {
        let acc = self.acc;
        let var = self.var;
        let to_acc = Some(self.acc_first());
        let wide_acc = self.acc_cells();
        let any_small: Set = acc.small.into();

        let widen = gsub.replace(
            "widen acc",
            (0..1000).map(|value| {
                (
                    acc.small.at(value),
                    [
                        acc.top.at(TOP_ZERO),
                        acc.groups[2].at(0),
                        acc.groups[1].at(0),
                        acc.groups[0].at(value),
                    ],
                )
            }),
        );
        let zero = gsub.replace(
            "zero",
            acc.small
                .iter()
                .map(|glyph| (glyph, acc.small.at(0)))
                .chain(
                    acc.groups
                        .iter()
                        .flat_map(|family| family.iter().map(move |glyph| (glyph, family.at(0)))),
                )
                .map(|(from, to)| (from, [to])),
        );

        // ---- loading ------------------------------------------------------------------------------------------------

        let [top, second, first, lowest] = acc.wide();
        // Core Text only gets the places of glyphs back that were taken away if the glyph before them turns into more. So a
        // number that gets smaller keeps its first glyph, and that is the one that grows
        let to_zero = gsub.replace(
            "small zero",
            acc.top
                .iter()
                .map(|glyph| (glyph, [acc.small.at(0)]))
                .collect::<Vec<_>>(),
        );
        let drop_groups = |rule: Rule| rule.run(3, self.delete).run(2, self.delete).run(1, self.delete);
        let row = rule![top.clone(), second.clone(), first.clone(), lowest.clone()];
        let collapse = gsub.rules("collapse", None, vec![drop_groups(row.clone().run(0, to_zero))]);
        let pattern = |from: Set| rule![set![acc.top, acc.small], second, first, from];
        let copies = self.copy_back(gsub, None, acc.groups[0], &pattern, Some(to_zero));
        let copy = gsub.rules("take lowest", None, copies);
        let shrink = row.run(0, copy);
        let shrink = gsub.rules("shrink", None, vec![drop_groups(shrink)]);
        let add_small = self.add_to_next(gsub, "add to small", acc.first(), Amount::Value);
        let subtract_small = self.add_to_next(gsub, "subtract from small", acc.first(), Amount::From(1000));
        let specials: Vec<Lookup> = (0..SPECIALS)
            .map(|special| {
                gsub.replace(
                    format!("special {special}"),
                    acc.small.iter().map(|from| (from, [acc.special(special)])),
                )
            })
            .collect();
        let load_special = gsub.rules(
            "load special",
            to_acc.clone(),
            (0..SPECIALS)
                .flat_map(|special| {
                    let from = set![var.special(special), self.literal.at(1000 + special)];
                    [
                        rule![from, acc.small].run(1, specials[special]),
                        rule![from, acc.top].run(1, collapse).run(1, specials[special]),
                    ]
                })
                .collect(),
        );
        let add_groups: Vec<Lookup> = (0..3)
            .map(|group| self.add_to_next(gsub, &format!("add group {group}"), acc.groups[group], Amount::Value))
            .collect();
        let add_top = gsub.rules(
            "add top",
            Some(acc.top.into()),
            (0..TOPS)
                .map(|value| rule![var.top.at(value), acc.top].run(1, self.add_top[value]))
                .collect(),
        );
        let make_wide = gsub.rules(
            "make wide",
            to_acc.clone(),
            vec![rule![var.top, acc.number()].run(1, widen), rule![var.top, acc.top]],
        );
        let make_zero = gsub.rules(
            "make zero",
            to_acc.clone(),
            vec![
                rule![var.top, acc.small].run(1, zero).run(1, widen),
                rule![var.top, acc.top].run(1, collapse).run(1, widen),
            ],
        );
        let wide_var = var.wide();
        let add_wide = |rule: Rule| {
            rule.run(3, add_groups[0])
                .run(2, add_groups[1])
                .run(1, add_groups[2])
                .run(0, add_top)
        };
        let mut below_million = wide_var.clone();
        below_million[0] = var.top.at(TOP_ZERO).into();
        below_million[1] = var.groups[2].at(0).into();
        let load_wide = gsub.rules(
            "load wide",
            None,
            vec![
                Rule::new(below_million)
                    .run(0, make_zero)
                    .run(3, add_groups[0])
                    .run(2, add_groups[1]),
                add_wide(Rule::new(wide_var.clone()).run(0, make_zero)),
            ],
        );
        let mut rules: Vec<Rule> = (0..1000)
            .map(|value| {
                let from = set![var.small.at(value), self.literal.at(value)];
                self.plus(rule![from, any_small].run(1, zero), 1, value)
            })
            .collect();
        let number = set![var.number(), self.literal.range(0..1000)];
        let special = set![var.any_special(), self.literal.range(1000..1000 + SPECIALS)];
        rules.push(rule![number, acc.top].run(1, collapse).run(0, add_small));
        rules.push(rule![special].run(0, load_special));
        rules.push(rule![var.top].run(0, load_wide));
        self.load = gsub.rules("load", to_acc.clone(), rules);
        self.collapse = collapse;

        // ---- settling -----------------------------------------------------------------------------------------------

        let carries = self.carries(gsub);
        let narrow = gsub.rules(
            "narrow if small",
            None,
            vec![
                rule![
                    self.acc_head,
                    acc.top.at(TOP_ZERO),
                    acc.groups[2].at(0),
                    acc.groups[1].at(0),
                    acc.groups[0]
                ]
                .run(1, shrink),
            ],
        );
        // i32::MAX is 2,147,483,647 and i32::MIN is -3,000,000,000 + 852,516,352
        let [low, middle, upper] = acc.groups;
        let past_i32 = |raise: Lookup| {
            let head = self.acc_head;
            let at = |top: i32| acc.top.at((TOP_ZERO as i32 + top) as usize);
            vec![
                // most numbers are nowhere near
                rule![head, acc.top.range(TOP_ZERO - 2..TOP_ZERO + 2)],
                rule![head, acc.top.range(TOP_ZERO + 3..TOPS)].run(0, raise),
                rule![head, acc.top.range(0..TOP_ZERO - 3)].run(0, raise),
                rule![head, at(2), upper.range(148..1000)].run(0, raise),
                rule![head, at(2), upper.at(147), middle.range(484..1000)].run(0, raise),
                rule![head, at(2), upper.at(147), middle.at(483), low.range(648..1000)].run(0, raise),
                rule![head, at(-3), upper.range(0..852)].run(0, raise),
                rule![head, at(-3), upper.at(852), middle.range(0..516)].run(0, raise),
                rule![head, at(-3), upper.at(852), middle.at(516), low.range(0..352)].run(0, raise),
            ]
        };
        let settle = |gsub: &mut Gsub, panic: Panic| {
            let raise = self.raise(gsub, panic);
            let check = gsub.rules(format!("check {panic:?}"), None, past_i32(raise));
            let rule = carry_from_head(Rule::new(wide_acc.clone()), &carries)
                .run(0, check)
                .run(0, narrow);
            gsub.rules(format!("settle {panic:?}"), None, vec![rule])
        };
        let mismatch = self.raise(gsub, Panic::Types);

        let mut ops = BTreeMap::new();
        // ---- adding and subtracting ---------------------------------------------------------------------------------

        let fix_add = gsub.replace(
            "fix sum",
            (1000..1999).map(|value| {
                (
                    acc.small.at(value),
                    [
                        acc.top.at(TOP_ZERO),
                        acc.groups[2].at(0),
                        acc.groups[1].at(1),
                        acc.groups[0].at(value - 1000),
                    ],
                )
            }),
        );
        // the accumulator has 1000 added to it, so that it never goes below zero before this looks at it
        let below_zero = |value: usize| {
            vec![
                acc.top.at(TOP_ZERO - 1),
                acc.groups[2].at(999),
                acc.groups[1].at(999),
                acc.groups[0].at(value),
            ]
        };
        let fix_sub = gsub.replace(
            "fix difference",
            (0..2000).map(|value| {
                (
                    acc.small.at(value),
                    if value < 1000 {
                        below_zero(value)
                    } else {
                        vec![acc.small.at(value - 1000)]
                    },
                )
            }),
        );

        let to_head = Some(set![self.acc_head, self.acc_first(), self.panics]);
        let to_wide = Some(set![
            self.acc_head,
            acc.top,
            acc.groups[0],
            acc.groups[1],
            acc.groups[2],
            acc.small
        ]);
        let head: Set = self.acc_head.into();
        let subtract_groups: Vec<Lookup> = (0..3)
            .map(|group| {
                let whole = if group == 0 { 1000 } else { 999 };
                let name = format!("subtract group {group}");
                self.add_to_next(gsub, &name, acc.groups[group], Amount::From(whole))
            })
            .collect();
        let subtract_top = gsub.rules(
            "subtract top",
            Some(acc.top.into()),
            (1..TOPS)
                .map(|value| rule![var.top.at(value), acc.top].run(1, self.add_top[2 * TOP_ZERO - 1 - value]))
                .collect(),
        );
        let settle_add = settle(gsub, Panic::Add);
        let settle_sub = settle(gsub, Panic::Sub);

        // a wide number on the right works with any accumulator, by making that wide too
        let settle_from = |gsub: &mut Gsub, name: &str, settle: Lookup| {
            gsub.rules(
                format!("then {name}"),
                to_head.clone(),
                vec![rule![var.top, head.clone()].run(1, settle)],
            )
        };
        let not_a_number = gsub.rules(
            "check types",
            to_head.clone(),
            vec![rule![self.right_first(), head.clone(), acc.any_special()].run(1, mismatch)],
        );
        let wide_only = |gsub: &mut Gsub, name: &str, parts: [Lookup; 4], then: Lookup| {
            let run = Rule::new(wide_var.clone())
                .run(0, make_wide)
                .run(3, parts[0])
                .run(2, parts[1])
                .run(1, parts[2])
                .run(0, parts[3]);
            let run = gsub.rules(format!("{name} wide numbers"), None, vec![run.run(0, then)]);
            gsub.rules(
                format!("{name} wide"),
                to_acc.clone(),
                vec![
                    rule![var.top, set![acc.number(), acc.top]].run(0, run),
                    rule![var.top, acc.any_special()].run(0, not_a_number),
                ],
            )
        };
        let add_parts = [add_groups[0], add_groups[1], add_groups[2], add_top];
        let subtract_parts = [subtract_groups[0], subtract_groups[1], subtract_groups[2], subtract_top];

        // small with small is one step; small with wide borrows or carries through the other groups
        let small_to_wide = |gsub: &mut Gsub, name: &str, is_subtraction: bool, settle: Lookup| {
            let rule = Rule::new(std::iter::once(self.right(0..1000)).chain(wide_acc.clone()));
            let rule = if is_subtraction {
                rule.run(0, subtract_groups[0])
                    .run(4, self.add[999])
                    .run(3, self.add[999])
                    .run(2, self.add_top[TOP_ZERO - 1])
            } else {
                rule.run(0, add_groups[0])
            };
            gsub.rules(
                format!("{name} small to wide"),
                to_wide.clone(),
                vec![rule.run(1, settle)],
            )
        };
        let small_op = |amount: Amount, fix: Lookup, to_wide: Lookup| {
            let add = |value: usize| match amount {
                Amount::Value => self.add[value],
                Amount::From(whole) => self.add[whole - value],
            };
            let mut rules: Vec<Rule> = (0..1000)
                .map(|value| {
                    rule![self.right(value..value + 1), acc.number()]
                        .run(1, add(value))
                        .run(1, fix)
                })
                .collect();
            rules.push(rule![self.right(0..1000), acc.top].run(0, to_wide));
            rules.push(rule![self.right(0..1000), acc.any_special()].run(0, not_a_number));
            rules
        };
        let dispatch = |gsub: &mut Gsub, name: &str, mut rules: Vec<Rule>, special: Lookup, wide: Lookup| {
            rules.push(rule![var.any_special()].run(0, special));
            rules.push(rule![var.top].run(0, wide));
            gsub.rules(name, to_acc.clone(), rules)
        };
        let special_is_wrong = gsub.rules(
            "not a number",
            to_head.clone(),
            vec![rule![var.small, head.clone()].run(1, mismatch)],
        );

        let then = settle_from(gsub, "settle sum", settle_add);
        let wide = wide_only(gsub, "add", add_parts, then);
        let mixed = small_to_wide(gsub, "add", false, settle_add);
        let small = small_op(Amount::Value, fix_add, mixed);
        let op = dispatch(gsub, "add", small, special_is_wrong, wide);
        ops.insert(Op::Add, op);

        let then = settle_from(gsub, "settle difference", settle_sub);
        let wide = wide_only(gsub, "subtract", subtract_parts, then);
        let mixed = small_to_wide(gsub, "subtract", true, settle_sub);
        let small = small_op(Amount::From(1000), fix_sub, mixed);
        let op = dispatch(gsub, "subtract", small, special_is_wrong, wide);
        ops.insert(Op::Sub, op);

        let settle_distance = carry_from_head(Rule::new(wide_acc.clone()), &carries).run(0, narrow);
        let settle_distance = gsub.rules("settle distance", None, vec![settle_distance]);
        let then = settle_from(gsub, "settle distance", settle_distance);
        let wide = wide_only(gsub, "distance", subtract_parts, then);
        let mixed = small_to_wide(gsub, "distance", true, settle_distance);
        let small = small_op(Amount::From(1000), fix_sub, mixed);
        let distance = dispatch(gsub, "distance", small, special_is_wrong, wide);

        // ---- comparing ----------------------------------------------------------------------------------------------

        for op in Op::ALL {
            let Some(_) = op.holds(std::cmp::Ordering::Equal) else {
                continue;
            };
            let answer = |order| acc.special(if op.holds(order) == Some(true) { TRUE } else { FALSE });
            let fix = gsub.replace(
                format!("answer {op:?}"),
                (0..2000).map(|value| (acc.small.at(value), [answer(value.cmp(&1000))])),
            );
            // the sign of a difference is in its top digit, and only a zero has zeros everywhere
            let answers = [
                std::cmp::Ordering::Less,
                std::cmp::Ordering::Equal,
                std::cmp::Ordering::Greater,
            ]
            .map(|order| {
                gsub.replace(
                    format!("answer {op:?} {order:?}"),
                    acc.top.iter().map(|from| (from, [answer(order)])),
                )
            });
            let decide = |rule: Rule, order: usize| {
                rule.run(1, answers[order])
                    .run(4, self.delete)
                    .run(3, self.delete)
                    .run(2, self.delete)
            };
            let zero = [acc.top.at(TOP_ZERO), upper.at(0), middle.at(0), low.at(0)].map(Set::from);
            let mut below = wide_acc.clone();
            below[1] = acc.top.range(0..TOP_ZERO);
            let decide = gsub.rules(
                format!("decide {op:?}"),
                None,
                vec![
                    decide(Rule::new(below), 0),
                    decide(Rule::new(std::iter::once(head.clone()).chain(zero)), 1),
                    decide(Rule::new(wide_acc.clone()), 2),
                ],
            );
            let settle = gsub.rules(
                format!("settle {op:?}"),
                None,
                vec![carry_from_head(Rule::new(wide_acc.clone()), &carries).run(0, decide)],
            );
            let name = format!("{op:?}");
            let then = settle_from(gsub, &name, settle);
            let wide = wide_only(gsub, &name, subtract_parts, then);
            let mixed = small_to_wide(gsub, &name, true, settle);
            let small = small_op(Amount::From(1000), fix, mixed);

            // values that are not numbers are only ever equal or not
            let special = match op {
                Op::Eq | Op::Ne => {
                    let same = |from: usize| if from < STRING { 0..STRING } else { STRING..SPECIALS };
                    let set_to = |gsub: &mut Gsub, value: bool| {
                        let to = acc.special(usize::from(value));
                        gsub.replace(format!("is {value}"), acc.small.iter().map(|from| (from, [to])))
                    };
                    let (yes, no) = (set_to(gsub, op == Op::Eq), set_to(gsub, op == Op::Ne));
                    let mut rules = Vec::new();
                    for from in 0..SPECIALS {
                        rules.push(rule![var.special(from), acc.special(from)].run(1, yes));
                        let kind = same(from);
                        rules.push(
                            rule![
                                var.special(from),
                                acc.small.range(acc.specials + kind.start..acc.specials + kind.end)
                            ]
                            .run(1, no),
                        );
                        rules.push(rule![var.special(from), set![acc.small, acc.top]].run(0, special_is_wrong));
                    }
                    gsub.rules(format!("{op:?} specials"), to_acc.clone(), rules)
                }
                _ => special_is_wrong,
            };
            let lookup = dispatch(gsub, &name, small, special, wide);
            ops.insert(op, lookup);
        }

        // ---- one operand --------------------------------------------------------------------------------------------

        let settle_neg = settle(gsub, Panic::Neg);
        let negate_small = gsub.replace(
            "negate small",
            (0..1000).map(|value| {
                (
                    acc.small.at(value),
                    if value == 0 {
                        vec![acc.small.at(0)]
                    } else {
                        below_zero(1000 - value)
                    },
                )
            }),
        );
        let complement: Vec<Lookup> = (0..3)
            .map(|group| {
                let whole = if group == 0 { 1000 } else { 999 };
                let (family, low) = (acc.groups[group], acc.groups[0]);
                let entries = (0..1000).map(|value| (low.at(value), [low.at(whole - value)]));
                let table = gsub.replace(format!("complement to {whole}"), entries);
                if group == 0 {
                    return table;
                }

                let [to_low, back] = [(family, low), (low, family)]
                    .map(|(from, to)| gsub.shift("as lowest", vec![(from.range(0..1000), from.distance_to(to))]));
                let rule = rule![family].run(0, to_low).run(0, table).run(0, back);
                gsub.rules(format!("complement {group}"), None, vec![rule])
            })
            .collect();
        let complement_top = gsub.replace(
            "complement top",
            (0..TOPS).map(|value| (acc.top.at(value), [acc.top.at(2 * TOP_ZERO - 1 - value)])),
        );
        let negate = gsub.rules(
            "negate",
            None,
            vec![
                rule![head.clone(), acc.number()].run(1, negate_small),
                Rule::new(wide_acc.clone())
                    .run(4, complement[0])
                    .run(3, complement[1])
                    .run(2, complement[2])
                    .run(1, complement_top)
                    .run(0, settle_neg),
                rule![head.clone(), acc.any_special()].run(0, mismatch),
            ],
        );
        let flip = gsub.replace(
            "flip",
            [
                (acc.special(FALSE), [acc.special(TRUE)]),
                (acc.special(TRUE), [acc.special(FALSE)]),
            ],
        );
        let not = gsub.rules(
            "not",
            None,
            vec![
                rule![head.clone(), set![acc.special(FALSE), acc.special(TRUE)]].run(1, flip),
                rule![head.clone()].run(0, mismatch),
            ],
        );

        let parts = Parts {
            widen,
            narrow,
            shrink,
            mismatch_acc: not_a_number,
            mismatch_var: special_is_wrong,
            add_small,
            subtract_small,
            load_groups: add_groups
                .try_into()
                .expect("a number has three groups under its top digit"),
            load_top: add_top,
            settle_mul: settle(gsub, Panic::Mul),
            settle_div: settle(gsub, Panic::Div),
            negate: gsub.rules(
                "negate magnitude",
                None,
                vec![carry_from_head(
                    // the glyph before the number is its head, or the last group of the other side
                    Rule::new([vec![set![self.acc_head, self.digit]], wide_acc[1..].to_vec()].concat())
                        .run(4, complement[0])
                        .run(3, complement[1])
                        .run(2, complement[2])
                        .run(1, complement_top),
                    &carries,
                )],
            ),
        };
        self.ops = ops;
        self.distance = distance;
        self.negate = negate;
        self.not = not;
        self.magnitude = parts.negate;
        self.narrow = narrow;
        self.add_long_arithmetic(gsub, &parts);
        self.add_operand(gsub);
    }
}

impl Cells {
    /// Operations with the operand, which is 0 again after them.
    fn add_operand(&mut self, gsub: &mut Gsub) {
        let operand = self.operand;
        let reset = gsub.replace("no operand", operand.iter().map(|glyph| (glyph, [operand.at(0)])));
        self.operand_ops = self
            .ops
            .iter()
            .map(|(&op, &lookup)| {
                let rule = rule![operand].run(0, lookup).run(0, reset);
                (op, gsub.rules(format!("{op:?} with operand"), None, vec![rule]))
            })
            .collect();
    }
}

/// What long multiplication and division share with the rest.
pub(crate) struct Parts {
    pub widen: Lookup,
    pub narrow: Lookup,
    /// Makes a wide accumulator small, starting at its top digit. Only the lowest group counts.
    pub shrink: Lookup,
    /// Stops the program if the accumulator is not a number, or if the other side is not.
    pub mismatch_acc: Lookup,
    pub mismatch_var: Lookup,
    /// Adds a small number to a small accumulator, or 1000 minus that.
    pub add_small: Lookup,
    pub subtract_small: Lookup,
    /// Add a variable to the accumulator without carrying.
    pub load_groups: [Lookup; 3],
    pub load_top: Lookup,
    pub settle_mul: Lookup,
    pub settle_div: Lookup,
    /// Changes the sign of the wide number after a glyph, without checking whether the result fits.
    pub negate: Lookup,
}

/// Runs the carries of a whole number in a rule that starts at the glyph before it.
pub(crate) fn carry_from_head(rule: Rule, carries: &[Lookup; 3]) -> Rule {
    rule.run(3, carries[0]).run(2, carries[1]).run(1, carries[2])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{Bench, Random, Shown};

    enum Wanted {
        Value(Shown),
        Panics(Panic),
    }

    fn expected(op: Op, left: i32, right: i32) -> Wanted {
        let or = |result: Option<i32>, panic: Panic| match result {
            Some(number) => Wanted::Value(Shown::Number(number.into())),
            None => Wanted::Panics(panic),
        };
        match op {
            Op::Add => or(left.checked_add(right), Panic::Add),
            Op::Sub => or(left.checked_sub(right), Panic::Sub),
            Op::Mul => or(left.checked_mul(right), Panic::Mul),
            Op::Div if right == 0 => Wanted::Panics(Panic::DivideByZero),
            Op::Div => or(left.checked_div(right), Panic::Div),
            Op::Rem if right == 0 => Wanted::Panics(Panic::RemainderByZero),
            Op::Rem => or(Some(left.wrapping_rem(right)), Panic::Div),
            _ => Wanted::Value(Shown::Special(usize::from(
                op.holds(left.cmp(&right)).expect("a comparison"),
            ))),
        }
    }

    #[test]
    fn arithmetic_matches_rust() {
        let mut glyphs = Glyphs::default();
        let mut gsub = Gsub::default();
        glyphs.base("space");
        let cells = Cells::new(&mut glyphs, &mut gsub);
        let start = glyphs.marks("op", Op::ALL.len() + 3);
        let after_everything = glyphs.mark("after everything");
        cells.finish(&glyphs, &mut gsub, &Set::default());

        let first = cells.var.first();
        let mut rules: Vec<Rule> = Op::ALL
            .iter()
            .enumerate()
            .map(|(index, op)| rule![start.at(index), first].run(1, cells.ops[op]))
            .collect();
        let others = [
            (cells.load, set![first]),
            (cells.negate, cells.acc_head.into()),
            (cells.not, cells.acc_head.into()),
        ];
        for (index, (lookup, at)) in others.into_iter().enumerate() {
            rules.push(rule![start.at(Op::ALL.len() + index), at].run(1, lookup));
        }
        let pass = gsub.rules("test", None, rules);
        gsub.pass(pass);
        let bench = Bench::new(&glyphs, &gsub);

        let check = |start: Glyph, right: Option<Shown>, left: Shown, wanted: Wanted, what: String| {
            let mut line = vec![start];
            line.extend(right.iter().flat_map(|&right| cells.var.encode(right)));
            let head = line.len();
            line.push(cells.acc_head);
            line.extend(cells.acc.encode(left));
            line.push(after_everything);
            let (mut after, operations) = bench.run(&line);
            assert_eq!(
                after.pop(),
                Some(after_everything),
                "{what} changes what comes after it"
            );

            let is_right = after[..head] == line[..head]
                && match wanted {
                    Wanted::Value(value) => {
                        after[head] == cells.acc_head && cells.acc.decode(&after[head + 1..]) == Some(value)
                    }
                    Wanted::Panics(panic) => {
                        after[head..].starts_with(&[cells.panics.at(panic_index(panic)), cells.acc_head])
                    }
                };
            assert!(
                is_right,
                "{what}\nfrom {}\nto   {}",
                bench.show(&line),
                bench.show(&after)
            );
            operations
        };

        let number = |number: i32| Shown::Number(number.into());
        let mut random = Random(88_172_645_463_325_252);
        let mut most = BTreeMap::new();
        for _ in 0..40_000 {
            let left = random.number();
            // what programs do most is with a small number on the right
            let right = if random.below(4) == 0 {
                random.below(130) as i32
            } else {
                random.number()
            };
            for (index, &op) in Op::ALL.iter().enumerate() {
                let what = format!("{left} {op:?} {right}");
                let cost = check(
                    start.at(index),
                    Some(number(right)),
                    number(left),
                    expected(op, left, right),
                    what,
                );
                let is_small = |number: i32| (0..1000).contains(&number);
                let is_small = (is_small(left), is_small(right));
                let entry = most.entry((op, is_small)).or_insert((0, 0, 0));
                *entry = (entry.0.max(cost), entry.1 + cost, entry.2 + 1);
            }
            let load = start.at(Op::ALL.len());
            check(
                load,
                Some(number(right)),
                number(left),
                Wanted::Value(number(right)),
                format!("load {right} over {left}"),
            );
            let negated = left
                .checked_neg()
                .map_or(Wanted::Panics(Panic::Neg), |left| Wanted::Value(number(left)));
            check(
                start.at(Op::ALL.len() + 1),
                None,
                number(left),
                negated,
                format!("-({left})"),
            );
        }
        for ((op, is_small), (most, total, count)) in most {
            let size = |is_small| if is_small { "small" } else { "wide" };
            println!(
                "{} {op:?} {}: {most} at most, {} on average",
                size(is_small.0),
                size(is_small.1),
                total / count
            );
        }

        let yes = Shown::Special(TRUE);
        let no = Shown::Special(FALSE);
        check(
            start.at(Op::ALL.len() + 2),
            None,
            yes,
            Wanted::Value(no),
            "!true".into(),
        );
        for (index, &op) in Op::ALL.iter().enumerate() {
            for value in [7, 7777] {
                let what = format!("{op:?} of a bool and {value}");
                check(
                    start.at(index),
                    Some(number(value)),
                    yes,
                    Wanted::Panics(Panic::Types),
                    what.clone(),
                );
                check(
                    start.at(index),
                    Some(yes),
                    number(value),
                    Wanted::Panics(Panic::Types),
                    what,
                );
            }
        }
        check(start.at(5), Some(yes), no, Wanted::Value(no), "false == true".into());
        check(start.at(6), Some(yes), no, Wanted::Value(yes), "false != true".into());
    }
}
