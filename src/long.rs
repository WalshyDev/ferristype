//! Multiplication and division.
//!
//! A product below 1000 is one lookup, and so is dividing a number below 1000 by one below 100. The rest is done group by
//! group in a workspace that appears after the accumulator's head:
//!
//!     head, 4 groups of x, 4 groups of y, sum, 5 groups of the result
//!
//! Two groups have a million possible products, which is too many for a table. Their sum and their difference have 2000
//! possible values each, though, and `xy = ⌊(x + y)² / 4⌋ − ⌊(x − y)² / 4⌋`.

use crate::cells::{Amount, Cells, Op, Panic, Parts, TOP_ZERO};
use crate::glyphs::Family;
use crate::otl::{Gsub, Lookup, Rule};
use crate::quick;
use crate::set::Set;
use crate::{rule, set};

/// Dividing by numbers below this is quick.
pub(crate) const QUICK_DIVISORS: usize = 101;
/// Where things are in the workspace, counting from the head. Groups go from the highest down.
const X: usize = 1;
const Y: usize = 5;
const SUM: usize = 9;
const PRODUCT: usize = 10;
const REMAINDER: usize = 9;
const QUICK_REMAINDER: usize = 6;

fn quarter_square(number: usize) -> (usize, usize) {
    let square = number * number / 4;
    (square / 1000, square % 1000)
}

pub(crate) struct Long<'a> {
    pub cells: &'a Cells,
    pub parts: &'a Parts,
    /// Takes 1000 off a glyph that went past 999.
    pub wrap: Lookup,
    minus_one: Lookup,
    /// Mark that the left or right side was negative.
    signs: Family,
    /// Every place a digit can go, from the lowest up.
    places: [Family; 5],
    /// Carries into each place from the one before.
    pub carries: [Lookup; 4],
    /// For each place, add the quarter square of a sum of two groups, or take off the one of a difference.
    pub squares: Vec<[Lookup; 2]>,
    head: Set,
    digit: Set,
    /// Starts at the right-hand side. Leaves the workspace with x and y in it.
    unpack: Lookup,
    /// Multiplies each glyph by ten and drops its highest digit.
    times_ten: Lookup,
    /// Adds the highest digit of a group of x to the lowest place.
    take_digit: Lookup,
    pub quotients: Vec<Lookup>,
    pub remainders: Vec<Lookup>,
}

impl Cells {
    pub(crate) fn add_long_arithmetic(&mut self, gsub: &mut Gsub, parts: &Parts) {
        let long = Long::new(self, gsub, parts);
        let multiply = long.multiply(gsub);
        let divide = long.divide(gsub, false);
        let remainder = long.divide(gsub, true);

        let multiply = quick::operation(&long, gsub, Op::Mul, multiply);
        let divide = quick::operation(&long, gsub, Op::Div, divide);
        let remainder = quick::operation(&long, gsub, Op::Rem, remainder);

        // after a panic the accumulator can be anything, and working on that might never end
        for (op, lookup) in [(Op::Mul, multiply), (Op::Div, divide), (Op::Rem, remainder)] {
            let first = self.var.first();
            let rules = vec![rule![first, self.panics], rule![first].run(0, lookup)];
            let filter = set![self.panics, self.acc_head];
            self.ops
                .insert(op, gsub.rules(format!("{op:?} unless panicked"), Some(filter), rules));
        }
    }
}

/// The tables that divide a small accumulator. What they give has 1000 added, to tell it from what was there.
fn tables(cells: &Cells, gsub: &mut Gsub, name: &str, divide: impl Fn(usize, usize) -> usize) -> Vec<Lookup> {
    let small = cells.acc.small;
    (1..QUICK_DIVISORS)
        .map(|divisor| {
            let entries = (0..1000).map(|value| (small.at(value), [small.at(1000 + divide(value, divisor))]));
            gsub.replace(format!("{name} {divisor}"), entries)
        })
        .collect()
}

