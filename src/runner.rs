//! Runs programs with the finished font, and reads what it shows.

use std::collections::BTreeMap;

use shaper::{Budget, Font};

use crate::cells::Panic;
use crate::font;
use crate::machine::Machine;
use crate::output::LINE_HEIGHT;
use crate::set::Glyph;

pub struct Runner {
    font: Font,
    lookup_names: Vec<String>,
    /// What each glyph that can be printed says.
    shown: BTreeMap<u32, String>,
    out_of_fuel: u32,
}

pub struct Ran {
    pub output: String,
    pub operations: i32,
}

impl Runner {
    pub fn new() -> Self {
        let machine = Machine::new();
        let built = font::build(&machine);
        let output = &machine.output;
        let characters = output
            .characters
            .iter()
            .zip(machine.text.list().iter().map(char::to_string));
        let messages = output
            .messages
            .iter()
            .zip(Panic::ALL.iter().map(|(_, message)| (*message).to_owned()));
        let id = |glyph: Glyph| u32::from(glyph);

        Self {
            font: Font::new(&built.ttf),
            lookup_names: built.lookup_names,
            shown: characters
                .chain(messages)
                .map(|(glyph, text)| (id(glyph), text))
                .collect(),
            out_of_fuel: id(machine.lexer.out_of_fuel),
        }
    }

    /// Runs a program with as much fuel as it needs.
    pub fn run(&self, program: &str) -> Ran {
        self.run_with(program, Budget::Unlimited)
    }

    /// Reads the output by where it is on the page, which also checks that it is in the right place.
    pub fn run_with(&self, program: &str, budget: Budget) -> Ran {
        let shaped = self.font.shape(program, budget);
        let mut pen = 0;
        let mut lines: BTreeMap<i32, BTreeMap<i32, &str>> = BTreeMap::new();
        let ran_out = shaped.glyphs.iter().any(|glyph| glyph.id == self.out_of_fuel);
        for glyph in &shaped.glyphs {
            if ran_out {
                return Ran {
                    output: "error: out of fuel".to_owned(),
                    operations: shaped.operations,
                };
            }
            if let Some(shown) = self.shown.get(&glyph.id) {
                let line = lines.entry(-glyph.y_offset / i32::from(LINE_HEIGHT)).or_default();
                line.insert(pen + glyph.x_offset, shown);
            }
            pen += glyph.x_advance;
        }

        let starts: Vec<i32> = lines.values().filter_map(|line| line.keys().next().copied()).collect();
        assert!(
            starts.iter().all(|&start| start == 0),
            "lines start at {starts:?} for {program}"
        );
        let last = lines.keys().next_back().copied().unwrap_or(0);
        let lines = (1..=last).map(|line| {
            lines
                .get(&line)
                .into_iter()
                .flat_map(BTreeMap::values)
                .copied()
                .collect()
        });
        Ran {
            output: lines.collect::<Vec<String>>().join("\n"),
            operations: shaped.operations,
        }
    }

    pub fn font(&self) -> &Font {
        &self.font
    }

