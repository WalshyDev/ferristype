//! Shortcuts for the multiplications and divisions that programs do most.
//!
//! These work on whole groups instead of digits. With `r` left over from the group above, dividing `1000 r + g` by `d`
//! gives `r ⌊1000 / d⌋ + ⌊(g + r (1000 mod d)) / d⌋`, and none of that is ever past 1999 for the divisors here.

use crate::cells::{Amount, Cells, Op, Panic, Parts, TOP_ZERO};
use crate::long::{Long, QUICK_DIVISORS, at_head};
use crate::otl::{Gsub, Lookup, Rule};
use crate::set::Set;
use crate::{rule, set};

/// Multiplying anything by up to this is quick.
const FACTORS: usize = 12;
/// Multiplying small numbers by less than this is one lookup if the result is small too.
const TABLES: usize = 128;
/// Dividing any positive number by these is quick.
const DIVISORS: [usize; 19] = [2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 20, 25, 50, 100];
/// The top digit of a positive number is below this.
const TOP: usize = 3;

/// The right-hand sides there is a shortcut for, with lookups that run at the head of a wide accumulator. These do nothing
/// when it is negative.
type Shortcuts = Vec<(usize, Lookup)>;

/// Makes the other groups look like the lowest one for a while, so that big tables only need to work on that.
struct AsLow {
    /// From the middle and the upper group, and back.
    shifts: [[Lookup; 2]; 2],
}

impl AsLow {
    /// `room` is how many values a group can have.
    fn new(cells: &Cells, gsub: &mut Gsub, room: usize) -> Self {
        let [low, middle, upper] = cells.acc.groups;
        let shifts = [middle, upper].map(|group| {
            [(group, low), (low, group)]
                .map(|(from, to)| gsub.shift("as lowest", vec![(from.range(0..room), from.distance_to(to))]))
        });
        Self { shifts }
    }

    /// Runs a table at the middle or upper group, which are at positions 3 and 2.
    fn around(&self, rule: Rule, at: usize, table: Lookup) -> Rule {
        let [to_low, back] = self.shifts[3 - at];
        rule.run(at, to_low).run(at, table).run(at, back)
    }
}

/// A wide accumulator with nothing in its higher groups, which most have. That takes half as many steps.
fn below_million(cells: &Cells) -> Vec<Set> {
    let mut row = cells.acc_cells();
    row[1] = cells.acc.top.at(TOP_ZERO).into();
    row[2] = cells.acc.groups[2].at(0).into();
    row
}

/// Lookups at the head that divide a wide accumulator.
fn divide_wide(cells: &Cells, gsub: &mut Gsub, parts: &Parts, is_remainder: bool) -> Shortcuts {
    let acc = cells.acc;
    let [low, middle, upper] = acc.groups;
    let mut positive = cells.acc_cells();
    positive[1] = acc.top.range(TOP_ZERO..TOP_ZERO + TOP);

    let below_million = below_million(cells);

    let as_low = AsLow::new(cells, gsub, 2000);
    let by = DIVISORS.into_iter().map(|divisor| {
        let most = 1000 + (divisor - 1) * (1000 % divisor);
        assert!(most <= 2000, "{divisor} is not quick to divide by");
        // for each remainder of a group, what the group below it gets
        let mut give = |name: &str, amount: usize| {
            let rules: Vec<Rule> = (1..divisor)
                .filter(|_| amount > 0)
                .map(|rest| {
                    let groups = [middle, upper]
                        .into_iter()
                        .flat_map(|family| (rest..most).step_by(divisor).map(move |value| family.at(value)));
                    let tops = (rest..TOP).step_by(divisor).map(|value| acc.top.at(TOP_ZERO + value));
                    rule![set![low, middle, upper]]
                        .back([Set::from_iter(groups.chain(tops))])
                        .run(0, cells.add[rest * amount])
                })
                .collect();
            (!rules.is_empty()).then(|| gsub.rules(format!("{name} {divisor}"), None, rules))
        };
        let down = give("rest of", 1000 % divisor);
        let up = give("quotient of rest of", 1000 / divisor);

        let mut rule = Rule::new(positive.clone());
        let mut quick = Rule::new(below_million.clone());
        if let Some(down) = down {
            rule = rule.run(2, down).run(3, down).run(4, down);
            quick = quick.run(4, down);
        }
        let [quick, rule] = if is_remainder {
            let rest = gsub.replace(
                format!("% {divisor} of group"),
                (0..most).map(|value| (low.at(value), [low.at(value % divisor)])),
            );
            [quick, rule].map(|rule| rule.run(4, rest).run(1, parts.shrink))
        } else {
            let groups = (0..most).map(|value| (low.at(value), [low.at(value / divisor)]));
            let tops = (0..TOP).map(|value| (acc.top.at(TOP_ZERO + value), [acc.top.at(TOP_ZERO + value / divisor)]));
            let table = gsub.replace(format!("/ {divisor} of group"), groups.chain(tops));
            let up = up.expect("every divisor is below 1000");
            let quick = as_low
                .around(quick.run(4, table).run(4, up), 3, table)
                .run(0, parts.narrow);
            let rule = [(3, true), (2, true), (1, false)]
                .into_iter()
                .fold(rule.run(4, table), |rule, (at, is_group)| {
                    let rule = rule.run(at + 1, up);
                    if is_group {
                        as_low.around(rule, at, table)
                    } else {
                        rule.run(at, table)
                    }
                })
                .run(0, parts.narrow);
            [quick, rule]
        };
        (
            divisor,
            gsub.rules(
                format!("quick {} {divisor}", if is_remainder { "%" } else { "/" }),
                None,
                vec![quick, rule],
            ),
        )
    });

    by.collect()
}

