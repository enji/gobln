# I/O, File System, and Shell

## `std::io`

Direct-style I/O effects for Native and Wasm targets. `Console`, `Fs`, `Io`, `IoError`, `FileType`, `Metadata`, `DirEntry`, `Clock`, `path`, `file_name`, and `file_type` are Prelude-visible; `Clock` and the `io::*` helpers are available through `std::io`.

### `Console`

```gobln
fn main() with(Console) {
  Console::print("name: ");
  let name = Console::read_line();
  Console::println("hello, {name}");
}
```

Operations: `Console::print`, `println`, `eprint`, `eprintln`, `read_line`, `read_line_opt`, `flush`, `read_bytes(max: usize) -> Vec[u8]`, `read_all_bytes() -> Vec[u8]`, `read_all() -> String`. `read_line` returns `""` on EOF; `read_line_opt` returns `None` on immediate EOF. Text reads trap on invalid UTF-8. The Prelude shorthand `print`/`println`/`eprint`/`eprintln` delegate to `Console::*` with effect `with(Console)`.

### `Fs`

`Fs` is aligned with Rust `std::fs` and accepts any `P: AsPath` (`Path` or `String`). Every operation returns `Result[..., IoError]`.

```gobln
fn main() with(Fs, Console) {
  match Fs::write_string("notes.txt", "hello\n") {
    Err(e) -> Console::eprintln("write failed: {e.message}"),
    Ok(_) -> match Fs::read_to_string("notes.txt") {
      Ok(text) -> Console::print(text),
      Err(e) -> Console::eprintln("read failed: {e.message}"),
    },
  }
}
```

File operations: `read_to_string`, `read -> Vec[u8]`, `write(path, Vec[u8])`, `write_string(path, String)`, `append(path, Vec[u8])`, `append_string(path, String)`, `copy(from, to) -> u64`, `rename(from, to)`, `remove_file`, `exists -> bool`.

