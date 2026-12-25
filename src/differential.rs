//! Runs random programs with the font and with the real compiler, and compares what they print.
//!
//!     PROGRAMS=2000 SEED=7 cargo test differential -- --nocapture

use std::fmt::Write;
use std::process::Command;
use std::{env, fs};

use crate::runner::Runner;
use crate::testing::Random;
use crate::vm::PARENS;

/// What comes between the outputs of two programs.
const SEPARATOR: &str = "\u{1}";
const NOT_SUPPORTED: &str = "error: not valid Rust, or not supported";
const TOO_MANY_NAMES: &str = "error: there is only room for 16 names";
const TOO_MANY_STRINGS: &str = "error: too many strings, or one is too long";
/// Prints to a string, and catches panics, for each program.
const HARNESS: &str = r#"
#![allow(warnings, arithmetic_overflow, unconditional_panic, unconditional_recursion)]
use std::cell::RefCell;
use std::fmt::Write;
thread_local!(static OUT: RefCell<String> = RefCell::new(String::new()));
macro_rules! print { ($($part:tt)*) => {{ let text = format!($($part)*); OUT.with(|out| out.borrow_mut().push_str(&text)); }} }
macro_rules! println { ($($part:tt)*) => {{ let text = format!($($part)*); OUT.with(|out| writeln!(out.borrow_mut(), "{text}").unwrap()); }} }
fn show(program: fn()) {
    let result = std::panic::catch_unwind(program);
    let mut out = OUT.with(|out| out.take());
    if let Err(panic) = result {
        if !out.is_empty() && !out.ends_with('\n') { out.push('\n'); }
        let text = panic.downcast_ref::<String>().cloned().or(panic.downcast_ref::<&str>().map(|text| text.to_string()));
        out += &format!("panicked: {}", text.unwrap());
    }
    std::print!("{}\u{1}", out.trim_end_matches('\n'));
}
"#;

/// How many blocks can be in each other.
const DEPTH: u32 = 2;

struct Writer {
    random: Random,
    /// Variables that can be used here, and whether they can change.
    names: Vec<(char, bool)>,
    next_name: u8,
    /// Which ones have another variable with the same name around the current block. Only one level of that works.
    shadows: Vec<char>,
    has_function: bool,
    has_array: bool,
    /// Conditions cannot have blocks in them.
    in_condition: bool,
    /// Rust goes through a copy of an array, and the font through the array, so it must not change meanwhile.
    in_array_loop: bool,
    program: String,
}

impl Writer {
    fn one_in(&mut self, count: u64) -> bool {
        self.random.below(count) == 0
    }