/// Lookups at the head that multiply a wide accumulator.
fn multiply_wide(cells: &Cells, gsub: &mut Gsub, parts: &Parts) -> Shortcuts {
    let acc = cells.acc;
    let [low, middle, upper] = acc.groups;
    let mut positive = cells.acc_cells();
    positive[1] = acc.top.range(TOP_ZERO..TOP_ZERO + TOP);
    // anything past the top digit's end is far too big either way
    let most = acc.top.len() - 1;
    let add_top: Vec<Lookup> = (0..FACTORS)
        .map(|amount| {
            let entries = (TOP_ZERO..=most).map(|value| (acc.top.at(value), [acc.top.at((value + amount).min(most))]));
            gsub.replace(format!("top +{amount}"), entries)
        })
        .collect();

    let as_low = AsLow::new(cells, gsub, 1000);
    let by = (2..=FACTORS).map(|factor| {
        let give = (1..factor)
            .flat_map(|carry| {
                let range = (carry * 1000).div_ceil(factor)..((carry + 1) * 1000).div_ceil(factor);
                [
                    rule![
                        set![middle, upper],
                        set![low.range(range.clone()), middle.range(range.clone())]
                    ]
                    .run(0, cells.add[carry]),
                    rule![acc.top, upper.range(range)].run(0, add_top[carry]),
                ]
            })
            .collect();
        let give = gsub.rules(format!("carry of * {factor}"), None, give);
        let groups = (0..1000).map(|value| (low.at(value), [low.at(value * factor % 1000)]));
        let tops = (0..TOP).map(|value| {
            (
                acc.top.at(TOP_ZERO + value),
                [acc.top.at((TOP_ZERO + value * factor).min(most))],
            )
        });
        let table = gsub.replace(format!("* {factor} of group"), groups.chain(tops));
        // the result is still below a million, and there is nothing to check
        let mut below_million = below_million(cells);
        below_million[3] = middle.range(1..1000usize.div_ceil(factor));
        let quick = as_low.around(Rule::new(below_million), 3, table);
        let quick = quick.run(3, give).run(4, table);
        let rule = Rule::new(positive.clone()).run(1, table);
        // the carry goes up after the group above was multiplied, and before this one is
        let rule = as_low.around(rule.run(1, give), 2, table);
        let rule = as_low.around(rule.run(2, give), 3, table);
        let rule = rule.run(3, give).run(4, table);
        (
            factor,
            gsub.rules(
                format!("quick * {factor}"),
                None,
                vec![quick, rule.run(0, parts.settle_mul)],
            ),
        )
    });

    by.collect()
}

