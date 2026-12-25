//! Ferristype, a font that runs Rust. This program builds the font, and runs programs the way a browser would.

mod bytes;
mod cargo;
mod cells;
mod compiler;
#[cfg(test)]
mod differential;
mod font;
mod glyphs;
mod lexer;
mod long;
mod machine;
mod otl;
mod output;
mod quick;
mod runner;
mod set;
mod sfnt;
#[cfg(test)]
mod testing;
mod text;
mod vm;

use std::error::Error;
use std::path::Path;
use std::time::Instant;
use std::{env, fs};

use runner::Runner;
use shaper::{Budget, Font};

/// How often to run something to see how long it takes.
const TIMES: usize = 51;

const SITE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/site");

const HELP: &str = "\
Usage: cargo run --release -- <command>

  build [folder]     writes the font and the site, to dist unless you say otherwise
  run <program>...   runs programs, or files with one, and says how much fuel they need
  profile <program>  also says which lookups the fuel went to
  bench              measures the programs in the README
  compare <ttf>      measures them against Moonotype";

/// The programs of the benchmark, and what they print.
const PROGRAMS: [(&str, &str, &str); 7] = [
    (
        "squares of 1 to 5",
        r#"for i in 1..=5 { println!("{} {}", i, i * i); }"#,
        "1 1\n2 4\n3 9\n4 16\n5 25",
    ),
    (
        "FizzBuzz to 15",
        r#"for i in 1..=15 { if i % 15 == 0 { println!("FizzBuzz"); } else if i % 3 == 0 { println!("Fizz"); } else if i % 5 == 0 { println!("Buzz"); } else { println!("{i}"); } }"#,
        "1\n2\nFizz\n4\nBuzz\nFizz\n7\n8\nFizz\nBuzz\n11\nFizz\n13\n14\nFizzBuzz",
    ),
    (
        "Fibonacci below 1,000",
        r#"let (mut a, mut b) = (0, 1); while a < 1000 { println!("{a}"); (a, b) = (b, a + b); }"#,
        "0\n1\n1\n2\n3\n5\n8\n13\n21\n34\n55\n89\n144\n233\n377\n610\n987",
    ),
    (
        "primes up to 20",
        r#"for n in 2..=20 { let mut p = true; for d in 2..n { if n % d == 0 { p = false; break; } } if p { println!("{n}"); } }"#,
        "2\n3\n5\n7\n11\n13\n17\n19",
    ),
    (
        "factorial of 10, recursive",
        r#"fn f(n: i32) -> i32 { if n < 2 { return 1; } n * f(n - 1) } println!("{}", f(10));"#,
        "3628800",
    ),
    (
        "sorting 5 numbers",
        r#"let mut t = [5, 3, 9, 1, 7]; for i in 1..t.len() { for j in 0..t.len() - i { if t[j] > t[j + 1] { t.swap(j, j + 1); } } } for x in t { println!("{x}"); }"#,
        "1\n3\n5\n7\n9",
    ),
    (
        "Collatz steps from 27 (111 of them)",
        r#"let (mut n, mut s) = (27, 0); while n != 1 { if n % 2 == 0 { n /= 2; } else { n = 3 * n + 1; } s += 1; } println!("{s}");"#,
        "111",
    ),
];

fn build(folder: &Path) -> Result<(), Box<dyn Error>> {
    let built = font::build(&machine::Machine::new());
    let woff2 = ttf2woff2::encode(&built.ttf, ttf2woff2::BrotliQuality::default())?;
    fs::create_dir_all(folder)?;
    fs::write(folder.join("Ferristype.ttf"), &built.ttf)?;
    fs::write(folder.join("Ferristype.woff2"), &woff2)?;
    for file in fs::read_dir(SITE)? {
        let file = file?;
        fs::copy(file.path(), folder.join(file.file_name()))?;
    }

    println!(
        "{} lookups, {} KiB, {} KiB as woff2",
        built.lookup_names.len(),
        built.ttf.len() / 1024,
        woff2.len() / 1024
    );
    Ok(())
}