/// The rules are the same for every pair of places, and the filter decides which two they see.
fn squares(cells: &Cells, gsub: &mut Gsub, places: &[Family; 5]) -> Vec<[Lookup; 2]> {
    let place = Set::all(&places.map(Set::from));
    let rule =
        |sums: Set, high: usize, low: usize| rule![sums, place, place].run(1, cells.add[high]).run(2, cells.add[low]);
    let of_sum: Vec<Rule> = (0..2000)
        .map(|sum| {
            let (high, low) = quarter_square(sum);
            rule(cells.sum.at(sum).into(), high, low)
        })
        .collect();
    let of_difference: Vec<Rule> = (0..1000)
        .map(|difference| {
            let (high, low) = quarter_square(difference);
            let either = set![cells.sum.at(1000 - difference), cells.sum.at(1000 + difference)];
            rule(either, 999 - high, 1000 - low)
        })
        .collect();

    (0..4)
        .map(|at| {
            let sees = Some(set![places[at], places[at + 1]]);
            let add = gsub.rules(format!("add square {at}"), sees.clone(), of_sum.clone());
            let take = gsub.rules(format!("take square {at}"), sees, of_difference.clone());
            [add, take]
        })
        .collect()
}

/// Runs a lookup at the head from the right-hand side of the operation.
pub(crate) fn at_head(cells: &Cells, gsub: &mut Gsub, name: &str, lookup: Lookup) -> Lookup {
    let from = set![cells.var.small, cells.var.top];
    let (head, signs) = (Set::from(cells.acc_head), Set::from(cells.signs));
    gsub.rules(
        format!("at head: {name}"),
        Some(set![head, signs]),
        vec![
            rule![from.clone(), head.clone()].run(1, lookup),
            rule![from.clone(), signs.clone(), head.clone()].run(2, lookup),
            rule![from, signs.clone(), signs, head].run(3, lookup),
        ],
    )
}

impl<'a> Long<'a> {
    fn new(cells: &'a Cells, gsub: &mut Gsub, parts: &'a Parts) -> Self {
        let acc = cells.acc;
        let places = [
            acc.groups[0],
            acc.groups[1],
            acc.groups[2],
            cells.high[0],
            cells.high[1],
        ];
        let all = |range: std::ops::Range<usize>| Set::all(&places.map(|family| family.range(range.clone())));
        let wrap = gsub.shift(
            "-1000",
            vec![(set![all(1000..2000), acc.small.range(1000..2000)], -1000)],
        );
        let minus_one = gsub.shift("-1", vec![(all(1..2000), -1)]);
        let plus_one = gsub.shift("+1 past 999", vec![(all(0..1999), 1)]);
        let carries = [0, 1, 2, 3].map(|place| {
            let rule = rule![places[place + 1], places[place].range(1000..2000)]
                .run(0, plus_one)
                .run(1, wrap);
            gsub.rules(format!("long carry {place}"), None, vec![rule])
        });
        let tens = |family: Family| (0..1000).map(move |value| (family.at(value), [family.at(value % 100 * 10)]));
        let times_ten = gsub.replace(
            "times ten",
            places
                .into_iter()
                .chain([cells.digit])
                .flat_map(tens)
                .chain(tens(acc.small)),
        );
        let lowest = set![acc.small, acc.groups[0]];
        let take_digit = gsub.rules(
            "take digit",
            Some(lowest.clone()),
            (0..10)
                .map(|digit| rule![cells.digit.range(digit * 100..digit * 100 + 100), lowest].run(1, cells.add[digit]))
                .collect(),
        );

        Self {
            cells,
            parts,
            wrap,
            minus_one,
            signs: cells.signs,
            places,
            carries,
            squares: squares(cells, gsub, &places),
            head: cells.acc_head.into(),
            digit: cells.digit.into(),
            unpack: Self::unpack(cells, gsub, parts),
            times_ten,
            take_digit,
            quotients: tables(cells, gsub, "/", |value, divisor| value / divisor),
            remainders: tables(cells, gsub, "%", |value, divisor| value % divisor),
        }
    }