/// Multiplies two small numbers with quarter squares. Starts at the right-hand side.
fn multiply_small(cells: &Cells, gsub: &mut Gsub, long: &Long) -> Lookup {
    let (acc, sum, difference) = (cells.acc, cells.sum, cells.high[0]);
    let zero = acc.wide_zero();
    let space = gsub.replace(
        "space for small product",
        (0..1000).map(|value| {
            (
                acc.small.at(value),
                [&[sum.at(value), difference.at(value)], zero.as_slice()].concat(),
            )
        }),
    );
    let [add_square, take_square] = long.squares[0];
    let add = cells.add_to_next(gsub, "add small factor", sum, Amount::Value);
    let subtract = cells.add_to_next(gsub, "subtract small factor", difference, Amount::From(1000));
    let to_sum = gsub.shift(
        "difference to sum",
        vec![(difference.into(), difference.distance_to(sum))],
    );
    let square = rule![cells.right(0..1000), sum, difference]
        .run(0, add)
        .run(0, subtract)
        .run(2, to_sum)
        .run(1, add_square)
        .run(2, take_square);
    let square = gsub.rules("small squares", Some(set![sum, difference]), vec![square]);

    // what was taken off had a thousand thousands added to it
    let [low, middle, upper] = acc.groups;
    let row = rule![sum, sum, acc.top, upper, middle, low];
    let finish = row
        .run(4, long.carries[0])
        .run(4, long.wrap)
        .run(1, cells.delete)
        .run(0, cells.delete);
    let finish = gsub.rules("finish small product", None, vec![finish]);
    let finish = gsub.rules(
        "then finish small product",
        Some(sum.into()),
        vec![rule![cells.right(0..1000), sum].run(1, finish)],
    );
    let narrow = at_head(cells, gsub, "narrow product", long.parts.narrow);
    let start = rule![cells.right(0..1000), acc.small]
        .run(1, space)
        .run(0, square)
        .run(0, finish)
        .run(0, narrow);
    gsub.rules("multiply small", Some(cells.acc_first()), vec![start])
}

/// Divides a small number by one that is too big for the tables, by taking it off as often as it goes.
fn divide_small(cells: &Cells, gsub: &mut Gsub, long: &Long, is_remainder: bool) -> Lookup {
    let (acc, digit) = (cells.acc, cells.digit);
    let small = acc.small;
    let step = gsub.declare("take off small");
    let again = {
        let up = gsub.rules(
            "count",
            None,
            vec![rule![small, digit].run(1, cells.add[1]).run(0, long.wrap)],
        );
        let went = if is_remainder { long.wrap } else { up };
        let rules = vec![
            rule![cells.right(0..1000), small.range(1000..2000)]
                .run(1, went)
                .run(0, step),
            rule![cells.right(0..1000), small.range(0..1000)]
                .run(0, long.parts.add_small)
                .run(1, long.wrap),
        ];
        gsub.rules("check small", Some(small.into()), rules)
    };
    let rule = rule![cells.right(0..1000), small]
        .run(0, long.parts.subtract_small)
        .run(0, again);
    gsub.define(step, Some(small.into()), vec![rule]);
    if is_remainder {
        return step;
    }

    let count = gsub.replace(
        "counter",
        (0..1000).map(|value| (small.at(value), [small.at(value), digit.at(0)])),
    );
    let keep = gsub.shift("keep count", vec![(digit.range(0..10), digit.distance_to(small))]);
    let keep = gsub.rules(
        "keep counter",
        None,
        vec![rule![small, digit].run(1, keep).run(0, cells.delete)],
    );
    let rule = rule![cells.right(0..1000), small].run(1, count).run(0, step);
    let finish = gsub.rules(
        "finish small",
        Some(small.into()),
        vec![rule![cells.right(0..1000), small].run(1, keep)],
    );
    gsub.rules("divide small", Some(small.into()), vec![rule.run(0, finish)])
}