    fn pick<'a>(&mut self, from: &[&'a str]) -> &'a str {
        from[self.random.below(from.len() as u64) as usize]
    }

    fn number(&mut self) -> String {
        match self.random.below(12) {
            0 => self.random.below(2_147_483_648).to_string(),
            1 | 2 => self.random.below(100_000).to_string(),
            3 => self.random.below(1000).to_string(),
            _ => self.random.below(12).to_string(),
        }
    }

    fn name(&mut self) -> char {
        let at = self.random.below(self.names.len() as u64) as usize;
        self.names[at].0
    }

    fn integer(&mut self, depth: u32) -> String {
        if depth == 0 || self.one_in(4) {
            return if self.one_in(3) {
                self.number()
            } else {
                self.name().to_string()
            };
        }

        match self.random.below(18) {
            0 => format!("-{}", self.name()),
            1 => format!("-({})", self.integer(depth - 1)),
            2 => format!("({} - {}).abs()", self.name(), self.integer(depth - 1)),
            3 | 4 => format!("({})", self.integer(depth - 1)),
            5 if self.has_function => format!("f({}, {})", self.integer(depth - 1), self.integer(depth - 1)),
            6 if self.has_array => format!("t[({} + {}).abs() as usize % 4]", self.name(), self.integer(depth - 1)),
            7 if self.has_array => format!("t[{}]", self.random.below(4)),
            8 if !self.in_condition => {
                format!(
                    "if {} {{ {} }} else {{ {} }}",
                    self.truth(1),
                    self.integer(1),
                    self.integer(1)
                )
                .replacen("if", "(if", 1)
                    + ")"
            }
            9 => format!("{}.pow({})", self.name(), self.random.below(4)),
            10 => {
                let method = self.pick(&["min", "max"]);
                format!("{}.{method}({})", self.name(), self.integer(depth - 1))
            }
            _ => {
                let operator = self.pick(&["+", "+", "-", "-", "*", "/", "%"]);
                format!("{} {operator} {}", self.integer(depth - 1), self.integer(depth - 1))
            }
        }
    }

    fn truth(&mut self, depth: u32) -> String {
        if depth > 0 && self.one_in(3) {
            let operator = self.pick(&["&&", "||"]);
            return match self.random.below(3) {
                0 => format!("!({})", self.truth(depth - 1)),
                1 => format!("({}) {operator} {}", self.truth(depth - 1), self.truth(depth - 1)),
                _ => format!("{} {operator} {}", self.truth(depth - 1), self.truth(depth - 1)),
            };
        }

        if self.one_in(10) {
            let texts = ["\"a\"", "\"b\"", "\"ab\""];
            let operator = self.pick(&["==", "!="]);
            return format!("{} {operator} {}", self.pick(&texts), self.pick(&texts));
        }

        // a number on the left could be negated or cast in ways that do not parse, so names go first
        let operator = self.pick(&["==", "!=", "<", "<=", ">", ">="]);
        let outer = std::mem::replace(&mut self.in_condition, true);
        let test = format!("{} {operator} {}", self.integer(1), self.integer(1));
        self.in_condition = outer;
        test
    }

    fn add(&mut self, part: &str) {
        self.program.push_str(part);
        self.program.push(' ');
    }

    fn new_name(&mut self) -> Option<char> {
        // f, t and the parameters are taken, and there is only room for 16
        let free = "abcdeghijklm".chars().nth(self.next_name.into())?;
        self.next_name += 1;
        Some(free)
    }

    /// Declares a name from outside of this block again.
    fn shadow(&mut self) {
        let name = if self.one_in(2) { 'p' } else { 'q' };
        if self.shadows.contains(&name) {
            return;
        }

        let value = self.integer(2);
        self.add(&format!("let mut {name}: i32 = {value};"));
        self.shadows.push(name);
        self.names.retain(|(other, _)| *other != name);
        self.names.push((name, true));
    }

    /// A `match` with three arms.
    fn arms(&mut self, depth: u32, in_loop: bool) {
        let name = self.name();
        let first = self.random.below(3);
        let pattern = self.pick(&["3 | 4", "3..=9", "-5..=-1", "7"]);
        self.add(&format!("match {name} {{ {first} => {{"));
        self.block(depth - 1, in_loop);
        self.add(&format!("}} {pattern} => {{"));
        self.block(depth - 1, in_loop);
        self.add("} _ => {");
        self.block(depth - 1, in_loop);
        self.add("} }");
    }

    fn block(&mut self, depth: u32, in_loop: bool) {
        let (names, shadows) = (self.names.clone(), self.shadows.clone());
        for _ in 0..=self.random.below(3) {
            self.statement(depth, in_loop);
        }
        self.names = names;
        self.shadows = shadows;
    }

    fn statement(&mut self, depth: u32, in_loop: bool) {
        let changing: Vec<char> = self
            .names
            .iter()
            .filter(|(_, can_change)| *can_change)
            .map(|(name, _)| *name)
            .collect();
        let target = changing[self.random.below(changing.len() as u64) as usize];
        match self.random.below(19) {
            0 | 1 => {
                let value = self.integer(2);
                if let Some(name) = self.new_name() {
                    let is_mutable = self.one_in(2);
                    self.add(&format!(
                        "let {}{name}: i32 = {value};",
                        if is_mutable { "mut " } else { "" }
                    ));
                    self.names.push((name, is_mutable));
                }
            }
            2 | 3 => {
                let value = self.integer(3);
                self.add(&format!("{target} = {value};"));
            }
            4 => {
                let (operator, value) = (self.pick(&["+=", "-=", "*=", "/=", "%="]), self.integer(2));
                self.add(&format!("{target} {operator} {value};"));
            }
            5 | 6 if depth > 0 => {
                let test = self.truth(2);
                self.add(&format!("if {test} {{"));
                self.block(depth - 1, in_loop);
                if self.one_in(3) {
                    let test = self.truth(1);
                    self.add(&format!("}} else if {test} {{"));
                    self.block(depth - 1, in_loop);
                }
                if self.one_in(2) {
                    self.add("} else {");
                    self.block(depth - 1, in_loop);
                }
                self.add("}");
            }
            7 | 8 if depth > 0 => {
                if let Some(name) = self.new_name() {
                    let (from, dots, to) = (self.random.below(4), self.pick(&["..", "..="]), self.random.below(7));
                    self.add(&format!("for {name} in {from}i32{dots}{to} {{"));
                    self.names.push((name, false));
                    self.block(depth - 1, true);
                    self.names.pop();
                    self.add("}");
                }
            }
            9 if depth > 0 => {
                if let Some(name) = self.new_name() {
                    let count = self.random.below(5);
                    let head = self.pick(&[
                        "while NAME > 0 { NAME -= 1;",
                        "loop { NAME -= 1; if NAME < 0 { break; }",
                    ]);
                    let head = head.replace("NAME", &name.to_string());
                    self.add(&format!("let mut {name}: i32 = {count}; {head}"));
                    self.names.push((name, false));
                    self.block(depth - 1, true);
                    self.add("}");
                }
            }
            10 if in_loop && self.one_in(3) => {
                let (test, jump) = (self.truth(1), self.pick(&["break", "continue"]));
                self.add(&format!("if {test} {{ {jump}; }}"));
            }
            11 if self.has_array && !self.in_array_loop => {
                let (operator, value) = (self.pick(&["=", "=", "+=", "-="]), self.integer(2));
                let index = format!("{} - {}", self.name(), self.integer(1));
                let statement = match self.random.below(4) {
                    0 => format!("t.swap({}, {});", self.random.below(4), self.random.below(4)),
                    1 => format!("t[({index}).abs() as usize % 4] {operator} {value};"),
                    _ => format!("t[{}] {operator} {value};", self.random.below(4)),
                };
                self.add(&statement);
            }
            12 if self.has_array && depth > 0 => {
                if let Some(name) = self.new_name() {
                    self.add(&format!("for {name} in t {{"));
                    self.names.push((name, false));
                    let outer = std::mem::replace(&mut self.in_array_loop, true);
                    self.block(depth - 1, true);
                    self.in_array_loop = outer;
                    self.names.pop();
                    self.add("}");
                }
            }
            13 | 14 if depth < DEPTH => self.shadow(),
            15 if depth > 0 => self.arms(depth, in_loop),
            16 if depth > 0 => {
                if let Some(name) = self.new_name() {
                    let (to, step) = (self.random.below(9), 1 + self.random.below(3));
                    self.add(&format!("for {name} in (0i32..{to}).step_by({step}) {{"));
                    self.names.push((name, false));
                    self.block(depth - 1, true);
                    self.names.pop();
                    self.add("}");
                }
            }
            _ => {
                let (first, second) = (self.name(), self.name());
                let text = self.pick(&[
                    "{A} {}",
                    "x{A}y {}!",
                    "{A}{}",
                    "{{{A}}} é \\\"{}\\\"",
                    "{A:>7}|{:04}",
                    "{A:<4}|{:?}",
                ]);
                let print = self.pick(&["println!", "println!", "print!"]);
                self.add(&format!(
                    "{print}(\"{}\", {second});",
                    text.replace('A', &first.to_string())
                ));
            }
        }
    }
}