    /// Splits both sides into groups without signs.
    fn unpack(cells: &Cells, gsub: &mut Gsub, parts: &Parts) -> Lookup {
        let (acc, var, signs) = (cells.acc, cells.var, cells.signs);
        let head: Set = cells.acc_head.into();
        let digit: Set = cells.digit.into();
        let top = |from: usize| (0..3).map(move |value| (acc.top.at(TOP_ZERO + value), cells.digit.at(from + value)));
        let to_digit = gsub.replace(
            "to digit",
            acc.groups[1..]
                .iter()
                .flat_map(|family| (0..1000).map(move |value| (family.at(value), cells.digit.at(value))))
                .chain(top(0))
                .map(|(from, to)| (from, [to])),
        );
        let sign = [0, 1].map(|side| {
            gsub.replace(
                format!("sign {side}"),
                [(cells.acc_head, [signs.at(side), cells.acc_head])],
            )
        });
        let negative: Set = acc.top.range(0..TOP_ZERO);

        // x is the accumulator, and leaves an empty one behind for y
        let zero = acc.wide_zero();
        let last_of_x = gsub.replace(
            "last of x",
            (0..1000).map(|value| {
                (
                    acc.groups[0].at(value),
                    [&[cells.digit.at(value)], zero.as_slice()].concat(),
                )
            }),
        );
        let last_of_y = gsub.replace(
            "last of y",
            (0..1000).map(|value| (acc.groups[0].at(value), [cells.digit.at(value)])),
        );
        let widen = gsub.rules(
            "widen x",
            None,
            vec![rule![head.clone(), acc.number()].run(1, parts.widen)],
        );
        let find_sign = gsub.rules(
            "sign of x",
            None,
            vec![
                rule![head.clone(), negative.clone()]
                    .run(0, parts.negate)
                    .run(0, sign[0]),
            ],
        );
        let split = gsub.rules(
            "split x",
            None,
            vec![
                Rule::new(cells.acc_cells())
                    .run(4, last_of_x)
                    .run(3, to_digit)
                    .run(2, to_digit)
                    .run(1, to_digit),
            ],
        );
        // y is loaded into that, and its sign is only looked at then
        let load = gsub.rules(
            "load y",
            None,
            vec![
                rule![var.small].run(0, parts.load_groups[0]),
                Rule::new(var.wide())
                    .run(3, parts.load_groups[0])
                    .run(2, parts.load_groups[1])
                    .run(1, parts.load_groups[2])
                    .run(0, parts.load_top),
            ],
        );
        let y = |top: Set| {
            let x = std::iter::repeat_n(digit.clone(), 4);
            let groups = [2, 1, 0].map(|group| Set::from(acc.groups[group]));
            Rule::new(std::iter::once(head.clone()).chain(x).chain([top]).chain(groups))
        };
        let sign_of_y = gsub.rules(
            "sign of y",
            None,
            vec![y(negative).run(4, parts.negate).run(0, sign[1])],
        );
        let split_y = gsub.rules(
            "split y",
            None,
            vec![
                y(acc.top.into())
                    .run(8, last_of_y)
                    .run(7, to_digit)
                    .run(6, to_digit)
                    .run(5, to_digit),
            ],
        );

        let steps = [
            at_head(cells, gsub, "widen x", widen),
            at_head(cells, gsub, "sign of x", find_sign),
            at_head(cells, gsub, "split x", split),
            load,
            at_head(cells, gsub, "sign of y", sign_of_y),
            at_head(cells, gsub, "split y", split_y),
        ];
        gsub.rules("unpack", None, vec![rule![set![var.small, var.top]].run_all(0, steps)])
    }

