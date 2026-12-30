# Algebraic Effects and Handlers

Side effects are part of the type system. A function declares the effects it performs with `with(...)`; callers either declare the same effects or handle them with `handle`.

## `with(...)` notation

```gobln
fn main() with(Console) { ... }
fn load(path: String) -> Result[String, IoError] with(Fs) { ... }
fn worker() with(Shell, Console) { ... }
fn may_loop() with(Diverge) { ... }
```

- Pure functions omit `with(...)`. An empty `with()` is a syntax error (`E0110_EMPTY_EFFECT_CLAUSE`).
- A callee's effect missing from the caller's row is `E0201_EFFECT_MISMATCH` (unhandled effect `E0210_UNHANDLED_EFFECT`).
- Effect aliases compose with `+`, and are declared at top level:

```gobln
use std::io::Clock;

effect Io = Console + Fs;
effect AppIo = Fs + Clock;
```

`Io` is defined by `std::io` and re-exported in the Prelude, so `with(Io)` is equivalent to `with(Console, Fs)`.

## Declaring a custom effect

```gobln
effect Greet {
  fn greet(name: String) -> String;
}

fn greet_user(name: String) -> String with(Greet) {
  Greet::greet(name)
}
```

Effect operations are called with `Effect::op(args)`; effect names are `PascalCase`, operation names `snake_case`. Operations may return values (including `Result`, `Option`, or tuples).

## Handling effects

`handle body { Effect::op(args) -> expr, ... }` intercepts operations. The handler covers every operation of the effect it handles, and `resume(value)` returns a value to the suspended caller:

```gobln
fn main() with(Console) {
  let msg = handle {
    greet_user("gobln")
  } {
    Greet::greet(name) -> resume("hello, {name}!"),
  };
  Console::println(msg);
}
```

Continuations are single-shot and tail-resumptive; multi-shot, non-tail, or escaping `resume` is `E0211_INVALID_CONTINUATION`.

## Standard effects

| Effect      | Purpose                   | Representative operations                                                  |
| ----------- | ------------------------- | -------------------------------------------------------------------------- |
| `Console`   | Standard I/O              | `Console::println`, `print`, `eprint`, `eprintln`, `read_line`, `read_all` |
| `Fs`        | Filesystem                | `Fs::read_to_string`, `write`, `append`, `metadata`, `read_dir`            |
| `Io`        | `Console + Fs`            | Prelude `print`, `println`, `eprint`, `eprintln`                           |
| `Shell`     | Subprocesses              | `Shell::run`, `run_with`, `open`, `poll`, `stop`                           |
| `Sys`       | Process interface         | `Sys::args`, `env`, `exit`, `cwd`, `temp_dir`                              |
| `Clock`     | Time                      | `Clock::now_ms`, `monotonic_ns`, `sleep_ms`                                |
| `Failed[E]` | Error propagation         | `Failed::fail`, `Failed::raise`, `catch`                                   |
| `Diverge`   | Unbounded loops/recursion | `event_loop` and non-structural recursion                                  |
| `Async`     | Structured concurrency    | `Async::yield_now`                                                         |
| `Ffi`       | C ABI calls               | `std::ffi` primitives                                                      |
| `Html`      | Markup DSL                | `std::html` builders                                                       |

`Console`, `Fs`, `Io`, `Shell`, and `Async` come from the Prelude. `Sys` and `Clock` require `use std::sys::Sys;` and `use std::io::Clock;` (or full `std::...` paths).

## Errors: `Result`, `?`, and `Failed[E]`

Two tiers are used:

- Pure parsers return `Result[T, ParseError]`.
- OS and I/O operations return `Result[T, IoError]` where `IoError = (kind: ErrorKind, message: String)`. `?` promotes a `Result[T, E]` into a function with `with(Failed[E])`; `r.map_err(f)` and `r.or_fail()` convert between error types, and `e.to_error()` (or `io::to_error(e)`) maps `IoError` to `Error`.

```gobln
fn read_trimmed(path: String) -> String with(Fs, Failed[IoError]) {
  let text = Fs::read_to_string(path)?;
  text.trim()
}

fn best_effort(path: String) -> String with(Fs) {
  handle { read_trimmed(path) } {
    Failed[IoError]::raise(e) -> "error: {e.message}",
  }
}
```

`catch(|| { ... })` returns `Result[T, E]` and `context("msg", || { ... })` lifts `Failed[E]` into `Failed[Error]`.

## Subprocesses: `Shell::{run, run_with, open, poll, stop}`

`Shell::run(program, args)` and `Shell::run_with(program, args, opts)` return `Result[CmdOutput, IoError]`, where `CmdOutput = (code: Option[i32], stdout: String, stderr: String)`. `code` is `Some(status)` on normal exit and `None` on signal termination. `stdout` and `stderr` are decoded with UTF-8 lossy replacement on both Native and Wasm. `out.success()` (also `shell::success(out)`) is `true` iff `out.code == Some(0)`.

`CmdOptions` is built with `std::shell::default_options()` (`cwd: Option[String]`, `env: Vec[(String, String)]`, `env_remove: Vec[String]`, `stdin: Option[String]`). `env_remove` is applied before `env`, so explicit `env` entries win.

For streaming output, use the handle API:

- `Shell::open(program, args, opts) -> Result[ShellStream, IoError]` spawns the child; `shell::open(program, args)` is the convenience form using `default_options()`.
- `Shell::poll(stream) -> ShellEvent` returns the next event:
  - `ShellEvent::Stdout(Vec[u8])` — raw bytes (`elem_size = 1`).
  - `ShellEvent::Stderr(Vec[u8])` — raw bytes.
  - `ShellEvent::Eof(Option[i32])` — the stream ended; the handle is closed.
  - `ShellEvent::Err(IoError)` — polling failed; the handle is closed.
- `Shell::stop(stream)` kills and waits on the child and closes the handle idempotently.

```gobln
use std::shell::{Shell, ShellEvent, ShellStream};

fn drain(stream: ShellStream, out_bytes: usize, err_bytes: usize) -> (usize, usize, Option[i32])
  with(Shell, Console, Diverge)
{
  match Shell::poll(stream) {
    ShellEvent::Stdout(bs) -> drain(stream, out_bytes + len(bs), err_bytes),
    ShellEvent::Stderr(bs) -> drain(stream, out_bytes, err_bytes + len(bs)),
    ShellEvent::Eof(code) -> (out_bytes, err_bytes, code),
    ShellEvent::Err(e) -> {
      Console::eprintln("poll error: {e.message}");
      (out_bytes, err_bytes, Some(-1i32))
    },
  }
}

fn main() with(Shell, Console, Diverge) {
  match Shell::open("printf", ["hello"], std::shell::default_options()) {
    Err(e) -> Console::eprintln("open failed: {e.message}"),
    Ok(stream) -> {
      let (out_bytes, err_bytes, code) = drain(stream, 0usize, 0usize);
      Shell::stop(stream);
      Console::println("stdout={out_bytes} stderr={err_bytes} code={code}");
    },
  }
}
```

Note that `Shell::run_with` writes `stdin` synchronously; payloads larger than roughly 64 KiB can block if the child never reads stdin. Prefer `Shell::open`/`poll` for interactive processes.

## Totality and `Diverge`

Recursion without `with(Diverge)` must be structurally decreasing or guarded by an integer reduction (`E0401_NON_TERMINATING_RECURSION`). `event_loop(init, |s| ...)` and other non-structural loops require `with(Diverge)` explicitly.
