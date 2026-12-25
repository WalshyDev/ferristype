//! Puts the parts together: text goes in, and what the program printed comes out.

use crate::cells::{Cells, Panic, panic_index};
use crate::compiler::Compiler;
use crate::glyphs::Glyphs;
use crate::lexer::{Lexer, Token};
use crate::otl::{Gsub, Rule};
use crate::output::Output;
use crate::set::{Glyph, Set};
use crate::text::Text;
use crate::vm::{Code, Vm};
use crate::{rule, set};

/// How many times the machine goes over the line. Each of these costs a little even when the program is over, and in Safari
/// that adds up.
pub const SWEEPS: usize = 30;
/// How many of those are quick ones, which take a few turns of each loop. The others take over a thousand turns.
const NEAR_SWEEPS: usize = 10;

pub struct Machine {
    pub glyphs: Glyphs,
    pub gsub: Gsub,
    pub text: Text,
    #[cfg(test)]
    pub vm: Vm,
    pub lexer: Lexer,
    pub output: Output,
}

impl Machine {
    pub fn new() -> Self {
        let mut glyphs = Glyphs::default();
        let mut gsub = Gsub::default();
        glyphs.base("missing");
        let text = Text::new(&mut glyphs, &mut gsub);
        let cells = Cells::new(&mut glyphs, &mut gsub);
        let vm = Vm::new(&mut glyphs, &mut gsub, &cells);
        let lexer = Lexer::new(&mut glyphs, &mut gsub, &cells, &text, vm.entry);
        let compiler = Compiler::new(&mut glyphs, &mut gsub, &cells, &lexer, &vm);

        let stop = Output::stop(&mut glyphs);
        let wall = glyphs.mark("wall");
        boot(&mut gsub, &cells, &vm, &lexer, &compiler, [wall, stop]);
        gsub.build_wall(wall, set![vm.lines, vm.cursor, vm.line, stop, cells.sum]);
        for sweep in 0..SWEEPS {
            if sweep == NEAR_SWEEPS {
                vm.clean_up(&mut gsub, &cells);
            }
            gsub.pass(if sweep < NEAR_SWEEPS { vm.run } else { vm.run_far });
        }
        let output = Output::new(&mut glyphs, &mut gsub, &cells, &vm, &lexer, &text, stop);
        cells.finish(
            &glyphs,
            &mut gsub,
            &set![lexer.addable, compiler.addable, vm.addable(), output.addable],
        );

        Self {
            glyphs,
            gsub,
            text,
            #[cfg(test)]
            vm,
            lexer,
            output,
        }
    }

    pub fn characters(&self) -> Vec<(char, Glyph)> {
        let plain = self.text.family(crate::text::Role::Plain);
        self.text.list().iter().copied().zip(plain.iter()).collect()
    }
}