Directory operations: `create_dir`, `create_dir_all`, `remove_dir`, `remove_dir_all`, `read_dir -> Result[Vec[DirEntry], IoError]` (each entry's `file_type` is queried without following symlinks), `metadata(path) -> Result[Metadata, IoError]` (follows symlinks).

Helpers (module functions, not effect operations):

- `io::is_file(path) -> Result[bool, IoError]` and `io::is_dir(path) -> Result[bool, IoError]` — map `ErrorKind::NotFound` to `Ok(false)` and propagate other errors. These stay qualified because their first argument is a `Path`/`String`, not an `IoError`.
- `e.to_error() -> Error` (equivalently `io::to_error(e)`) — converts an `IoError` into the Prelude `Error` (`use std::io;` in scope for the dot call).

### Error and metadata types

- `enum ErrorKind derive(Eq, Show) { NotFound, PermissionDenied, AlreadyExists, InvalidInput, InvalidData, UnexpectedEof, TimedOut, Interrupted, Unsupported, Io, Other }`.
- `type IoError = (kind: ErrorKind, message: String) derive(Eq, Show)`.
- `type FileType derive(Eq, Show) { File, Dir, Symlink, Other }`.
- `type Metadata = (file_type: FileType, len: u64, modified_ms: Option[i64]) derive(Eq, Show)` (`modified_ms` is Unix epoch milliseconds or `None` if unavailable/pre-epoch).
- `type DirEntry = (path: String, file_name: String, file_type: FileType) derive(Eq, Show)`; helpers `path(entry)`, `file_name(entry)`, `file_type(entry)` (Prelude-visible).

### `Clock`

`Clock::now_ms() -> i64` (wall clock milliseconds), `Clock::monotonic_ns() -> i64` (monotonic nanoseconds), `Clock::sleep_ms(ms: i64)`.

### `Io`

`effect Io = Console + Fs;` — a convenience alias. `with(Io)` is the same as `with(Console, Fs)`.

## `std::sys`

`Sys` is the process interface effect (`use std::sys::Sys;` to call `Sys::*`).

- `Sys::args() -> Vec[String] with(Sys)` — process arguments starting at `argv[0]`.
- `Sys::env(key: String) -> Option[String] with(Sys)`.
- `Sys::exit(code: i32) -> ! with(Sys)` — immediate exit with `code` (same on WASI and native).
- `Sys::cwd() -> String with(Sys, Failed[Error])`.
- `Sys::temp_dir() -> String with(Sys)` — `TMP`/`TEMP`/`USERPROFILE` (fallback `"."`) on Windows; `TMPDIR` (fallback `"/tmp"`) elsewhere. Uses only `Sys::env`.
- `Sys::os() -> String` — `"linux"`, `"macos"`, `"windows"`, or `"wasi"` (pure, no `with`).
- `Sys::arch() -> String` — `"x86_64"`, `"aarch64"`, or `"wasm32"` (pure).

```gobln
use std::sys::Sys;

fn main() with(Sys, Console) {
  let args = Sys::args();
  Console::println("args={len(args)} os={Sys::os()} arch={Sys::arch()} tmp={Sys::temp_dir()}");
  if len(args) > 1 {
    Sys::exit(0i32)
  } else {
    Sys::exit(1i32)
  }
}
```

## `std::shell`

Direct-style subprocess execution without implicit shell string interpolation. On WASI, `Shell::*` operations use `gobln_host::*` imports, so they need the `gob` runner.

```gobln
use std::shell;

fn main() with(Shell, Console) {
  match Shell::run("uname", ["-s"]) {
    Ok(out) -> Console::println("code={out.code} stdout={out.stdout.trim()}"),
    Err(e) -> Console::eprintln("spawn failed: {e.message}"),
  }
}
```

### One-shot execution

- `Shell::run(program: String, args: Vec[String]) -> Result[CmdOutput, IoError]`.
- `Shell::run_with(program, args, opts: CmdOptions) -> Result[CmdOutput, IoError]`.
- `CmdOutput = (code: Option[i32], stdout: String, stderr: String)`: `code` is `Some(status)` on normal exit and `None` on signal termination; stdout/stderr are decoded with UTF-8 lossy replacement on both targets.
- `out.success() -> bool` (also callable as `shell::success(out)`) is `true` iff `out.code == Some(0)`.
- `CmdOptions = (cwd: Option[String], env: Vec[(String, String)], env_remove: Vec[String], stdin: Option[String])`; build it from `shell::default_options()` (constructor) and chain `cwd`/`env`/`stdin` overrides in the record literal. `env_remove` is applied before `env`. `stdin: Some(s)` pipes `s` synchronously and ignores `BrokenPipe`; payloads larger than roughly 64 KiB can block if the child never reads stdin.

### Streaming execution

- `Shell::open(program, args, opts: CmdOptions) -> Result[ShellStream, IoError]`; `shell::open(program, args)` is the constructor convenience form using `default_options()` (`use std::shell;`).
- `Shell::poll(stream: ShellStream) -> ShellEvent`:
  - `ShellEvent::Stdout(Vec[u8])` and `ShellEvent::Stderr(Vec[u8])` — raw byte chunks with `elem_size = 1`.
  - `ShellEvent::Eof(Option[i32])` — end of stream; the handle is closed.
  - `ShellEvent::Err(IoError)` — polling failed; the handle is closed.
- `Shell::stop(stream: ShellStream)` — kills, waits, and closes the handle idempotently.

```gobln
use std::shell::{Shell, ShellEvent, ShellStream};

fn main() with(Shell, Console, Diverge) {
  match Shell::open("printf", ["hello"], std::shell::default_options()) {
    Err(e) -> Console::eprintln("open failed: {e.message}"),
    Ok(stream) -> {
      drain(stream);
      Shell::stop(stream);
    },
  }
}

fn drain(stream: ShellStream) with(Shell, Console, Diverge) {
  match Shell::poll(stream) {
    ShellEvent::Stdout(bs) -> {
      Console::println("stdout chunk: {len(bs)} bytes");
      drain(stream);
    },
    ShellEvent::Stderr(bs) -> {
      Console::eprintln("stderr chunk: {len(bs)} bytes");
      drain(stream);
    },
    ShellEvent::Eof(code) -> Console::println("eof: {code}"),
    ShellEvent::Err(e) -> Console::eprintln("poll error: {e.message}"),
  }
}
```

Recursive `drain` needs `with(Diverge)` because it is not structurally decreasing (`E0212_NON_STRUCTURAL_RECURSION`); `converge` is the bounded alternative. If code exits without draining or stopping a stream, the host reaps surviving handles when its state is dropped.

## `std::async`

`effect Async` with `Async::yield_now()` for cooperative multitasking. There is no `.await`; structured concurrency is direct-style.

## `std::html`

Macro-free HTML DSL: `effect Html` (`Html::open_tag`, `attr`, `close_tag`, `text`), `enum Attr` (`Id`, `Class`, `Style`, `Href`, `Disabled`, `Data`, `OnClick`, `OnInput`), and element builders `div`, `h1`, `h2`, `p`, `span`, `button`, `a`, `ul`, `li`, `text`, each `with(Html)`.
