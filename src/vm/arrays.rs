//! Arrays. One is its name, then its items with a label before each, and then its length. The labels are what instructions
//! look for, so items can be in any order, and swapping two only swaps their labels.

use super::{Builder, Code, NAMES};

use crate::cells::{FALSE, Panic, SPECIALS, TRUE};
use crate::glyphs::{Family, Glyphs};
use crate::otl::{Lookup, Rule};
use crate::set::{Glyph, Set};
use crate::{rule, set};

/// How many items an array can have.
pub const ITEMS: usize = 128;
/// How many items one rule can add. HarfBuzz stops a rule that adds more than about 64 glyphs.
const AT_ONCE: usize = 28;

#[derive(Clone, Copy)]
pub struct Arrays {
    pub names: Family,
    /// An array that something else with the same name took the place of.
    pub forgotten: Glyph,
    pub items: Family,
    pub lengths: Family,
    /// Takes the place of an item that something is about to happen to. Swapping needs two of them.
    selected: [Family; 2],
    /// An index that waits while the value that goes there is worked out.
    pub aside: Family,
}

/// What instructions do from the name of an array.
struct Actions {
    find_by_value: Lookup,
    find_by_aside: Lookup,
    load_selected: Lookup,
    drop_aside: Lookup,
    pull: Lookup,
    unselect: Lookup,
}

impl Arrays {
    /// The names are apart from the rest, next to the other marks that searches look for.
    pub fn new(glyphs: &mut Glyphs, names: Family) -> Self {
        Self {
            names,
            forgotten: glyphs.mark("old array"),
            items: glyphs.marks("item", ITEMS),
            lengths: glyphs.marks("array length", ITEMS + 1),
            selected: ["selected", "first selected"].map(|name| glyphs.marks(name, ITEMS)),
            aside: glyphs.marks("index aside", ITEMS),
        }
    }

    pub fn all(&self) -> Set {
        set![
            self.names,
            self.forgotten,
            self.items,
            self.lengths,
            self.selected[0],
            self.selected[1],
            self.aside
        ]
    }
}

/// Gives the instruction for the array with a number.
type InstructionFor = fn(usize) -> Code;