fn run(runner: &Runner, program: &str) {
    // a font only sees one line at a time
    let source = fs::read_to_string(program).unwrap_or_else(|_| program.to_owned());
    let line = source.lines().map(str::trim_start).collect::<Vec<_>>().join(" ");

    let ran = runner.run(line.trim_start());
    println!("{}", ran.output);
    let needs = shaper::line_length(ran.operations);
    eprintln!(
        "{} operations, which takes a line of {needs} characters. This one has {}.",
        ran.operations,
        line.chars().count()
    );
}

/// The same programs for Moonotype, a font that runs Lua. These are the ones it measures itself with.
const LUA_PROGRAMS: [&str; PROGRAMS.len()] = [
    r#"for i=1,5 do print(i, i*i) end"#,
    r#"for i=1,15 do if i%15==0 then print("FizzBuzz") elseif i%3==0 then print("Fizz") elseif i%5==0 then print("Buzz") else print(i) end end"#,
    r#"local a, b = 0, 1 while a < 1000 do print(a) a, b = b, a+b end"#,
    r#"for n=2,20 do local p=true for d=2,n-1 do if n%d==0 then p=false break end end if p then print(n) end end"#,
    r#"local function f(n) if n < 2 then return 1 end return n * f(n-1) end print(f(10))"#,
    r#"local t = {5, 3, 9, 1, 7} for i=1,#t do for j=1,#t-i do if t[j] > t[j+1] then t[j], t[j+1] = t[j+1], t[j] end end end for i=1,#t do print(t[i]) end"#,
    r#"local n,s=27,0 while n~=1 do if n%2==0 then n=n//2 else n=3*n+1 end s=s+1 end print(s)"#,
];

/// Fuel is in characters: a browser gives a line 4096 operations for each.
fn fuel(operations: i32) -> i32 {
    (operations + shaper::OPERATIONS_PER_CHARACTER - 1) / shaper::OPERATIONS_PER_CHARACTER
}

fn bench() {
    let runner = Runner::new();
    println!("| Program | Line length | Fuel | Operations | Time |");
    println!("| --- | --- | --- | --- | --- |");
    for (name, program, output) in PROGRAMS {
        let ran = runner.run(program);
        assert_eq!(ran.output, output, "{name} is wrong");
        let time = milliseconds(runner.font(), program);
        println!(
            "| {name} | {} | {} | {} | {time:.2} ms |",
            program.len(),
            fuel(ran.operations),
            ran.operations
        );
    }
}

/// Measures another font next to this one, in turns, so that both have the same machine.
fn compare(path: &str) -> Result<(), Box<dyn Error>> {
    let runner = Runner::new();
    let other = Font::new(&fs::read(path)?);
    println!("| Program | Fuel | Time | Moonotype fuel | Moonotype time |");
    println!("| --- | --- | --- | --- | --- |");
    for ((name, program, _), lua) in PROGRAMS.into_iter().zip(LUA_PROGRAMS) {
        let columns = [(runner.font(), program), (&other, lua)].map(|(font, program)| {
            let operations = font.shape(program, Budget::Unlimited).operations;
            format!("{} | {:.2} ms", fuel(operations), milliseconds(font, program))
        });
        println!("| {name} | {} |", columns.join(" | "));
    }
    Ok(())
}

/// How long shaping takes. The median, because other programs get in the way.
fn milliseconds(font: &Font, program: &str) -> f64 {
    let mut times: Vec<f64> = (0..TIMES)
        .map(|_| {
            let start = Instant::now();
            font.shape(program, Budget::Unlimited);
            start.elapsed().as_secs_f64() * 1000.0
        })
        .collect();
    times.sort_unstable_by(f64::total_cmp);
    times[TIMES / 2]
}

fn main() -> Result<(), Box<dyn Error>> {
    let arguments: Vec<String> = env::args().skip(1).collect();
    let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
    match arguments[..] {
        ["build"] => build(Path::new("dist")),
        ["build", folder] => build(Path::new(folder)),
        ["run", ref programs @ ..] if !programs.is_empty() => {
            let runner = Runner::new();
            for program in programs {
                run(&runner, program);
            }
            Ok(())
        }
        ["profile", program] => {
            let runner = Runner::new();
            run(&runner, program);
            runner.profile();
            Ok(())
        }
        ["bench"] => {
            bench();
            Ok(())
        }
        ["compare", path] => compare(path),
        _ => {
            println!("{HELP}");
            Ok(())
        }
    }
}