    /// The first half of the workspace.
    fn both_sides(&self) -> Vec<Set> {
        std::iter::once(self.head.clone())
            .chain(std::iter::repeat_n(self.digit.clone(), 8))
            .collect()
    }

    fn some(&self) -> Set {
        self.cells.digit.range(1..1000)
    }

    /// Adds groups to the glyph that `target` lets it see, or takes them off by adding what is missing to `whole`.
    fn add_digit(&self, gsub: &mut Gsub, name: &str, target: Family, whole: Option<usize>) -> Lookup {
        let amount = whole.map_or(Amount::Value, Amount::From);
        self.cells.add_to_next(gsub, name, target, amount)
    }

    /// Applies the signs that were put aside, and turns the groups back into a number.
    fn pack(&self, gsub: &mut Gsub, name: &str, settle: Lookup, is_negative: [bool; 3]) -> Lookup {
        let from = set![self.cells.var.small, self.cells.var.top];
        let (delete, negate) = (self.cells.delete, self.parts.negate);
        let [x, y] = [0, 1].map(|side| Set::from(self.signs.at(side)));
        let panics = self.cells.panics;
        // the first sign becomes the head, so that the places after it are free for what goes before the head next
        let to_head = gsub.replace(
            "sign to head",
            self.signs
                .iter()
                .map(|sign| (sign, [self.cells.acc_head]))
                .collect::<Vec<_>>(),
        );
        // later marks go right before the head, so x's comes first
        let finish = |rule: Rule, signs: usize, is_negative: bool| {
            let rule = if is_negative { rule.run(signs + 1, negate) } else { rule };
            if signs == 0 {
                return rule.run(1, settle);
            }

            // this can put a panic before the head, so it comes last
            (2..=signs + 1)
                .rev()
                .fold(rule, |rule, position| rule.run(position, delete))
                .run(1, to_head)
                .run(1, settle)
        };
        gsub.rules(
            format!("pack {name}"),
            Some(set![self.head, self.signs, panics]),
            vec![
                // a panic is right before the head, and nothing but that matters then
                rule![from.clone(), self.signs, self.signs, panics]
                    .run(2, delete)
                    .run(1, delete),
                rule![from.clone(), self.signs, panics].run(1, delete),
                finish(rule![from.clone(), x.clone(), y.clone(), self.head], 2, is_negative[2]),
                finish(rule![from.clone(), x, self.head], 1, is_negative[0]),
                finish(rule![from.clone(), y, self.head], 1, is_negative[1]),
                finish(rule![from, self.head], 0, false),
            ],
        )
    }

    fn to_acc(&self, gsub: &mut Gsub) -> Lookup {
        let (cells, acc) = (self.cells, self.cells.acc);
        gsub.replace(
            "to top digit",
            (0..3).flat_map(|value| {
                let to = [acc.top.at(TOP_ZERO + value)];
                [(cells.high[0].at(value), to), (cells.digit.at(value), to)]
            }),
        )
    }

    /// Lookups that copy a finished number over the groups of x, highest first. What is taken away is all after it then, and
    /// Core Text gives those places to the next long operation.
    fn move_to_front(&self, gsub: &mut Gsub) -> [Lookup; 4] {
        let (cells, acc) = (self.cells, self.cells.acc);
        let tops = acc.top.range(TOP_ZERO..TOP_ZERO + 3);
        let rules = tops
            .iter()
            .map(|top| {
                let set = gsub.replace(
                    "copy top digit",
                    cells.digit.iter().map(|glyph| (glyph, [top])).collect::<Vec<_>>(),
                );
                rule![self.digit, top].run(0, set)
            })
            .collect();
        let top = gsub.rules("top to front", Some(tops), rules);
        let groups = [2, 1, 0].map(|group| {
            let family = acc.groups[group];
            let zero = gsub.replace(
                "group at front",
                cells
                    .digit
                    .iter()
                    .map(|glyph| (glyph, [family.at(0)]))
                    .collect::<Vec<_>>(),
            );
            let pattern = |from: Set| rule![set![self.digit, family], from];
            let rules = cells.copy_back(gsub, Some(&family.into()), family, &pattern, Some(zero));
            gsub.rules("group to front", Some(family.into()), rules)
        });
        [top, groups[0], groups[1], groups[2]]
    }