/// Puts empty memory after the instructions, and starts the first one.
fn boot(gsub: &mut Gsub, cells: &Cells, vm: &Vm, lexer: &Lexer, compiler: &Compiler, [wall, stop]: [Glyph; 2]) {
    let pass = |gsub: &mut Gsub, name: &str, filter: Set, rules: Vec<Rule>| {
        let lookup = gsub.rules(name, Some(filter), rules);
        gsub.pass(lookup);
    };
    let table = gsub.replace(
        "no names",
        lexer.table().iter().map(|glyph| (glyph, [])).collect::<Vec<_>>(),
    );
    gsub.pass(table);

    let (entry, end, frame) = (vm.entry, lexer.end, vm.frames.at(0));
    let refusals = [
        (compiler.wrong(), Panic::Syntax),
        (compiler.immutable(), Panic::Immutable),
        (lexer.token(Token::TooLong), Panic::Strings),
        (lexer.token(Token::TooManyNames), Panic::Names),
    ];
    let after = [
        cells.acc_head,
        cells.acc.small.at(0),
        wall,
        vm.lines.at(0),
        vm.cursor,
        stop,
    ];
    let before = [cells.operand.at(0), frame];
    let memory = [&[vm.glyph(Code::Halt)], before.as_slice(), after.as_slice()].concat();
    let memory = gsub.replace("memory", [(end, memory)]);
    let mut rules: Vec<Rule> = Vec::new();
    for (refusal, panic) in refusals {
        let message = cells.panics.at(panic_index(panic));
        let failed = [&[vm.paused(), vm.glyph(Code::Halt), frame, message], after.as_slice()].concat();
        let failed = gsub.replace("memory of nothing", [(end, failed)]);
        rules.push(rule![end].back([refusal.into()]).run(0, failed));
    }
    rules.push(rule![end].run(0, memory));
    let errors: Set = refusals.iter().map(|&(refusal, _)| refusal).collect();
    pass(gsub, "boot", set![end, errors], rules);

    let rules = vec![rule![entry, errors], rule![entry].run(0, vm.start)];
    pass(gsub, "start", set![entry, errors, frame], rules);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cells::STRINGS;
    use crate::output::LONGEST;
    use crate::testing::Bench;
    use crate::vm::MAX_LINES;

    struct Runner {
        machine: Machine,
        bench: Bench,
    }

    impl Runner {
        fn new() -> Self {
            let machine = Machine::new();
            let bench = Bench::with_text(&machine.glyphs, &machine.gsub, &machine.characters());
            Self { machine, bench }
        }

        fn run(&self, program: &str) -> String {
            let Machine {
                glyphs,
                text,
                lexer,
                output,
                ..
            } = &self.machine;
            let (line, operations) = self.bench.run_text(program);
            println!(
                "{operations:>7} operations, {:>3} characters: {program}",
                program.chars().count()
            );
            if std::env::var("SHOW").is_ok_and(|wanted| program.contains(&wanted)) {
                println!("{}", self.bench.show(&line));
                self.bench.profile();
            }

            if line.contains(&lexer.out_of_fuel) {
                return "out of fuel".to_owned();
            }
            let mut lines: Vec<String> = Vec::new();
            for &glyph in &line {
                let last = lines.last_mut();
                if glyph == output.line {
                    lines.push(String::new());
                } else if let Some(at) = output.characters.iter().position(|other| other == glyph) {
                    last.expect("a line").push(text.list()[at]);
                } else if let Some(at) = output.messages.iter().position(|other| other == glyph) {
                    last.expect("a line").push_str(Panic::ALL[at].1);
                } else {
                    let is_step = set![output.drops, output.lefts].contains(glyph);
                    assert!(
                        is_step || !glyphs.is_mark(glyph),
                        "{} is left over in {program}",
                        glyphs.name(glyph)
                    );
                }
            }
            lines.reverse();
            lines.join("\n")
        }
    }

    /// Shows what the compiler makes of a program: PROGRAM="..." cargo test compiled -- --nocapture
    #[test]
    fn compiled() {
        let Ok(program) = std::env::var("PROGRAM") else { return };
        let mut machine = Machine::new();
        let passes: usize = std::env::var("PASSES").map_or(usize::MAX, |count| count.parse().expect("a number"));
        machine.gsub.keep_passes(passes, machine.vm.run);
        let bench = Bench::with_text(&machine.glyphs, &machine.gsub, &machine.characters());
        let (line, operations) = bench.run_text(&program);
        let marks = line.iter().filter(|&&glyph| machine.glyphs.is_mark(glyph));
        let shown: Vec<String> = marks
            .map(|&glyph| {
                machine
                    .vm
                    .describe(glyph)
                    .unwrap_or_else(|| machine.glyphs.name(glyph).to_owned())
            })
            .collect();
        println!("{}\n{} glyphs, {operations} operations", shown.join("  "), line.len());
    }

    #[test]
    fn programs_print_what_they_should() {
        let runner = Runner::new();
        let cases = [
            (r#"println!("Hello, world!");"#, "Hello, world!"),
            (r#"println!("{}", 1 + 2 * 3);"#, "7"),
            (r#"println!("{} {}", (1 + 2) * 3, 10 - 2 - 3);"#, "9 5"),
            (r#"let x = 5; println!("{x} and {}", x * x);"#, "5 and 25"),
            (r#"let mut x = 1; x += 1; x *= 10 - 3; println!("{x}");"#, "14"),
            (r#"for i in 1..=5 { println!("{}", i * i); }"#, "1\n4\n9\n16\n25"),
            (
                r#"let mut n = 3; while n > 0 { print!("{n} "); n -= 1; } println!("go");"#,
                "3 2 1 go",
            ),
            (
                r#"let a = -7; println!("{} {} {}", a / 2, a % 3, -(a + 2));"#,
                "-3 -1 5",
            ),
            (
                r#"let n = 4; if n % 2 == 0 && n > 3 { println!("yes"); } else { println!("no"); }"#,
                "yes",
            ),
            (
                r#"let v = if 1 > 2 { 10 } else if 2 > 3 { 20 } else { 30 }; println!("{v}");"#,
                "30",
            ),
            (
                r#"let mut i = 0; let r = loop { i += 1; if i == 7 { break i * 2; } }; println!("{r}");"#,
                "14",
            ),
            (
                r#"for i in 0..3 { for j in 0..3 { if j == i { continue; } print!("{i}{j} "); } } println!();"#,
                "01 02 10 12 20 21 ",
            ),
            (
                r#"fn main() { println!("{}", fact(10)); } fn fact(n: i32) -> i32 { if n <= 1 { return 1; } n * fact(n - 1) }"#,
                "3628800",
            ),
            (
                r#"fn add(a: i32, b: i32) -> i32 { a + b } println!("{}", add(1, add(2, 3)) * 2);"#,
                "12",
            ),
            (
                r#"fn fib(n: i32) -> i32 { if n < 2 { n } else { fib(n - 1) + fib(n - 2) } } println!("{}", fib(7));"#,
                "13",
            ),
            (
                r#"let s = "crab"; let b = 3 != 3; println!("{s} {b} {}", !b);"#,
                "crab false true",
            ),
            (
                r#"let x = 2147483647; println!("{}", x + 1);"#,
                "panicked: attempt to add with overflow",
            ),
            (r#"println!("{}", 1 +);"#, "error: not valid Rust, or not supported"),
            (
                r#"let x = 5; x = 6; println!("{x}");"#,
                "error[E0384]: cannot assign twice to immutable name",
            ),
            (r#"let x; let mut y = 1; y += 1; x = y; println!("{x}");"#, "2"),
            (r#"println!("{}", 1 2);"#, "error: not valid Rust, or not supported"),
            (r#"let a = 1000; let b = &a; println!("{}", *b - -a);"#, "2000"),
            (
                r#"for _ in 0..1500 { print!("ab \"x\" "); }"#,
                &r#"ab "x" "#.repeat(1500),
            ),
            (
                r#"let mut n = 999; loop { println!("{n} {{}}"); n *= 40; }"#,
                "999 {}\n39960 {}\n1598400 {}\n63936000 {}\npanicked: attempt to multiply with overflow",
            ),
            (r#"// nothing"#, ""),
            (
                &"abcdefghijklmnop"
                    .chars()
                    .map(|name| format!("let {name} = 1; print!(\"{{}}\", {name});"))
                    .collect::<String>(),
                &"1".repeat(16),
            ),
            (
                &"abcdefghijklmnopq"
                    .chars()
                    .map(|name| format!("let {name} = 1;"))
                    .collect::<String>(),
                "error: there is only room for 16 names",
            ),
            (
                r#"let p = 1798924006; println!("a"); let r = 7 % (p + p - p); println!("{r}");"#,
                "a\npanicked: attempt to add with overflow",
            ),
            (
                r#"loop { println!(); }"#,
                &("\n".repeat(MAX_LINES - 2) + "error: too many lines"),
            ),
            (&format!(r#"print!("{}");"#, "a".repeat(LONGEST)), &"a".repeat(LONGEST)),
            (
                &format!(r#"print!("{}");"#, "a".repeat(LONGEST + 1)),
                "error: too many strings, or one is too long",
            ),
            (&r#"print!("a");"#.repeat(STRINGS), &"a".repeat(STRINGS)),
            (
                &r#"print!("a");"#.repeat(STRINGS + 2),
                "error: too many strings, or one is too long",
            ),
            (
                r#"let mut t = [5, 3000, -9]; t[1] = 7; t[0] += t[1] * 2; println!("{} {} {} {}", t[0], t[1], t[2], t.len());"#,
                "19 7 -9 3",
            ),
            (
                r#"let mut v = Vec::new(); for i in 0..4 { v.push(i * i); } v.swap(0, 3); v.swap(1, 1); for x in v.iter() { print!("{x} "); }"#,
                "9 1 4 0 ",
            ),
            (
                r#"let mut s = [true; 40]; s[39] = false; let mut n = 0; for x in s { if x { n += 1; } } println!("{n} {}", s.len());"#,
                "39 40",
            ),
            (
                r#"let v: Vec<i32> = vec![1, 2, 3,]; println!("{}", v[v.len() - 1] + v[v[0]] - (v[0] - 5).abs());"#,
                "1",
            ),
            (
                r#"let t = [1, 2]; let i = 2; println!("{}", t[i]);"#,
                "panicked: index out of bounds",
            ),
            (
                r#"let (mut a, mut b) = (0, 1); while a < 50 { print!("{a} "); (a, b) = (b, a + b); }"#,
                "0 1 1 2 3 5 8 13 21 34 ",
            ),
            (r#"for a in [1, 2] { }"#, "error: not valid Rust, or not supported"),
            (
                r#"let mut t = [5, 3, 9, 1, 7]; for i in 1..t.len() { for j in 0..t.len() - i { if t[j] > t[j + 1] { t.swap(j, j + 1); } } } for x in t { println!("{x}"); }"#,
                "1\n3\n5\n7\n9",
            ),
            (
                r#"let mut n = 27; let mut s = 0; while n != 1 { n = if n % 2 == 0 { n / 2 } else { 3 * n + 1 }; s += 1; } println!("{s}");"#,
                "111",
            ),
            (r#"println!("{} {}", 1);"#, "error: not valid Rust, or not supported"),
            (
                r#"for i in 1..=15 { if i % 15 == 0 { println!("FizzBuzz"); } else if i % 3 == 0 { println!("Fizz"); } else if i % 5 == 0 { println!("Buzz"); } else { println!("{i}"); } }"#,
                "1\n2\nFizz\n4\nBuzz\nFizz\n7\n8\nFizz\nBuzz\n11\nFizz\n13\n14\nFizzBuzz",
            ),
        ];
        let failures: Vec<String> = cases
            .iter()
            .filter_map(|(program, wanted)| {
                let got = runner.run(program);
                (got != *wanted).then(|| format!("{program}\n  wanted {wanted:?}\n  got    {got:?}"))
            })
            .collect();
        assert!(
            failures.is_empty(),
            "{} wrong:\n{}",
            failures.len(),
            failures.join("\n")
        );
    }
}