impl Builder<'_> {
    fn any_array(&self) -> Set {
        set![self.arrays.names, self.arrays.items, self.arrays.lengths]
    }

    /// Panics from anywhere in an array, unless the program already did.
    fn raise_from_array(&mut self, panic: Panic) -> Lookup {
        let (from, head, panics) = (self.any_array(), self.head(), Set::from(self.cells.panics));
        let raise = self.cells.raise(self.gsub, panic);
        let rules = vec![rule![from, panics], rule![from, head].run(1, raise)];
        self.gsub.rules("raise from array", Some(set![head, panics]), rules)
    }

    /// All the instructions for arrays, by the instruction.
    pub(super) fn arrays(&mut self) -> Vec<(Glyph, Lookup)> {
        let head = self.head();
        let pull = self.pull();
        let actions = self.finds(pull);
        let kinds: [(InstructionFor, Lookup); 7] = [
            (Code::Push, self.push(&actions)),
            (Code::Index, self.index(&actions, actions.find_by_value)),
            (Code::LoadAside, self.index(&actions, actions.find_by_aside)),
            (Code::PutItem, self.put_item(&actions)),
            (Code::SwapItems, self.swap_items(&actions)),
            (Code::Length, self.length()),
            (Code::HasItem, self.has_item()),
        ];

        let unset = self.cells.raise(self.gsub, Panic::Unset);
        let forget = self.forget();
        let mut found = Vec::new();
        for name in 0..NAMES {
            let array: Set = self.arrays.names.at(name).into();
            let filter = Some(set![array, head]);
            for (code, action) in kinds {
                found.push((self.hot(code(name)), self.in_array(name, action, unset)));
            }

            let fresh = [
                self.arrays.names.at(name),
                self.arrays.lengths.at(0),
                self.cells.acc_head,
            ];
            let make = self.gsub.replace("new array", [(self.cells.acc_head, fresh)]);
            let rules = vec![
                rule![self.frames, array, head].run(2, make).run(1, forget),
                rule![self.frames, head].run(1, make),
            ];
            let make = self.gsub.rules("make array", filter, rules);
            found.extend([Code::NewArray(name), Code::NewTuple(name)].map(|code| (self.hot(code), make)));
        }
        found
    }

    /// Finds an array in the frame.
    fn in_array(&mut self, name: usize, action: Lookup, unset: Lookup) -> Lookup {
        let (array, head) = (Set::from(self.arrays.names.at(name)), self.head());
        let rules = vec![
            rule![self.frames, array].run(1, action),
            rule![self.frames, head].run(1, unset),
        ];
        self.gsub.rules("in array", Some(set![array, head]), rules)
    }

    /// Fills the array that the mark for that is about.
    pub(super) fn fill(&mut self) -> Lookup {
        let fill = self.copies();
        let unset = self.cells.raise(self.gsub, Panic::Unset);
        let rules = (0..NAMES)
            .map(|name| {
                let fill = self.in_array(name, fill, unset);
                rule![self.seeking.filled.at(name), self.frames].run(1, fill)
            })
            .collect();
        self.gsub.rules("fill named", Some(self.frames.into()), rules)
    }

    pub(super) fn forget(&mut self) -> Lookup {
        self.change_to("forget array", self.arrays.names, self.arrays.forgotten)
    }

    /// Copies the accumulator to right after a label.
    fn pull(&mut self) -> Lookup {
        let (acc, var, items) = (self.cells.acc, self.cells.var, self.arrays.items);
        let mut space = |inserted: &[Glyph]| {
            let entries = items.iter().map(|item| (item, [&[item], inserted].concat()));
            self.gsub.replace("space for item", entries.collect::<Vec<_>>())
        };
        let small = space(&[var.small.at(0)]);
        let zero = var.wide_zero();
        let tops: Vec<Lookup> = var
            .top
            .iter()
            .map(|top| space(&[top, zero[1], zero[2], zero[3]]))
            .collect();
        let specials: Vec<Lookup> = (0..SPECIALS).map(|special| space(&[var.special(special)])).collect();

        let mut copy = |to: Family, from: Family, filter: Set| {
            let pattern = |from: Set| rule![to.range(0..1000), from];
            let rules = self.cells.copy_back(self.gsub, Some(&filter), from, &pattern, None);
            self.gsub.rules("pull part", Some(filter), rules)
        };
        let small_value = copy(var.small, acc.small, acc.first());
        let groups = [0, 1, 2].map(|group| copy(var.groups[group], acc.groups[group], acc.groups[group].into()));
        let mut rules = vec![
            rule![items, acc.small.at(0)].run(0, small),
            rule![items, acc.number()].run(0, small).run(1, small_value),
        ];
        for (special, lookup) in specials.into_iter().enumerate() {
            rules.push(rule![items, acc.special(special)].run(0, lookup));
        }
        for (top, lookup) in tops.into_iter().enumerate() {
            let rule = rule![items, acc.top.at(top), acc.groups[2], acc.groups[1], acc.groups[0]].run(0, lookup);
            rules.push(rule.run(2, groups[2]).run(3, groups[1]).run(4, groups[0]));
        }
        self.gsub.rules("pull item", Some(acc.all()), rules)
    }

    /// Lookups that put a mark before the item with an index, or panic.
    fn finds(&mut self, pull: Lookup) -> Actions {
        let acc = self.cells.acc;
        let super::arrays::Arrays {
            names,
            items,
            lengths,
            selected,
            aside,
            ..
        } = self.arrays;
        let select = self
            .gsub
            .shift("select", vec![(items.into(), items.distance_to(selected[0]))]);
        let unselect = self
            .gsub
            .shift("unselect", vec![(selected[0].into(), selected[0].distance_to(items))]);
        let bounds = self.raise_from_array(Panic::Bounds);
        let types = self.raise_from_array(Panic::Types);
        let finds: Vec<Lookup> = items
            .iter()
            .zip(selected[1].iter())
            .map(|(item, both)| {
                // swapping an item with itself finds it twice
                let rules = vec![
                    rule![names, item].run(1, select),
                    rule![names, both],
                    rule![names, lengths].run(1, bounds),
                ];
                self.gsub.rules("find item", Some(set![item, both, lengths]), rules)
            })
            .collect();

        let mut rules: Vec<Rule> = finds
            .iter()
            .enumerate()
            .map(|(index, &find)| rule![names, acc.small.at(index)].run(0, find))
            .collect();
        rules.push(rule![names, acc.any_special()].run(0, types));
        rules.push(rule![names, acc.first()].run(0, bounds));
        let find_by_value = self.gsub.rules("find by value", Some(acc.first()), rules);
        let rules = finds
            .iter()
            .enumerate()
            .map(|(index, &find)| rule![names, aside.at(index)].run(0, find))
            .collect();
        let find_by_aside = self.gsub.rules("find by aside", Some(aside.into()), rules);

        let var = self.cells.var;
        let load = rule![selected[0], var.first()].run(1, self.cells.load).run(0, unselect);
        let load = self.gsub.rules("load item", None, vec![load]);
        let load_selected = self.at_selected(0, load);
        let drop = self.drop_before_head("drop index", aside);
        let drop_aside = vec![rule![names, aside].run(1, drop)];
        let drop_aside = self.gsub.rules("drop aside", Some(aside.into()), drop_aside);
        Actions {
            find_by_value,
            find_by_aside,
            load_selected,
            drop_aside,
            pull,
            unselect,
        }
    }

    fn at_selected(&mut self, which: usize, action: Lookup) -> Lookup {
        let selected: Set = self.arrays.selected[which].into();
        let rules = vec![rule![self.arrays.names, selected].run(1, action)];
        self.gsub.rules("at selected", Some(selected), rules)
    }

    fn sequence(&mut self, name: &str, lookups: &[Lookup]) -> Lookup {
        let rule = rule![self.arrays.names].run_all(0, lookups.iter().copied());
        self.gsub.rules(name, None, vec![rule])
    }

    fn index(&mut self, actions: &Actions, find: Lookup) -> Lookup {
        self.sequence("index", &[find, actions.load_selected])
    }

    fn put_item(&mut self, actions: &Actions) -> Lookup {
        let (var, delete) = (self.cells.var, self.cells.delete);
        let selected: Set = self.arrays.selected[0].into();
        let pull = |rule: Rule| rule.run(0, actions.unselect).run(0, actions.pull);
        let small = pull(rule![selected, var.small].run(1, delete));
        let wide = Rule::new(std::iter::once(selected).chain(var.wide()));
        let wide = pull((1..5).rev().fold(wide, |rule, position| rule.run(position, delete)));
        let put = self.gsub.rules("put item", None, vec![small, wide]);
        let put = self.at_selected(0, put);
        self.sequence("put", &[actions.find_by_aside, put, actions.drop_aside])
    }

    fn push(&mut self, actions: &Actions) -> Lookup {
        let Arrays {
            names, items, lengths, ..
        } = self.arrays;
        let longer = (0..ITEMS).map(|length| (lengths.at(length), [items.at(length), lengths.at(length + 1)]));
        let longer = self.gsub.replace("longer", longer.collect::<Vec<_>>());
        let full = self.raise_from_array(Panic::TooMany);
        let push = self.gsub.rules(
            "push item",
            None,
            vec![rule![lengths.range(0..ITEMS)].run(0, longer).run(0, actions.pull)],
        );
        let rules = vec![
            rule![names, lengths.at(ITEMS)].run(1, full),
            rule![names, lengths].run(1, push),
        ];
        self.gsub.rules("push", Some(lengths.into()), rules)
    }

    /// Makes as many copies of the only item as the accumulator says.
    fn copies(&mut self) -> Lookup {
        let Arrays {
            names, items, lengths, ..
        } = self.arrays;
        let (acc, var, delete) = (self.cells.acc, self.cells.var, self.cells.delete);
        let label: Set = items.at(0).into();
        let after = set![items, lengths];
        let copy: Vec<_> = var
            .small
            .iter()
            .map(|value| (value, [value, items.at(0), value]))
            .collect();
        let copy = self.gsub.replace("copy item", copy);
        let mut copies: Vec<Lookup> = Vec::new();
        for last in 1..ITEMS {
            let first = last.saturating_sub(AT_ONCE).max(1);
            let rule = rule![label, var.small, after];
            let rule = (first..=last)
                .rev()
                .fold(rule, |rule, index| rule.run(1, copy).run(2, self.cells.add[index]));
            let rule = if first > 1 {
                rule.run(0, copies[first - 2])
            } else {
                rule
            };
            copies.push(self.gsub.rules("copies", None, vec![rule]));
        }

        let one: Set = lengths.at(1).into();
        let rules = (2..=ITEMS)
            .map(|count| rule![one, acc.small.at(count)].run(0, self.cells.add[count - 1]))
            .collect();
        let set_length = self.gsub.rules("length from value", Some(acc.first()), rules);
        let set_length = self.gsub.rules(
            "length of copies",
            None,
            vec![rule![label, var.small, one].run(2, set_length)],
        );
        let zero = self.change_to("no items", one.clone(), lengths.at(0));
        let empty = rule![label, var.small, one].run(2, zero).run(1, delete).run(0, delete);
        let empty = self.gsub.rules("empty", None, vec![empty]);
        let too_many = self.raise_from_array(Panic::TooMany);
        let mut rules = vec![
            rule![label, acc.small.at(0)].run(0, empty),
            rule![label, acc.small.at(1)],
        ];
        for count in 2..=ITEMS {
            rules.push(
                rule![label, acc.small.at(count)]
                    .run(0, set_length)
                    .run(0, copies[count - 2]),
            );
        }
        rules.push(rule![label, acc.first()].run(0, too_many));
        let by_count = self.gsub.rules("fill by count", Some(acc.first()), rules);
        let wide = rule![label, var.top].run(0, too_many);
        let either = self
            .gsub
            .rules("fill either", None, vec![wide, rule![label].run(0, by_count)]);
        self.gsub
            .rules("fill", Some(label.clone()), vec![rule![names, label].run(1, either)])
    }

    fn swap_items(&mut self, actions: &Actions) -> Lookup {
        let Arrays {
            items, selected, aside, ..
        } = self.arrays;
        let acc = self.cells.acc;
        let any = set![selected[0], selected[1]];
        let zero = self.change_to("first label", any.clone(), items.at(0));
        let mut become_index = |indexes: Family, filter: Set| {
            let rules = (0..ITEMS)
                .map(|index| rule![any, indexes.at(index)].run(0, zero).run(0, self.cells.add[index]))
                .collect();
            self.gsub.rules("change label", Some(filter), rules)
        };
        let from_value = become_index(acc.small, acc.first());
        let from_aside = become_index(aside, aside.into());
        let set_first = self.gsub.shift(
            "first of two",
            vec![(selected[0].into(), selected[0].distance_to(selected[1]))],
        );
        let set_first = self.at_selected(0, set_first);
        let change_first = self.at_selected(1, from_value);
        let change_second = self.at_selected(0, from_aside);
        let steps = [
            actions.find_by_aside,
            set_first,
            actions.find_by_value,
            change_first,
            change_second,
            actions.drop_aside,
        ];
        self.sequence("swap", &steps)
    }

    fn length(&mut self) -> Lookup {
        let Arrays { names, lengths, .. } = self.arrays;
        let small = self.cells.var.small;
        let to_value = self
            .gsub
            .shift("length to value", vec![(lengths.into(), lengths.distance_to(small))]);
        let back = self.gsub.shift(
            "value to length",
            vec![(small.range(0..ITEMS + 1), small.distance_to(lengths))],
        );
        let rule = rule![names, lengths]
            .run(1, to_value)
            .run(1, self.cells.load)
            .run(1, back);
        self.gsub.rules("length", Some(lengths.into()), vec![rule])
    }

    fn has_item(&mut self) -> Lookup {
        let Arrays { names, lengths, .. } = self.arrays;
        let acc = self.cells.acc;
        let [yes, no] =
            [TRUE, FALSE].map(|value| self.change_to("has item", acc.small.range(0..1000), acc.special(value)));
        let mut rules: Vec<Rule> = (1..=ITEMS)
            .map(|length| rule![lengths.at(length), acc.small.range(0..length)].run(1, yes))
            .collect();
        rules.push(rule![lengths, acc.small.range(0..1000)].run(1, no));
        let compare = self.gsub.rules("compare to length", Some(acc.first()), rules);
        self.gsub.rules(
            "has item",
            Some(lengths.into()),
            vec![rule![names, lengths].run(1, compare)],
        )
    }

    /// Puts the accumulator aside as an index. Starts at the instruction, and `Vm` sees to it that there was no panic.
    pub(super) fn put_aside(&mut self) -> Lookup {
        let (acc, head) = (self.cells.acc, self.cells.acc_head);
        let bounds = self.cells.raise(self.gsub, Panic::Bounds);
        let types = self.cells.raise(self.gsub, Panic::Types);
        let space = self.insert_before("space for index", head, self.arrays.aside.at(0));
        let mut rules = vec![rule![head, acc.small.at(0)].run(0, space)];
        rules.extend((1..ITEMS).map(|index| {
            rule![head, acc.small.at(index)]
                .run(0, space)
                .run(0, self.cells.add[index])
        }));
        rules.push(rule![head, acc.any_special()].run(0, types));
        rules.push(rule![head].run(0, bounds));
        self.gsub.rules("put index aside", None, rules)
    }
}