/// The lookup for `*`, `/` or `%`. Takes a shortcut if there is one, and goes the long way otherwise.
pub(crate) fn operation(long_way: &Long, gsub: &mut Gsub, op: Op, long: Lookup) -> Lookup {
    let (cells, parts) = (long_way.cells, long_way.parts);
    let (acc, var, small) = (cells.acc, cells.var, cells.acc.small);
    let to_acc = Some(cells.acc_first());
    let number = acc.number();
    let positive = |top: crate::glyphs::Family| top.range(TOP_ZERO..TOP_ZERO + TOP);
    let is_remainder = op == Op::Rem;

    let shortcuts = match op {
        Op::Mul => multiply_wide(cells, gsub, parts),
        _ => divide_wide(cells, gsub, parts, is_remainder),
    };
    let mut wide_rules = Vec::new();
    let mut too_big_rules = Vec::new();
    for (by, shortcut) in shortcuts {
        let shortcut = at_head(cells, gsub, "shortcut", shortcut);
        wide_rules.push(rule![cells.right(by..by + 1), positive(acc.top)].run(0, shortcut));
        if op == Op::Mul {
            too_big_rules.push(
                rule![cells.right(by..by + 1), number]
                    .run(1, parts.widen)
                    .run(0, shortcut),
            );
            wide_rules.push(
                rule![positive(var.top), small.at(by)]
                    .run(0, cells.load)
                    .run(0, shortcut),
            );
        }
    }
    if op != Op::Mul {
        let zero = cells.raise(
            gsub,
            if is_remainder {
                Panic::RemainderByZero
            } else {
                Panic::DivideByZero
            },
        );
        let zero = at_head(cells, gsub, "divided by zero", zero);
        wide_rules.push(rule![cells.right(0..1), set![number, acc.top]].run(0, zero));
    }
    wide_rules.push(rule![set![cells.right(0..1000), var.top], set![number, acc.top]].run(0, long));
    wide_rules.push(rule![set![cells.right(0..1000), var.top], acc.any_special()].run(0, parts.mismatch_acc));
    let wide = gsub.rules(format!("{op:?} wide or wrong"), to_acc.clone(), wide_rules);

    // the tables give 1000 more, which tells what they changed from what they did not
    let mut rules: Vec<Rule> = if op == Op::Mul {
        let too_big = multiply_small(cells, gsub, long_way);
        let mut rules = vec![rule![cells.right(0..1000), small.range(1000..2000)].run(1, long_way.wrap)];
        rules.extend(too_big_rules);
        rules.push(rule![cells.right(0..1000), number].run(0, too_big));
        let check = gsub.rules("check product", to_acc.clone(), rules);
        let tables = multiplication_tables(cells, gsub);
        let by_table = tables
            .iter()
            .enumerate()
            .map(|(value, &table)| rule![cells.right(value..value + 1), number].run(1, table).run(0, check));
        by_table
            .chain([rule![cells.right(TABLES..1000), number].run(0, too_big)])
            .collect()
    } else {
        let tables = if is_remainder {
            &long_way.remainders
        } else {
            &long_way.quotients
        };
        let mut rules: Vec<Rule> = (1..QUICK_DIVISORS)
            .map(|divisor| {
                rule![cells.right(divisor..divisor + 1), number]
                    .run(1, tables[divisor - 1])
                    .run(1, long_way.wrap)
            })
            .collect();
        let take_off = divide_small(cells, gsub, long_way, is_remainder);
        rules.push(rule![cells.right(QUICK_DIVISORS..1000), number].run(0, take_off));
        rules.push(rule![cells.right(0..1), number].run(0, wide));
        rules
    };
    // After a panic the accumulator can be anything, and working on that might never end. The panic is before it, and
    // nothing here matches that.
    rules.extend([
        rule![cells.right(0..1000), cells.acc_first().minus(&number)].run(0, wide),
        rule![var.top, cells.acc_first()].run(0, wide),
        rule![var.any_special(), cells.acc_first()].run(0, parts.mismatch_var),
    ]);
    let filter = set![cells.acc_first(), cells.panics];
    gsub.rules(format!("{op:?}"), Some(filter), rules)
}

fn multiplication_tables(cells: &Cells, gsub: &mut Gsub) -> Vec<Lookup> {
    let acc = cells.acc;
    (0..TABLES)
        .map(|by| {
            let most = 999 / by.max(1);
            let entries = (0..=most).map(|value| (acc.small.at(value), [acc.small.at(1000 + value * by)]));
            gsub.replace(format!("* {by}"), entries)
        })
        .collect()
}