    /// Prints where the operations of the last program went, by lookup.
    pub fn profile(&self) {
        let mut by_name: BTreeMap<&str, (i32, i32)> = BTreeMap::new();
        for cost in shaper::costs() {
            let entry = by_name
                .entry(self.lookup_names.get(cost.lookup).map_or("positioning", String::as_str))
                .or_default();
            *entry = (entry.0 + cost.operations, entry.1 + cost.calls);
        }
        let mut rows: Vec<_> = by_name.into_iter().collect();
        rows.sort_by_key(|(_, (operations, _))| -operations);
        for (name, (operations, calls)) in rows.into_iter().take(40) {
            println!("{operations:>8} in {calls:>5} calls of {name}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A line that is too short says so and shows nothing else, and one that is long enough shows everything. Only
    /// running out while the output is placed is different, because a font cannot do anything after that.
    #[test]
    fn nothing_shows_without_enough_fuel() {
        let runner = Runner::new();
        for program in [
            r#"for i in 0..400 { println!("{}", i * i * i); }"#,
            r#"for i in 0..400 { println!("{i} ab"); }"#,
            r#"for i in 0..500 { print!("ab"); }"#,
        ] {
            let (mut too_short, mut enough) = (0, 0);
            // every spare character costs a little too, so the exact length is somewhere after this one
            let needed = shaper::line_length(runner.run(program).operations) as usize;
            for length in (program.len()..200)
                .step_by(4)
                .chain((needed..needed * 5 / 4).step_by(3))
            {
                let line = format!("{program:<length$}");
                let shaped = runner.font.shape(&line, Budget::Browser);
                if shaped.glyphs.iter().any(|glyph| glyph.id == runner.out_of_fuel) {
                    let shown = shaped
                        .glyphs
                        .iter()
                        .filter(|glyph| runner.shown.contains_key(&glyph.id))
                        .count();
                    assert_eq!(shown, 0, "glyphs show in {length} characters of {program}");
                    too_short += 1;
                }

                let wanted = runner.run(&line);
                if shaper::budget(length) >= wanted.operations {
                    let got = runner.run_with(&line, Budget::Browser);
                    assert_eq!(got.output, wanted.output, "in {length} characters of {program}");
                    enough += 1;
                }
            }
            assert!(
                too_short > 0 && enough > 0,
                "{program}: {too_short} are too short, {enough} are not"
            );
        }
    }

    /// Everything on the site and in the README has to work, with the fuel that a browser gives it.
    #[test]
    fn documented_programs_work() {
        let runner = Runner::new();
        let site = [include_str!("../site/index.html"), include_str!("../site/play.html")].concat();
        let marked = |start: &str, end: &str| -> Vec<String> {
            let parts = site.split(start).skip(1).filter_map(|part| part.split_once('>'));
            let text = parts.map(|(_, text)| text.split(end).next().unwrap_or_default());
            text.map(|text| text.replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&"))
                .collect()
        };
        let readme = include_str!("../README.md").split("```rust\n").skip(1);
        let readme = readme.filter_map(|part| part.split('\n').next()).map(str::to_owned);
        let programs: Vec<String> = marked("<pre class=\"program\"", "</pre>")
            .into_iter()
            .chain(readme)
            .collect();
        assert!(programs.len() > 8, "only found {programs:?}");

        for program in programs {
            let output = runner.run_with(&program, Budget::Browser).output;
            println!("{program}\n{output}\n");
            let is_meant_to_fail = program.contains("big + 1") || program.starts_with("let crabs = 1; crabs = 2");
            assert!(!output.is_empty(), "{program} prints nothing");
            assert!(!output.contains("out of fuel"), "{program} runs out of fuel");
            assert_eq!(
                output.contains("error") || output.contains("panicked"),
                is_meant_to_fail,
                "{program}: {output}"
            );
        }
        for heading in marked("<h1", "</h1>").into_iter().chain(marked("<h2", "</h2>")) {
            assert_eq!(
                runner.run_with(&heading, Budget::Browser).output,
                "",
                "{heading} is not only a comment"
            );
        }
    }

    /// A program on the site that a script writes numbers into.
    fn game(page: &str) -> String {
        let (_, program) = page.split_once("<pre").expect("the game is on the page");
        let (_, program) = program.split_once('>').expect("the tag ends");
        let program = program.split("</pre>").next().unwrap_or_default().trim_end();
        program.replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&")
    }

    /// Chrome moves output out of sight when its program is wider than 16,384 px, and the games are 14 px high.
    const WIDEST: usize = 16_384 * 10 / 84;

    /// `play.js` gives the program this much space, and a font cannot do anything about a game that needs more.
    #[test]
    fn games_have_enough_fuel() {
        let program = game(include_str!("../site/play.html"));
        let turns = "[203, 302, 204]";
        assert!(program.contains(turns));

        let zigzag = [201, 302, 403, 302].repeat(32);
        let long = [zigzag.as_slice(), &[299, 399, 299, 225]].concat()[4..].to_vec();
        let short = vec![201];
        let runner = Runner::new();
        for game in [zigzag, long, short] {
            let steps: usize = game.iter().map(|turn| turn % 100).sum();
            let length = 1000 + 11 * steps + 52 * game.len();
            let code = program.replace(turns, &format!("{game:?}"));
            assert!(code.chars().count() <= WIDEST);
            let line = format!("{code:<length$}");
            let output = runner.run_with(&line, Budget::Browser).output;
            assert!(
                output.contains(&format!("{} steps left", 600 - steps as i32)),
                "{output}"
            );
        }
    }

    /// The same for `maze.js`, on the way to the door and in as many steps as it allows.
    #[test]
    fn the_maze_has_enough_fuel() {
        let program = game(include_str!("../site/maze.html"));
        let moves = "[101]";
        assert!(program.contains(moves));

        let way_out = vec![
            108, 304, 108, 304, 108, 404, 108, 404, 116, 404, 108, 304, 108, 304, 108, 404, 108,
        ];
        let wander = [103, 302, 102, 403].repeat(25);
        let runner = Runner::new();
        for (walk, sees) in [(vec![101], "▒"), (way_out, "you found the way out"), (wander, "·")] {
            let steps: usize = walk.iter().map(|part| part % 100).sum();
            let length = 8400 + 22 * steps + 20 * walk.len();
            let code = program.replace(moves, &format!("{walk:?}"));
            assert!(code.chars().count() <= WIDEST);
            let line = format!("{code:<length$}");
            let output = runner.run_with(&line, Budget::Browser).output;
            assert!(output.contains(sees), "{output}");
            assert!(output.lines().count() >= 15, "{output}");
        }
    }
}