    // ---- multiplication ---------------------------------------------------------------------------------------------

    fn multiply(&self, gsub: &mut Gsub) -> Lookup {
        let (cells, delete) = (self.cells, self.cells.delete);
        let sum = cells.sum;
        let add_to_sum = self.add_digit(gsub, "add to sum", sum, None);
        let take_from_sum = self.add_digit(gsub, "take from sum", sum, Some(1000));
        let clear_sum = gsub.replace("clear sum", sum.iter().map(|glyph| (glyph, [sum.at(0)])));

        let workspace: Vec<Set> = self
            .both_sides()
            .into_iter()
            .chain([sum.into()])
            .chain(self.places.iter().rev().map(Set::from))
            .collect();
        let place = |index: usize| PRODUCT + 4 - index;
        let mut steps = Vec::new();
        for total in 0..4 {
            let [add_square, take_square] = self.squares[total];
            for i in 0..=total {
                let (x, y) = (X + 3 - i, Y + 3 - (total - i));
                let mut input = workspace.clone();
                input[x] = self.some();
                input[y] = self.some();
                let carry =
                    |rule: Rule| (total..4).fold(rule, |rule, from| rule.run(place(from + 1), self.carries[from]));
                let rule = Rule::new(input)
                    .run(x, add_to_sum)
                    .run(y, add_to_sum)
                    .run(SUM, add_square);
                let rule = carry(rule)
                    .run(SUM, clear_sum)
                    .run(x, add_to_sum)
                    .run(y, take_from_sum)
                    .run(SUM, take_square);
                let rule = carry(rule).run(SUM, clear_sum);
                // taking a square off added a one past its two groups, which goes past the workspace for the highest ones
                let rule = if total == 3 {
                    rule.run(place(4), self.wrap)
                } else {
                    rule.run(place(total + 2), self.minus_one)
                };
                steps.push(gsub.rules(format!("multiply groups {i} and {}", total - i), None, vec![rule]));
            }
        }

        let raise = cells.raise(gsub, Panic::Mul);
        let too_big = (0..4)
            .flat_map(|i| (4usize.saturating_sub(i)..4).map(move |j| (i, j)))
            .map(|(i, j)| {
                let mut input = workspace.clone();
                input[X + 3 - i] = self.some();
                input[Y + 3 - j] = self.some();
                Rule::new(input).run(0, raise)
            });
        let to_top = self.to_acc(gsub);
        let mut past = workspace.clone();
        past[place(4)] = cells.high[1].range(1..2000);
        let mut past_top = workspace.clone();
        past_top[place(3)] = cells.high[0].range(3..2000);
        let clean = Rule::new(workspace.clone()).run(place(3), to_top);
        let to_front = self.move_to_front(gsub);
        let clean = (0..4).fold(clean, |rule, index| rule.run(X + index, to_front[index]));
        let clean = (Y..=place(0))
            .rev()
            .fold(clean, |rule, position| rule.run(position, delete));
        let clean = gsub.rules(
            "finish product",
            None,
            vec![Rule::new(past).run(0, raise), Rule::new(past_top).run(0, raise), clean],
        );

        // y was the last group of an accumulator, and the space for the product goes after it
        let mut space = vec![sum.at(0)];
        space.extend(self.places.iter().rev().map(|family| family.at(0)));
        let make_space = gsub.replace(
            "space for product",
            cells
                .digit
                .iter()
                .map(|glyph| (glyph, [&[glyph], space.as_slice()].concat())),
        );
        let make_space = gsub.rules(
            "make space for product",
            None,
            vec![Rule::new(self.both_sides()).run(8, make_space)],
        );
        let mut rules: Vec<Rule> = too_big.collect();
        rules.push(Rule::new(workspace).run_all(0, steps).run(0, clean));
        let run = gsub.rules("multiply groups", None, rules);

        let steps = [
            self.unpack,
            at_head(self.cells, gsub, "space for product", make_space),
            at_head(self.cells, gsub, "multiply groups", run),
            self.pack(gsub, "product", self.parts.settle_mul, [true, true, false]),
        ];
        gsub.rules(
            "long multiply",
            None,
            vec![rule![set![cells.var.small, cells.var.top]].run_all(0, steps)],
        )
    }

