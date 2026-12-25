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
        let wall = cells.wall;
        boot(&mut gsub, &cells, &vm, &lexer, &compiler, [wall, stop]);
        gsub.build_wall(wall, set![vm.lines, vm.cursor, vm.line, vm.marks, stop, cells.sum]);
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
    let errors: Set = refusals.iter().map(|&(refusal, _)| refusal).collect();
    let mut rules: Vec<Rule> = Vec::new();
    for (refusal, panic) in refusals {
        let message = cells.panics.at(panic_index(panic));
        let failed = [&[vm.paused(), vm.glyph(Code::Halt), frame, message], after.as_slice()].concat();
        let failed = gsub.replace("memory of nothing", [(end, failed)]);
        rules.push(rule![refusal, end].run(1, failed));
    }
    pass(gsub, "boot after an error", set![end, errors], rules);
    let small = cells.var.small;
    let literals = gsub.shift("literals", vec![(small.into(), small.distance_to(cells.literal))]);
    gsub.pass(literals);
    gsub.pass(memory);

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
                } else if let Some(at) = output.letters.iter().position(|other| other == glyph) {
                    last.expect("a line").push(text.list()[at]);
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
            (r#"for a in [1, 2] 3 { }"#, "error: not valid Rust, or not supported"),
            (
                r#"let mut t = [5, 3, 9, 1, 7]; for i in 1..t.len() { for j in 0..t.len() - i { if t[j] > t[j + 1] { t.swap(j, j + 1); } } } for x in t { println!("{x}"); }"#,
                "1\n3\n5\n7\n9",
            ),
            (
                r#"let mut n = 27; let mut s = 0; while n != 1 { n = if n % 2 == 0 { n / 2 } else { 3 * n + 1 }; s += 1; } println!("{s}");"#,
                "111",
            ),
            (
                r#"let n = 2; match n { 1 => println!("one"), 2 => println!("two"), _ => println!("many"), }"#,
                "two",
            ),
            (
                r#"let n = 2; let s = match n { 1 => "one", _ => "many" }; println!("{s}");"#,
                "many",
            ),
            (
                r#"match 5 { 1 | 2 => print!("a"), 3..=9 => print!("b"), _ => {} }"#,
                "b",
            ),
            (
                r#"for i in -2..6 { let s = match i { -1 | 0 => 10, 1..3 => { let q = i * 2; q + 1 } 3 | 5000 => 7, n if n > 4 => n * 100, other => other - 1 }; print!("{s} "); }"#,
                "-3 10 10 3 5 7 3 500 ",
            ),
            (
                r#"let mut x = 0; for i in 0..5 { match i { 0 => continue, 3 => break, 1 => x += 5, _ => { x *= 2; } } print!("{x} "); }"#,
                "5 10 ",
            ),
            (
                r#"fn f(n: i32) -> i32 { match n { 0 => 0, 1 => 1, _ => f(n - 1) + f(n - 2) } } println!("{}", f(8));"#,
                "21",
            ),
            (
                r#"fn f(n: i32) -> i32 { match n % 3 { 0 => return 5, 1 => match n { 1 => 11, 4 => 44, _ => 0 }, _ => 9 } } for i in 0..6 { print!("{} ", f(i)); }"#,
                "5 11 9 5 44 9 ",
            ),
            (
                r#"for i in 1..=15 { match i % 15 { 0 => println!("FizzBuzz"), 3 | 6 | 9 | 12 => println!("Fizz"), 5 | 10 => println!("Buzz"), _ => println!("{i}") } }"#,
                "1\n2\nFizz\n4\nBuzz\nFizz\n7\n8\nFizz\nBuzz\n11\nFizz\n13\n14\nFizzBuzz",
            ),
            (
                r#"let b = 3 > 2; match b { true => print!("y"), false => print!("n") }"#,
                "y",
            ),
            (
                r#"let x = 4; match x { _ if x > 5 => print!("big"), _ if x > 3 => print!("mid"), _ => print!("small") }"#,
                "mid",
            ),
            (
                r#"let x = 1; match x { 1 if x > 5 => print!("a"), _ => print!("b") }"#,
                "error: not valid Rust, or not supported",
            ),
            (
                r#"let x = 70000; let y = match x { 0 => 1, 1000..=99999 => if x > 5 { 3 } else { 4 }, _ => 2 } + 1; print!("{y}");"#,
                "4",
            ),
            (r#"let t = (1, 2); print!("{} {}", t.1, t.0 + 5);"#, "2 6"),
            (
                r#"let mut t = (1, 2, -7); t.1 += 5; t.0 = t.2; print!("{} {} {}", t.0, t.1, t.2);"#,
                "-7 7 -7",
            ),
            (
                r#"let t = (1 + 2) * 3; let (a, b) = (t, 4); print!("{t}{a}{b}");"#,
                "994",
            ),
            (
                r#"for mut i in 1..3 { i *= 2; print!("{i}"); }"#,
                "error: not valid Rust, or not supported",
            ),
            (
                r#"let mut n = 5; loop { n = match n { 1 => break, m if m % 2 == 0 => m / 2, m => 3 * m + 1 }; print!("{n} "); }"#,
                "16 8 4 2 1 ",
            ),
            (
                r#"let x = 1; if x == 1 { match x { 1 => print!("a"), _ => print!("b") } } else { print!("c"); }"#,
                "a",
            ),
            (
                r#"let x = 3; if x == 1 { print!("q"); } match x { 1 => print!("a"), 2 => {} _ => print!("b") } if x == 3 { print!("z"); } else { print!("c"); }"#,
                "bz",
            ),
            (
                r#"print!("{}", match 1 { 1 => 2, _ => 3 });"#,
                "error: not valid Rust, or not supported",
            ),
            (
                r#"let a = 3; print!("{} {} {}", a.min(5), a.max(5), (a + 4).min(a * 2 - 1).max(2));"#,
                "3 5 5",
            ),
            (
                r#"let a = 3; let b = 10 - a.max(4) * 2 + a.pow(3) - 1.min(2); print!("{b}");"#,
                "28",
            ),
            (
                r#"print!("{} {} {}", 2i32.pow(10), 7.pow(0), (1 + 1).pow(2 + 1) * 2);"#,
                "1024 1 16",
            ),
            (
                r#"let v = vec![1, 2]; let w: Vec<i32> = Vec::new(); print!("{} {} {}", v.is_empty(), w.is_empty(), !v.is_empty());"#,
                "false true true",
            ),
            (
                r#"for i in (0..3).rev() { print!("{i} "); } for i in (1..=3).rev() { print!("{i} "); } for i in (3..3).rev() { print!("x"); }"#,
                "2 1 0 3 2 1 ",
            ),
            (
                r#"for i in (0..6).step_by(2) { print!("{i} "); } for i in (0..=6).step_by(3) { print!("{i} "); } for i in (0..7).step_by(3) { print!("{i} "); }"#,
                "0 2 4 0 3 6 0 3 6 ",
            ),
            (
                r#"let p = 4; let n = 20; for i in (p * p..=n + 4).step_by(p) { print!("{i} "); } for i in (0..10).rev().step_by(p) { print!("{i} "); }"#,
                "16 20 24 9 5 1 ",
            ),
            (
                r#"for i in (0..10).step_by(2) { if i == 4 { continue; } if i == 8 { break; } for j in (0..2).rev() { print!("{i}{j} "); } }"#,
                "01 00 21 20 61 60 ",
            ),
            (
                r#"let v = [5, 6, 7]; for (i, x) in v.iter().enumerate() { if i == 1 { continue; } print!("{i}:{x} "); }"#,
                "0:5 2:7 ",
            ),
            (
                r#"let v = vec![1, 2, 3]; let s: i32 = v.iter().sum(); print!("{s} {} {}", v.iter().sum::<i32>() * 2, 10 - v.iter().sum::<i32>());"#,
                "6 12 4",
            ),
            (
                r#"let v = [4, 5]; print!("{} {} {}", v.contains(&5), v.contains(&(2 + 1)), v.contains(&4) && !v.contains(&9));"#,
                "true false true",
            ),
            (
                r#"for i in [3, 5] { print!("{i}"); } for i in vec![7, 8, 9] { for j in [1, i] { print!(" {i}{j}"); } }"#,
                "35 71 77 81 88 91 99",
            ),
            (
                r#"let q = 1; print!("{} {}", i32::MAX, i32::MIN); let mut best = i32::MIN; for x in [3, 9, -2] { best = best.max(x); } print!(" {best}");"#,
                "2147483647 -2147483648 9",
            ),
            (
                r#"let mut lo = i32::MAX; for x in &[3, 9, -2] { if x < lo { lo = x; } } print!("{lo}");"#,
                "-2",
            ),
            (
                r#"fn f(a: i32, b: i32) -> i32 { a.max(b) } print!("{}", f(1, 2).min(f(5, 3)));"#,
                "2",
            ),
            (
                r#"let (a, b) = (3, 4); let (a, b) = (b.min(1), a.max(9)); print!("{a} {b}");"#,
                "1 9",
            ),
            (
                r#"let mut x = 1; x += 2.max(3); x *= x.min(3).pow(2); print!("{x}");"#,
                "36",
            ),
            (
                r#"let v = [1]; print!("{}", 5.is_empty());"#,
                "error: not valid Rust, or not supported",
            ),
            (
                r#"for i in (0..5).step_by(1 + 1) { }"#,
                "error: not valid Rust, or not supported",
            ),
            (
                r#"let mut x = -1; x += 1; print!("{} {}", x == 0, x); if x == 0 { print!("zero"); }"#,
                "true 0zero",
            ),
            (
                r#"print!("{}", 10i32.pow(10));"#,
                "panicked: attempt to multiply with overflow",
            ),
            (
                r#"print!("{:>4}|{:<4}|{:4}|{:04}|{:4}|", 7, 7, 7, 7, "ab");"#,
                r#"   7|7   |   7|0007|ab  |"#,
            ),
            (
                r#"print!("{:>4}|{:<4}|{:4}|{:04}|", -57, -57, -57, -57);"#,
                r#" -57|-57 | -57|-057|"#,
            ),
            (
                r#"print!("{:>3}|{:<3}|{:3}|{:03}|{:>2}|{:<2}|", -57, -57, -57, -57, 12345, -12345);"#,
                r#"-57|-57|-57|-57|12345|-12345|"#,
            ),
            (
                r#"let x = 1234; let s = "crab"; print!("{x:>8}|{x:<12}|{s:>6}|{s:12}|{x}|{s:?}");"#,
                r#"    1234|1234        |  crab|crab        |1234|"crab""#,
            ),
            (r#"print!("{:?} {:?} {}", "a b", 5, "c");"#, r#""a b" 5 c"#),
            (
                r#"let v = vec![1, 22, -3]; print!("{:?} {v:?}", v);"#,
                r#"[1, 22, -3] [1, 22, -3]"#,
            ),
            (
                r#"let v: Vec<i32> = Vec::new(); let w = ["a", "bc"]; let b = [true]; print!("{:?}{:?}{b:?}", v, w);"#,
                r#"[]["a", "bc"][true]"#,
            ),
            (r#"let t = (1, "x", false); println!("{:?}", t);"#, r#"(1, "x", false)"#),
            (
                r#"for x in [1, 2] { print!("{:?} {x:?},", x); } let v = [4]; let v = v[0]; print!("{v:?}");"#,
                r#"1 1,2 2,4"#,
            ),
            (
                r#"for i in 1..4 { for j in 1..4 { print!("{:4}", i * j * 7); } println!(); }"#,
                "   7  14  21\n  14  28  42\n  21  42  63",
            ),
            (
                r#"print!("{:>10}|{:<10}|{:010}|", 1000000, 20000, -300);"#,
                r#"   1000000|20000     |-000000300|"#,
            ),
            (
                r#"print!("{:6}|{:>6}|{:<6}|", true, false, 1 == 1);"#,
                r#"true  | false|true  |"#,
            ),
            (r#"print!("{:>21}", 5);"#, r#"error: not valid Rust, or not supported"#),
            (r#"print!("a{:>3}b{}c{:<3}d", 1, 2, 3);"#, r#"a  1b2c3  d"#),
            (r#"let x4 = 5; print!("{x4:>3}{x4}");"#, r#"  55"#),
            (
                r#"let n = 2147483647; print!("{n:>12}|{:<12}|{:>5}", n, 999);"#,
                r#"  2147483647|2147483647  |  999"#,
            ),
            (
                r#"let s = "ab"; print!("{} {} {}", s == "ab", s == "ac", s != "ab");"#,
                r#"true false false"#,
            ),
            (
                r#"let a = "x"; let b = "x"; let c = "y"; let d = "x"; print!("{a}{b}{c}{d} {} {} {}", a == b, b == c, a == d);"#,
                r#"xxyx true false true"#,
            ),
            (
                r#"let s = "the quick brown fox jumps over"; print!("{} {}", s == "the quick brown fox jumps over", s == "the quick brown fix jumps over");"#,
                r#"true false"#,
            ),
            (
                r#"let s = "two"; match s { "one" => print!("1"), "two" | "three" => print!("23"), _ => print!("?") }"#,
                r#"23"#,
            ),
            (
                r#"let v = ["red", "green", "red"]; let mut n = 0; for x in v { if x == "red" { n += 1; } } print!("{n} {}", v.contains(&"green"));"#,
                r#"2 true"#,
            ),
            (
                r#"fn f(s: &str) -> i32 { if s == "add" { 1 } else if s == "sub" { 2 } else { 3 } } print!("{}{}{}{}", f("sub"), f("add"), f("mul"), f("sub"));"#,
                r#"2132"#,
            ),
            (
                r#"let a = "a \"q\""; print!("{} {a}", a == "a \"q\"");"#,
                r#"true a "q""#,
            ),
            (
                r#"print!("a"); print!("a"); let a = "a"; print!("a{a}"); print!("{}", "a" == a);"#,
                r#"aaaatrue"#,
            ),
            (
                r#"let abc = 1; let s = "abc"; let bcd = 2; print!("{abc}{bcd}{}", s == "abc");"#,
                r#"12true"#,
            ),
            (
                r#"let s = "ab"; print!("{}", s == "ba"); print!("{}", "a" == "aa");"#,
                r#"falsefalse"#,
            ),
            (
                r#"let s = "ab"; print!("{}", s == 1);"#,
                r#"error[E0308]: mismatched types"#,
            ),
            (r#"let a = 1; { let a = 2; print!("{a}"); } print!("{a}");"#, r#"21"#),
            (
                r#"let a = 1; for i in 0..2 { let a = a + 1; print!("{a}{i}"); } print!("{a}");"#,
                r#"20211"#,
            ),
            (
                r#"let a = 1; if a == 1 { let a = 5; let a = a * 2; print!("{a} "); } let a = a + 7; print!("{a}");"#,
                r#"10 8"#,
            ),
            (
                r#"let i = 9; for i in 0..i - 6 { print!("{i}"); } print!("{i}");"#,
                r#"0129"#,
            ),
            (
                r#"let mut s = 0; for i in 0..3 { let s = i * 10; print!("{s} "); } s += 1; print!("{s}");"#,
                r#"0 10 20 1"#,
            ),
            (
                r#"let s = 0; { let mut s = 5; s += 1; print!("{s}"); } s += 1;"#,
                r#"error[E0384]: cannot assign twice to immutable name"#,
            ),
            (
                r#"fn f(a: i32) -> i32 { let b = 3; if a > 1 { let a = a * 2; let b = a + 1; return b; } a + b } print!("{} {}", f(1), f(5));"#,
                r#"4 11"#,
            ),
            (
                r#"let (a, b) = (1, 2); { let (b, a) = (a + 5, b + 5); print!("{a}{b} "); } print!("{a}{b}");"#,
                r#"76 12"#,
            ),
            (
                r#"let x = 1; { let x = 2; { let x = 3; print!("{x}"); } print!("{x}"); }"#,
                r#"error: not valid Rust, or not supported"#,
            ),
            (
                r#"let v = [1, 2, 3]; for i in 0..2 { let v = [7, i]; print!("{} {} {} ", v.len(), v[1], v.iter().sum::<i32>()); } print!("{}", v.len());"#,
                r#"2 0 7 2 1 8 3"#,
            ),
            (
                r#"let x = 1; let y = { let x = 5; x * x }; print!("{x} {y}");"#,
                r#"1 25"#,
            ),
            (
                r#"let x = 4; { let x = 7; match x { 7 => print!("seven"), _ => print!("no") } } match x { 4 => print!("four"), _ => print!("no") }"#,
                r#"sevenfour"#,
            ),
            (
                r#"let v = [4, 5]; let x = 1; for (i, x) in v.iter().enumerate() { print!("{i}{x} "); } for x in v { print!("{x} "); } for x in [8] { print!("{x} "); } print!("{x}");"#,
                r#"04 15 4 5 8 1"#,
            ),
            (
                r#"let mut n = 3; while n > 0 { let m = n * 2; n -= 1; let n = m; print!("{n} "); } print!("{n}");"#,
                r#"6 4 2 0"#,
            ),
            (
                r#"fn main() { let t = 1; for i in 0..2 { let t = i; g(t); } print!("{t}"); } fn g(t: i32) { if t == 0 { let t = 9; print!("{t}"); } print!("{t} "); }"#,
                r#"90 1 1"#,
            ),
            (r#"let x; { let x = 3; print!("{x}"); } x = 4; print!("{x}");"#, r#"34"#),
            (
                r#"let (a, b) = (1, 2); a = 3;"#,
                r#"error[E0384]: cannot assign twice to immutable name"#,
            ),
            (
                r#"let mut a = 1; { let mut a = 7; a += 1; a *= 2; a = a + 1; let c = a.max(3).pow(1); print!("{a} {c} {a:?} {a:>4} "); } a += 1; print!("{a}");"#,
                r#"17 17 17   17 2"#,
            ),
            (
                r#"for a in 0..2 { let x = a; print!("{x}"); } for b in 0..2 { for c in 0..2 { let x = b + c; print!("{x}"); } }"#,
                r#"010112"#,
            ),
            (
                r#"fn main() { for a in 0..1 { let x = 5; for b in 0..2 { let x = b; print!("{x}"); } print!("{x}"); } }"#,
                r#"015"#,
            ),
            (
                r#"let a=1;let b=2;let c=3;let d=4;let e=5;let f=6;let g=7;let h=8;let i=9;let j=10;let k=11;let l=12;let m=13;let n=14;let o=15;let p=16; { let q = 1; }"#,
                r#"error: there is only room for 16 names"#,
            ),
            (
                r#"for a in 0..1 { if a == 0 { let x = 1; print!("{x}"); } let x = 4; if a == 0 { let x = 2; print!("{x}"); } print!("{x}"); }"#,
                r#"124"#,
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
