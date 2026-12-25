# Ferristype

A font that runs Rust. Type a line of Rust in it, and the font draws the output underneath:

```rust
for i in 1..=15 { if i % 15 == 0 { println!("FizzBuzz"); } else if i % 3 == 0 { println!("Fizz"); } else if i % 5 == 0 { println!("Buzz"); } else { println!("{i}"); } }
```

[![A line of Rust, and the shaded planet that it prints](site/preview.png)](https://ferristype.walshy.dev)

Try it at [ferristype.walshy.dev](https://ferristype.walshy.dev).

There is no JavaScript and no WebAssembly. The lexer, the compiler and the machine that runs the program are glyph substitution rules, the kind that normally turn `fi` into a ligature. They run while a browser lays out the text.

The site has bigger programs, such as Rule 30, six queens and the Towers of Hanoi, and a game of Snake. A little JavaScript writes the key presses into the program, and the font does the rest: moving, eating, crashing, keeping score and drawing.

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

A program is one line of text. Letter spacing turns the rules off, and wrapping cuts a program in two. Leave empty space below the line for the output.

It works in Chrome, Firefox and Safari. Chrome and Firefox shape text with HarfBuzz, which the tests use. Safari uses Apple's Core Text, which the tests do not cover.

Colours come from the font's palettes: the first is for light backgrounds, and `font-palette: dark` picks the second. `@font-palette-values` can change them, in this order: comments, keywords, numbers, strings, calls, types, errors.

## The language

- `let`, `mut`, assignments such as `+=`, and tuples in `let` and assignments: `(a, b) = (b, a + b);`
- `if` and `else`, `while`, `loop`, `for`, `break` and `continue`; `if` and `loop` can have a value
- `+ - * / %`, comparisons, `&&`, `||`, `!` and `.abs()`
- functions, which can call themselves, with `return` or a last expression
- arrays, `vec![]`, `Vec::new()` and `[value; count]`, with `[index]`, `len`, `push`, `swap` and `iter`
- strings as values, and `println!` and `print!` with `{}`, `{name}` and `{:?}`
- comments

Panics and a few compile errors say what `rustc` says:

```rust
let big = 2147483647; println!("so far so good"); println!("{}", big + 1);
```

### What is different from real Rust

- There is no `match`, and there are no structs, enums, traits, closures or floats.
- Every integer type behaves as `i32`. Types are read and then ignored, and nothing is borrow checked.
- A loop over an array sees changes made to the array on the way. In real Rust it goes over a copy.
- A condition cannot have a block in it, and arrays cannot be passed to functions or printed whole.
- There is room for 16 names, 24 pieces of text of up to 62 characters, 128 items in an array, 9 blocks and 6 parentheses inside each other, and 510 lines of output. A program can go around loops about 1,500 times.

## Fuel

HarfBuzz stops after a number of operations that depends on how long the line is: 4,096 for each character, and at least 65,536. A program that needs more says `error: out of fuel, add spaces to the end`, and doing that helps, up to a line of 16,000 characters.

## Speed

The programs are the ones Moonotype measures itself with, in both languages. Fuel is the operations a program takes, in characters of 4,096. Time is how long HarfBuzz takes to lay out the line, on an Apple silicon Mac. Both fonts were measured in turns by the same build of HarfBuzz 15.1, and these are the best of eight runs.

| Program | Ferristype fuel | Ferristype time | Moonotype fuel | Moonotype time |
| --- | --- | --- | --- | --- |
| squares of 1 to 5 | 8 | 0.29 ms | 8 | 0.26 ms |
| FizzBuzz to 15 | 43 | 0.81 ms | 35 | 1.29 ms |
| Fibonacci below 1,000 | 28 | 0.62 ms | 49 | 1.62 ms |
| primes up to 20 | 63 | 1.13 ms | 119 | 3.83 ms |
| factorial of 10, recursive | 22 | 0.45 ms | 86 | 1.60 ms |
| sorting 5 numbers | 59 | 0.97 ms | 78 | 1.81 ms |
| Collatz steps from 27 (111 of them) | 93 | 1.60 ms | 188 | 8.42 ms |

Moonotype is a smaller download: 221 KiB, where Ferristype is 283 KiB.

## How it works

1. **Lexer.** Characters combine into tokens. Each name becomes two hashes, one letter at a time, and gets a number from a table that grows as new names appear.
2. **Compiler.** The tokens move to the end of the line, where one pass after another turns them into instructions for a small machine: parentheses get a depth, operators find the end of their right side, and blocks become jumps to labels.
3. **Machine.** After the instructions come the variables, an accumulator and the output. One instruction at a time is *hot*. Its rule does the work, cools it down and heats the next one, so a whole loop body runs in one go. HarfBuzz only allows 64 nested calls and only moves forward, so every jump back waits for the next pass.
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
```

Browsers do not all have the same HarfBuzz. The submodule is 15.1. Firefox 157 has 14.4.0, which has bugs that the font works around. Chrome 159 has commit `316e8022`, which is slow to start with some kinds of rules. CI tests with all three.

Safari gives every glyph that comes from a space the width of a space, even a mark. Rules that add glyphs have to put them after some other character, or the output moves to the right.

The tests write random programs, run them with both the font and `rustc`, and compare what they print. `PROGRAMS=2000 SEED=7 cargo test differential` runs more of them.

## Licence

The code is under the [MIT licence](LICENSE). The font has letters from [JetBrains Mono](https://www.jetbrains.com/lp/mono/), and is under the [SIL Open Font License 1.1](assets/OFL.txt). Ferristype is not affiliated with the Rust Foundation.