    // ---- division ---------------------------------------------------------------------------------------------------

    fn divide(&self, gsub: &mut Gsub, is_remainder: bool) -> Lookup {
        let cells = self.cells;
        let quick = self.divide_quickly(gsub, is_remainder);
        let slow = self.divide_slowly(gsub, is_remainder);

        let from = set![cells.var.small, cells.var.top];
        let signs = if is_remainder {
            [true, false, true]
        } else {
            [true, true, false]
        };
        let pack = self.pack(
            gsub,
            if is_remainder { "remainder" } else { "quotient" },
            self.parts.settle_div,
            signs,
        );
        let mut is_quick = self.both_sides();
        for group in &mut is_quick[Y..Y + 3] {
            *group = self.cells.digit.at(0).into();
        }
        is_quick[Y + 3] = self.cells.digit.range(1..QUICK_DIVISORS);
        let rules = vec![Rule::new(is_quick).run(0, quick), rule![self.head].run(0, slow)];
        let divide = gsub.rules("divide groups", None, rules);

        let steps = [self.unpack, at_head(cells, gsub, "divide groups", divide), pack];
        gsub.rules("long divide", None, vec![rule![from].run_all(0, steps)])
    }

    /// Divides by a number below 100, one digit at a time. What is left over then always fits in one glyph, even with
    /// another digit after it.
    fn divide_quickly(&self, gsub: &mut Gsub, is_remainder: bool) -> Lookup {
        let (cells, small, delete) = (self.cells, self.cells.acc.small, self.cells.delete);
        let (quotients, remainders) = (&self.quotients, &self.remainders);

        // groups of y above the lowest are zero, so they make way for the remainder
        let y = Y;
        let mut workspace = self.both_sides();
        workspace.truncate(y + 1);
        workspace.push(small.into());
        let add_rest = gsub.replace(
            "space for rest",
            cells.digit.iter().map(|glyph| (glyph, [glyph, small.at(0)])),
        );
        let trim = Rule::new(self.both_sides())
            .run(8, add_rest)
            .run(7, delete)
            .run(6, delete)
            .run(5, delete);
        let trim = gsub.rules("make space for rest", None, vec![trim]);

        let copy = gsub.replace(
            "copy rest",
            (0..1000).map(|value| (small.at(value), [small.at(value), small.at(value)])),
        );
        let split = gsub.rules(
            "divide rest",
            None,
            (1..QUICK_DIVISORS)
                .map(|divisor| {
                    rule![cells.digit.at(divisor), small, small]
                        .run(2, remainders[divisor - 1])
                        .run(1, quotients[divisor - 1])
                })
                .collect(),
        );
        let results = small.range(1000..2000);
        let keep_quotient = gsub.rules(
            "keep quotient digit",
            Some(results.clone()),
            (0..10)
                .map(|digit| rule![self.digit, small.at(1000 + digit), results].run(0, cells.add[digit]))
                .collect(),
        );
        let drop_digit = gsub.replace(
            "drop digit",
            (0..3).map(|value| (cells.digit.at(value), [cells.digit.at(0)])),
        );
        let copy_digit = gsub.rules(
            "take top digit",
            Some(small.into()),
            (1..3)
                .map(|value| rule![cells.digit.at(value), small].run(1, cells.add[value]))
                .collect(),
        );

        let rest = QUICK_REMAINDER;
        let mut steps = Vec::new();
        for (index, x) in (X..Y).enumerate() {
            let divide = |rule: Rule| {
                rule.run(rest, copy)
                    .run(y, split)
                    .run(x, keep_quotient)
                    .run(rest, delete)
                    .run(rest, self.wrap)
            };
            let rule = if index == 0 {
                let mut input = workspace.clone();
                input[x] = cells.digit.range(1..3);
                vec![divide(Rule::new(input).run(x, copy_digit).run(x, drop_digit))]
            } else {
                let mut leading = workspace.clone();
                leading[x] = cells.digit.range(0..100);
                leading[rest] = small.at(0).into();
                let next = Rule::new(workspace.clone())
                    .run(rest, self.times_ten)
                    .run(x, self.take_digit)
                    .run(x, self.times_ten);
                vec![Rule::new(leading).run(x, self.times_ten), divide(next)]
            };
            let step = gsub.rules(format!("divide group {index} quickly"), None, rule);
            steps.extend(std::iter::repeat_n(step, if index == 0 { 1 } else { 3 }));
        }

        let finish = if is_remainder {
            // the sign only fits on a wide number
            (1..rest).rev().fold(
                Rule::new(workspace.clone()).run(rest, self.parts.widen),
                |rule, position| rule.run(position, delete),
            )
        } else {
            self.keep_quotient(gsub, Rule::new(workspace.clone()).run(rest, delete).run(y, delete))
        };
        let finish = gsub.rules("finish quick division", None, vec![finish]);
        gsub.rules(
            "divide quickly",
            None,
            vec![
                Rule::new(self.both_sides())
                    .run(0, trim)
                    .run_all(0, steps)
                    .run(0, finish),
            ],
        )
    }