fn program(seed: u64) -> String {
    let mut writer = Writer {
        random: Random(seed),
        names: vec![('p', false), ('q', true)],
        next_name: 0,
        shadows: Vec::new(),
        has_function: false,
        has_array: false,
        in_condition: false,
        in_array_loop: false,
        program: String::new(),
    };
    if writer.one_in(3) {
        let (early, value) = (writer.truth(1), writer.integer(2));
        writer.add(&format!(
            "fn f(p: i32, mut q: i32) -> i32 {{ if {early} {{ return p; }} {value} }}"
        ));
        writer.has_function = true;
    }
    let (first, second) = (writer.number(), writer.number());
    writer.add(&format!("let p: i32 = {first}; let mut q: i32 = {second};"));
    if writer.one_in(3) {
        let items: Vec<String> = (0..4).map(|_| writer.integer(1)).collect();
        writer.add(&format!("let mut t = [{}];", items.join(", ")));
        writer.has_array = true;
    }
    for _ in 0..3 + writer.random.below(4) {
        writer.statement(DEPTH, false);
    }
    writer.add("println!(\"{p} {q}\");");
    writer.program.trim().to_owned()
}

/// How deep the parentheses and brackets of a program go.
fn parentheses(program: &str) -> usize {
    let mut depth = 0_usize;
    let depths = program.chars().map(|character| {
        match character {
            '(' | '[' => depth += 1,
            ')' | ']' => depth -= 1,
            _ => {}
        }
        depth
    });
    depths.max().unwrap_or(0)
}

