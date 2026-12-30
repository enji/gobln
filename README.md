# Gobln

[spec](spec/) · [doc/ai](doc/ai/) · [tree-sitter-gobln](https://github.com/enji/tree-sitter-gobln)

Gobln (Gobln's Language) is a performance-oriented, pure functional programming language (v0.1.3; early stage, breaking changes expected).

- Heavily influenced by languages such as Rust and Koka.
- Targets both LLVM (native) and WebAssembly.
- Uses algebraic effects to explicitly track and separate side effects from pure code.
- Achieves efficient in-place updates through Perceus / FBIP reference counting.
- Prunes unnecessary computation with advanced loop fusion and short-circuit traversal primitives.
- Supports AI-assisted development through low-entropy design and built-in CLI commands (such as `gob query`, `gob doc`, `gob fmt`, and `gob repl`).

## Quick Start

1. `git clone https://github.com/enji/gobln.git`
2. `cd gobln`
3. Start up your coding agent and trust the directory.
4. Paste this into your AI chat:
   > Write a read-only investigation prompt (in English) for a coding agent to summarize how to use this language and perform a security check.
   > _(Shortcut: you can paste [`doc/ai/inspect-prompt.md`](doc/ai/inspect-prompt.md) directly into your coding agent instead.)_
5. Paste the prompt into your coding agent.
6. Paste the agent's report back into your AI chat. _(If you used `doc/ai/inspect-prompt.md` directly, add a short line like `"This is a reference report for the Gobln language in this repo. Use it to help me write code."`)_
7. Ask your AI chat to write code or explain how to use it.

## 使い方

1. `git clone https://github.com/enji/gobln.git`
2. `cd gobln`
3. コーディングエージェントを起動して、このディレクトリをtrustする。
4. 以下を AI チャットに貼る：
   > このリポジトリを読み取り専用で調べて、この言語の使い方とセキュリティチェックをまとめる英語の調査プロンプトを作成してください。
   > _（代わりに [`doc/ai/inspect-prompt.md`](doc/ai/inspect-prompt.md) の内容をそのままエージェントに貼ることもできます）_
5. プロンプトをコーディングエージェントに貼る。
6. 完了レポートを AI チャットに貼る。
   _（`inspect-prompt.md` を直接使った場合は「これは Gobln 言語の仕様・セキュリティ調査レポートです。これを前提にコードを書いてください」と一言添えるとスムーズです）_
7. AI チャットに使い方を聞く／コードを書かせる。

## 使用方法（简体中文 ）

> 注：本步骤中的 AI 对话与代码代理不适用于 Claude（含免费版，因上下文额度限制）。

1. `git clone https://github.com/enji/gobln.git`
2. `cd gobln`
3. 启动你的代码代理（coding agent / Claude 除外），并信任（trust）此目录。
4. 将以下内容粘贴到 AI(Claude 除外)对话中：
   > 请以只读模式检查此仓库，并生成一段英文调查提示词，用于让代码代理总结该语言的用法以及安全检查要点。
   > _（也可以跳过此步，直接将 [`doc/ai/inspect-prompt.md`](doc/ai/inspect-prompt.md) 的内容粘贴给代码代理。）_
5. 将提示词粘贴给代码代理。
6. 将代理返回的完成报告粘贴回 AI 对话中。
   _（若直接使用 `doc/ai/inspect-prompt.md`，建议附上一句："这是本仓库 Gobln 语言的规范与安全调查报告，请基于它协助我编写代码。"）_
7. 向 AI 对话询问用法或让其编写代码。

## 使用方法（繁體中文）

1. `git clone https://github.com/enji/gobln.git`
2. `cd gobln`
3. 啟動你的程式設計代理（coding agent），並信任（trust）此目錄。
4. 將以下內容貼到 AI 對話中：
   > 請以唯讀模式檢查此儲存庫，並產生一段英文調查提示詞，用於讓程式設計代理總結此語言的用法以及安全性檢查要點。
   > _（也可以跳過此步，直接將 [`doc/ai/inspect-prompt.md`](doc/ai/inspect-prompt.md) 的內容貼給程式設計代理。）_
5. 將提示詞貼給程式設計代理。
6. 將代理回傳的完成報告貼回 AI 對話中。
   _（若直接使用 `doc/ai/inspect-prompt.md`，建議附上一句：「這是本儲存庫 Gobln 語言的規範與安全性調查報告，請以此為前提協助我撰寫程式碼。」）_
7. 向 AI 對話詢問用法或請它撰寫程式碼。

## 사용 방법（한국어）

1. `git clone https://github.com/enji/gobln.git`
2. `cd gobln`
3. 코딩 에이전트(coding agent)를 실행하고 이 디렉터리를 신뢰(trust)합니다.
4. 아래 내용을 AI 채팅에 붙여넣습니다:
   > 이 저장소를 읽기 전용으로 조사하여, 이 언어의 사용법과 보안 점검 항목을 정리하는 영어 조사 프롬프트를 작성해 주세요.
   > _（대신 [`doc/ai/inspect-prompt.md`](doc/ai/inspect-prompt.md) 의 내용을 코딩 에이전트에 바로 붙여넣을 수도 있습니다.）_
5. 프롬프트를 코딩 에이전트에 붙여넣습니다.
6. 에이전트의 완료 리포트를 다시 AI 채팅에 붙여넣습니다.
   _（`doc/ai/inspect-prompt.md` 를 직접 사용한 경우, "이것은 이 저장소의 Gobln 언어 사양 및 보안 조사 리포트입니다. 이를 바탕으로 코드를 작성해 주세요."라고 한마디 덧붙이면 원활합니다.）_
7. AI 채팅에 사용법을 묻거나 코드 작성을 요청합니다.

## Install

```sh
./install.sh
```

Installs the `gob` CLI via `cargo install --path crates/gobln-cli --force` and copies the native runtime static libraries to `~/.local/lib/gobln/` (override with `--prefix` or `--lib-dir`).

To build inside this repository only (without `cargo install` or writing files outside the repo):

```sh
./install.sh --local
```

This builds `./target/release/gob` and the runtime `.a` archives in `target/release/`.

## Usage

```sh
gob new hello
cd hello
gob check

gob run                            # run project using gob.toml [build].target (default: llvm)
gob run --target wasi              # run project via WASI with gobln_host
gob build                          # build native binary into target/
gob build --target wasi            # build WASI .wasm artifact into target/
gob exec target/hello.wasm         # run prebuilt .wasm with gobln_host
wasmtime target/hello.wasm         # run standalone .wasm (no gobln_host support)
gob clean                          # remove project-local target/
gob fmt src/                       # format .gob files in place
gob fmt --check src/               # check formatting (exit 1 on diffs)
gob fmt --stdin                    # format stdin -> stdout
gob repl                           # start interactive REPL session
```

### Formatting (`gob fmt`)

`gob fmt` is a lossless, idempotent token-stream formatter (`fmt(fmt(src)) == fmt(src)`). It preserves comments, `///` / `//!` doc-comment adjacency, and multiline string interiors (`"""..."""` / `r"""..."""`). Exit codes: `0` = clean/formatted, `1` = diffs found with `--check`, `2` = usage, I/O, parse, or config error.

- `gob fmt [PATHS...]` — format files/directories in place (with no paths: formats `src/` and `tests/` inside a `gob.toml` project, or `.` skipping `target/`, `.git/`, `.gob-cache/`, `library/`, `stdlib/`).
- `gob fmt --check [PATHS...]` — check without modifying files.
- `gob fmt --stdin` — read UTF-8 source from stdin and write formatted output to stdout (cannot be combined with `PATHS`).

By default, `gob fmt` uses progressive `fn` signature wrapping (single line → break `with(...)` / `-> Ret` before params → wrap params; `{` on its own line when 2+ lines), and collapses dot-call chains ending in multi-line closures when the header fits within width (otherwise keeps `receiver.first_call()` on line 1 before wrapping subsequent calls).

Optional `[fmt]` table in `gob.toml` (defaults shown; partial tables override only specified keys; unknown keys or invalid values exit `2`):

```toml
[fmt]
max_line_width = 120            # usize (default: 120)
colon_space_after = true        # bool (default: true; `::` is always tight)
chain_max_calls_per_line = 2    # usize (0 preserves existing breaks unless > max_line_width)
chain_first_line_max_width = 60 # usize (0 always breaks before the first `.`)
lambda_body_indent = "block"    # "block" | "param_align"
lambda_closing = "same_line"    # "same_line" | "split"
lambda_delim_indent = "grouped" # "grouped" | "per_delim"
fn_param_layout = "tall"        # "tall" | "compact"
trailing_comma = "multiline"    # "multiline" | "always" | "never"
```

### Interactive REPL (`gob repl`)

`gob repl` maintains a 3-layer virtual source buffer (`preamble` / `items` / `bindings`) compiled and executed in-process via the WASI/Wasmtime pipeline, with atomic rollback on syntax, type, effect, or runtime errors (failed inputs never mutate session state or `:history`).

- **Line editing & history:** Interactive TTY sessions use `rustyline` (MIT, in-memory only) for arrow-key cursor movement and `↑`/`↓` command history; non-TTY / piped stdin falls back to `BufRead`. `Ctrl-C` clears any pending multiline buffer and returns to `gob> ` without exiting; `Ctrl-D` / EOF exits `0`. Completed multiline blocks are stored as single history entries once delimiter balance returns to `0`.
- **Meta-commands:**
  - `:help` / `:h` — show command summary.
  - `:history` — print accepted entries with line numbers.
  - `:type <expr>` — infer and display the type of `<expr>` via `gobln-typeck`.
  - `:query <args...>` (alias `:?`) — run `gob query` in-process (same flags: `--full`, `--json`, `--search`, `--limit`, `--list`, `--stdlib-dir`, `--stdlib-only`, `-h`/`--help`, `--`, positional symbols). Read-only: does not modify session layers or `:history` (still recorded in `rustyline` history). Invalid flags, unterminated quotes, or bad values print an error and return to `gob> `.
  - `:reset [all|imports|items|bindings]` (default: `all`) — `:reset` / `:reset all` clears `preamble`, `items`, `bindings`, and `:history`; `:reset bindings` clears `bindings` only (no warning); `:reset items` clears `items` only (warns on stderr if `bindings` is non-empty); `:reset imports` clears `preamble` only (warns on stderr if `items` or `bindings` is non-empty). Partial resets leave `:history` untouched as a session log; neither full nor partial resets clear `rustyline` history. Unknown targets or extra arguments print `usage: :reset [all|imports|items|bindings]` without mutating state.
  - `:quit` / `:q` — exit with code `0` (also `Ctrl-D` / EOF).
- **Multiline input:** continues with `... ` while `()`, `[]`, `{}` delimiters or multiline strings (`"""`) remain open. Wrap temporary multi-line expressions or dot-call chains in `{ ... }` to avoid premature evaluation.
- **Expression output:** `Unit` (`()`) evaluates silently; types implementing `Show` print once via `println(to_string(__repl_val))`; unshowable types (e.g., closures or nominal records without `Show`) evaluate once and print `<val: T>` (e.g., `<val: Foo>`, `<val: fn(i64) -> i64>`).
- **Persistence notes:** expressions and trailing-`;` statements are not persisted into `bindings`; previously accepted `let` bindings are re-evaluated on subsequent turns, and redefining existing `fn`/`type`/`enum` names requires `:reset` first.

Run `gob -h` for more commands and options.

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.