    /// Turns the groups of x, which the quotient has taken the place of, into the accumulator.
    fn keep_quotient(&self, gsub: &mut Gsub, rule: Rule) -> Rule {
        let (cells, acc) = (self.cells, self.cells.acc);
        let to_top = self.to_acc(gsub);
        let to_group = [2, 1, 0].map(|group: usize| {
            gsub.shift(
                format!("quotient group {group}"),
                vec![(self.digit.clone(), cells.digit.distance_to(acc.groups[group]))],
            )
        });
        rule.run(X + 3, to_group[2])
            .run(X + 2, to_group[1])
            .run(X + 1, to_group[0])
            .run(X, to_top)
    }

    /// Long division by any number: brings down a digit, then takes y off for as long as that goes.
    fn divide_slowly(&self, gsub: &mut Gsub, is_remainder: bool) -> Lookup {
        let (cells, delete) = (self.cells, self.cells.delete);
        let places = &self.places[..4];
        let workspace: Vec<Set> = self
            .both_sides()
            .into_iter()
            .chain(places.iter().rev().map(Set::from))
            .collect();
        let place = |index: usize| REMAINDER + 3 - index;

        let mut space: Vec<_> = places.iter().rev().map(|family| family.at(0)).collect();
        space.insert(0, 0);
        let make_space = gsub.replace(
            "space for remainder",
            cells.digit.iter().map(|glyph| {
                space[0] = glyph;
                (glyph, space.clone())
            }),
        );
        let make_space = gsub.rules(
            "make space for remainder",
            None,
            vec![Rule::new(self.both_sides()).run(8, make_space)],
        );

        // each group moves its highest digit into the group above it, and then moves the others up
        let bring_down = [1, 2, 3].map(|index| {
            let rules = (0..10)
                .map(|digit| {
                    rule![places[index], places[index - 1].range(digit * 100..digit * 100 + 100)]
                        .run(0, cells.add[digit])
                        .run(1, self.times_ten)
                })
                .collect();
            gsub.rules(format!("bring down into {index}"), None, rules)
        });
        let add: Vec<Lookup> = (0..4)
            .map(|index| self.add_digit(gsub, &format!("put back {index}"), places[index], None))
            .collect();
        let take: Vec<Lookup> = (0..4)
            .map(|index| {
                self.add_digit(
                    gsub,
                    &format!("take off {index}"),
                    places[index],
                    Some(if index == 0 { 1000 } else { 999 }),
                )
            })
            .collect();
        let each = |rule: Rule, lookups: &[Lookup]| {
            let rule = (0..4).fold(rule, |rule, index| rule.run(Y + 3 - index, lookups[index]));
            (0..3).fold(rule, |rule, index| rule.run(place(index + 1), self.carries[index]))
        };

        let mut steps = Vec::new();
        for x in X + 1..Y {
            // the highest group goes past 999 exactly when y still fitted
            let attempt = gsub.declare("take off");
            let mut fits = workspace.clone();
            fits[place(3)] = cells.high[0].range(1000..2000);
            let check = gsub.rules(
                "check remainder",
                None,
                vec![
                    Rule::new(fits)
                        .run(place(3), self.wrap)
                        .run(x, cells.add[1])
                        .run(0, attempt),
                    each(Rule::new(workspace.clone()), &add).run(place(3), self.wrap),
                ],
            );
            gsub.define(
                attempt,
                None,
                vec![each(Rule::new(workspace.clone()), &take).run(0, check)],
            );

            let mut leading = workspace.clone();
            leading[x] = cells.digit.range(0..100);
            for index in 0..4 {
                leading[place(index)] = places[index].at(0).into();
            }
            let next = [2, 1, 0]
                .into_iter()
                .fold(
                    Rule::new(workspace.clone()).run(place(3), self.times_ten),
                    |rule, index| rule.run(place(index + 1), bring_down[index]),
                )
                .run(x, self.take_digit)
                .run(x, self.times_ten)
                .run(0, attempt);
            let step = gsub.rules(
                "divide group",
                None,
                vec![Rule::new(leading).run(x, self.times_ten), next],
            );
            steps.extend([step; 3]);
        }

        // y is at least 100 here, so the top digit of x is only ever part of the remainder
        let from_top = gsub.rules(
            "start with top digit",
            Some(places[0].into()),
            (1..3)
                .map(|value| rule![cells.digit.at(value), places[0]].run(1, cells.add[value]))
                .collect(),
        );
        let drop_top = gsub.replace(
            "drop top digit",
            (1..3).map(|value| (cells.digit.at(value), [cells.digit.at(0)])),
        );
        let start = Rule::new(workspace.clone()).run(X, from_top).run(X, drop_top);
        let start = gsub.rules("start division", None, vec![start]);
        let finish = if is_remainder {
            let to_top = self.to_acc(gsub);
            let to_front = self.move_to_front(gsub);
            let rule = Rule::new(workspace.clone()).run(place(3), to_top);
            let rule = (0..4).fold(rule, |rule, index| rule.run(X + index, to_front[index]));
            (Y..REMAINDER + 4)
                .rev()
                .fold(rule, |rule, position| rule.run(position, delete))
        } else {
            let rule = (Y..REMAINDER + 4)
                .rev()
                .fold(Rule::new(workspace.clone()), |rule, position| {
                    rule.run(position, delete)
                });
            self.keep_quotient(gsub, rule)
        };
        let finish = gsub.rules("finish division", None, vec![finish]);
        gsub.rules(
            "divide slowly",
            None,
            vec![
                Rule::new(self.both_sides())
                    .run(0, make_space)
                    .run(0, start)
                    .run_all(0, steps)
                    .run(0, finish),
            ],
        )
    }
}