/// The font has less room for what went wrong.
fn shorten(output: &str) -> String {
    let output = output.replace(
        "attempt to calculate the remainder with a divisor of zero",
        "remainder with a divisor of zero",
    );
    let output = output.replace(
        "attempt to calculate the remainder with overflow",
        "attempt to divide with overflow",
    );
    let output = output.replace(
        "attempt to exponentiate with overflow",
        "attempt to multiply with overflow",
    );
    match output.find("panicked: index out of bounds") {
        Some(at) => output[..at].to_owned() + "panicked: index out of bounds",
        None => output,
    }
}

#[test]
fn programs_do_what_rust_does() {
    let number =
        |name: &str, otherwise: u64| env::var(name).map_or(otherwise, |value| value.parse().expect("a number"));
    let (count, seed) = (number("PROGRAMS", 300), number("SEED", 1));
    let programs: Vec<String> = (0..count)
        .map(|index| program((seed << 32) + index * 7919 + 1))
        .collect();

    let folder = env::temp_dir().join(format!("ferristype-differential-{}", std::process::id()));
    fs::create_dir_all(&folder).expect("a folder for the programs");
    let mut source = HARNESS.to_owned();
    for (index, program) in programs.iter().enumerate() {
        writeln!(source, "fn program_{index}() {{ {program} }}").expect("strings take anything");
    }
    let calls: String = (0..programs.len())
        .map(|index| format!("show(program_{index}); "))
        .collect();
    writeln!(
        source,
        "fn main() {{ std::panic::set_hook(Box::new(|_| {{}})); {calls} }}"
    )
    .expect("strings take anything");
    let (file, binary) = (folder.join("programs.rs"), folder.join("programs"));
    fs::write(&file, source).expect("room for the programs");
    let mut compiler = Command::new("rustc");
    compiler
        .args(["--edition", "2024", "-C", "overflow-checks=on", "-o"])
        .arg(&binary)
        .arg(&file);
    let compiled = compiler.output().expect("rustc is installed");
    let errors = String::from_utf8_lossy(&compiled.stderr);
    assert!(
        compiled.status.success(),
        "{}",
        errors
            .lines()
            .filter(|line| !line.contains('|'))
            .take(12)
            .map(|line| format!("{line}\n"))
            .collect::<String>()
    );
    let ran = Command::new(&binary).output().expect("the programs run");
    fs::remove_dir_all(&folder).expect("the folder can go");

    let wanted = String::from_utf8(ran.stdout).expect("text");
    let runner = Runner::new();
    let mut failures = Vec::new();
    let (mut panics, mut refused) = (0, 0);
    for (program, wanted) in programs.iter().zip(wanted.split(SEPARATOR)) {
        let wanted = shorten(wanted);
        let got = runner.run(program).output;
        if got == NOT_SUPPORTED && parentheses(program) > PARENS {
            refused += 1;
            continue;
        }

        if got == TOO_MANY_NAMES {
            // one that is declared again in a block needs room for another one
            assert!(
                program.contains("{ let mut") || program.contains("; let mut"),
                "{program}"
            );
            refused += 1;
            continue;
        }

        if got == TOO_MANY_STRINGS {
            // each has up to three pieces and two quotes, and there is room for 24
            assert!(
                program.matches('"').count() > 16,
                "{program} does not have too many strings"
            );
            refused += 1;
            continue;
        }

        panics += usize::from(wanted.contains("panicked"));
        if got.trim_end_matches('\n') != wanted {
            failures.push((
                program.len(),
                format!("{program}\n--- wanted\n{wanted}\n--- got\n{got}\n"),
            ));
        }
    }
    println!(
        "{count} programs, {panics} panicked, {refused} are too big, {} are wrong",
        failures.len()
    );
    assert!(refused * 5 < count, "too few programs were compared");
    failures.sort();
    let shortest: Vec<String> = failures.iter().take(4).map(|(_, failure)| failure.clone()).collect();
    assert!(failures.is_empty(), "\n{}", shortest.join("\n"));
}
