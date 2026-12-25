# Ferristype

A font that runs Rust. Type a line of Rust in it, and the font draws the output underneath:

```rust
for i in 1..=15 { if i % 15 == 0 { println!("FizzBuzz"); } else if i % 3 == 0 { println!("Fizz"); } else if i % 5 == 0 { println!("Buzz"); } else { println!("{i}"); } }
```

[![A line of Rust, and the shaded planet that it prints](site/preview.png)](https://ferristype.walshy.dev)

Try it at [ferristype.walshy.dev](https://ferristype.walshy.dev).

There is no JavaScript and no WebAssembly. The lexer, the compiler and the machine that runs the program are glyph substitution rules, the kind that normally turn `fi` into a ligature. They run while a browser lays out the text.

The site has bigger programs, such as Rule 30, six queens and the Towers of Hanoi, and two games: Snake, and a maze in 3D. A little JavaScript writes the key presses into the program, and the font does the rest: moving, eating, crashing, casting rays and drawing.

It exists because [Moonotype](https://github.com/Cherry/moonotype) shipped a font that runs Lua, so we made a far superior Rust version.

## Using it

```css
@font-face {
  font-family: Ferristype;
  src: url(Ferristype.woff2) format("woff2");
}

pre {
  font-family: Ferristype;
  letter-spacing: 0;
  white-space: pre;
}
```

A program is one line of text. Letter spacing turns the rules off, and wrapping cuts a program in two. Leave empty space below the line for the output. Whole and half pixel sizes are best: at others, Chrome puts the output of long programs a little to the left. Chrome also loses the output when the program is wider than 16,384 px, which is 1,950 characters at 14 px. Spaces at the end do not count.

It works in Chrome, Firefox and Safari. Chrome and Firefox shape text with HarfBuzz, which the tests use. Safari uses Apple's Core Text, and CI opens the site in it, and in Chrome, Edge and Firefox on Windows.

Colours come from the font's palettes: the first is for light backgrounds, and `font-palette: dark` picks the second. `@font-palette-values` can change them, in this order: comments, keywords, numbers, strings, calls, types, errors.

## The language

- `let`, `mut`, assignments such as `+=`, and tuples in `let` and assignments: `(a, b) = (b, a + b);`
- `match` on integers, booleans and strings, with `|`, ranges, `_` and `if`
- `if` and `else`, `while`, `loop`, `for` with ranges and `step_by`, `break` and `continue`; `if` and `loop` can have a value
- `+ - * / %`, comparisons, `&&`, `||`, `!`, `.abs()`, `.pow()`, `.min()` and `.max()`
- functions, which can call themselves, with `return` or a last expression
- arrays, `vec![]`, `Vec::new()` and `[value; count]`, with `[index]`, `len`, `is_empty`, `push`, `swap`, `contains`, `iter`, `enumerate` and `sum`
- strings as values, and `println!` and `print!` with `{}`, `{name}`, `{:?}`, and widths such as `{:>4}`, `{:<4}` and `{:04}`
- comments

Panics and a few compile errors say what `rustc` says:

```rust
let big = 2147483647; println!("so far so good"); println!("{}", big + 1);
```

### What is different from real Rust

- There are no structs, enums, traits, closures or floats.
- Every integer type behaves as `i32`. Types are read and then ignored, and nothing is borrow checked.
- A loop over an array sees changes made to the array on the way. In real Rust it goes over a copy.
- A condition cannot have a block in it, and arrays cannot be passed to functions. `{:?}` prints an array that has a name.
- When `.pow()` overflows, the panic says `multiply` and not `exponentiate`.
- A name that is declared again in an inner block takes room for another name, and that works one block deep. Names that come early in a program find that room first.
- There is room for 16 names, 24 pieces of text of up to 62 characters, 128 items in an array, 9 blocks and 6 parentheses inside each other, and 510 lines of output. A program can go around loops about 25,000 times, and print about 1,500 times.

## Fuel

HarfBuzz stops after a number of operations that depends on how long the line is: 4,096 for each character, and at least 65,536. A program that needs more says `error: out of fuel, add spaces to the end`, and doing that helps, up to a line of 16,000 characters.

## Speed

Every program is there in both languages. Fuel is the operations a program takes, in characters of 4,096. Time is how long HarfBuzz takes to lay out the line, on an Apple silicon Mac. Ferristype and Moonotype 1.6.0 were measured in turns by the same build of HarfBuzz 15.1, and these are the middle of 51 runs. They move by a few percent from one time to the next.

These are the programs Moonotype measures itself with. It has a fast path for simple programs like them, and is a little quicker at some:

| Program | Ferristype fuel | Ferristype time | Moonotype fuel | Moonotype time |
| --- | --- | --- | --- | --- |
| squares of 1 to 5 | 3 | 81 µs | 3 | 76 µs |
| FizzBuzz to 15 | 13 | 263 µs | 15 | 242 µs |
| Fibonacci below 1,000 | 8 | 221 µs | 6 | 178 µs |
| primes up to 20 | 24 | 402 µs | 20 | 457 µs |
| factorial of 10, recursive | 12 | 190 µs | 8 | 206 µs |
| sorting 5 numbers | 22 | 331 µs | 17 | 329 µs |
| Collatz steps from 27 (111 of them) | 36 | 793 µs | 19 | 627 µs |

These are some others that we picked, and most of them do something that its fast path does not know:

| Program | Ferristype fuel | Ferristype time | Moonotype fuel | Moonotype time |
| --- | --- | --- | --- | --- |
| sum of digits | 9 | 203 µs | 40 | 1,073 µs |
| greatest common divisor, recursive | 16 | 290 µs | 98 | 1,686 µs |
| ninth Fibonacci number, recursive | 89 | 996 µs | 458 | 8,160 µs |
| 7 to the power of 77, modulo 1,009 | 22 | 488 µs | 98 | 2,246 µs |
| numbers with six digits | 13 | 270 µs | 61 | 1,662 µs |
| conditions with `&&` and `\|\|` | 25 | 416 µs | 136 | 4,185 µs |
| Pythagorean triples below 14 | 369 | 4,591 µs | 2146 | 49,402 µs |
| squares of odd numbers below 60 | 34 | 658 µs | 155 | 5,097 µs |
| no loops | 8 | 168 µs | 11 | 283 µs |

Ferristype is also the smaller download: 449 KiB, where Moonotype is 628 KiB.

## How it works

1. **Lexer.** Characters combine into tokens. Each name becomes two hashes, one letter at a time, and gets a number from a table that grows as new names appear.
2. **Compiler.** The tokens move to the end of the line, where one pass after another turns them into instructions for a small machine: parentheses get a depth, operators find the end of their right side, and blocks become jumps to labels.
3. **Machine.** After the instructions come the variables, an accumulator and the output. One instruction at a time is *hot*. Its rule does the work and then runs the one after it, so a whole loop body runs in one go. Common statements, such as `n /= 2` and `if a < b`, are one instruction. HarfBuzz only allows 64 nested calls, so a jump back pauses the machine, and a few lookups that call each other start it again, up to 1,296 times in a pass.
4. **Numbers.** A number below 1,000 is one glyph, and other numbers are four glyphs in base 1,000. Adding is one substitution, most multiplications are a table lookup, and overflow panics as it should.
5. **Output.** The program is deleted, printed values become letters, and anchors place them under the start of the line.

HarfBuzz charges for every glyph that a rule looks past, so most of the work went into keeping things that belong together next to each other.

## Developing

```sh
git submodule update --init
cargo run --release -- build                 # writes the font and the site to dist
cargo run --release -- run 'println!("hi");'
cargo run --release -- bench
cargo run --release -- compare moonotype.ttf
cargo test
HARFBUZZ=path/to/harfbuzz cargo test        # with another version of HarfBuzz
npm install --no-save playwright && node tests/browsers.mjs webkit
```

Browsers do not all have the same HarfBuzz. The submodule is 15.1. Firefox 157 has 14.4.0, which has bugs that the font works around. Chrome 159 has commit `316e8022`, which is slow to start with some kinds of rules. CI tests with all three.

Safari gives every glyph that comes from a space the width of a space, even a mark. Rules that add glyphs have to put them after some other character, or the output moves to the right.

The tests write random programs, run them with both the font and `rustc`, and compare what they print. `PROGRAMS=2000 SEED=7 cargo test differential` runs more of them.

## Licence

The code is under the [MIT licence](LICENSE). The font has letters from [JetBrains Mono](https://www.jetbrains.com/lp/mono/), and is under the [SIL Open Font License 1.1](assets/OFL.txt). Ferristype is not affiliated with the Rust Foundation.
