# Tooling and Caveats

## `tree-sitter-gobln`

`tree-sitter-gobln` is a separate repository providing a Tree-sitter grammar for Gobln (<https://github.com/enji/tree-sitter-gobln>).

- Grammar scope: `source.gobln`; file types: `.gob` and `.gobln`.
- Queries: `queries/highlights.scm`, `folds.scm`, `indents.scm`, `locals.scm`.
- The grammar covers `::` paths, `const`, `guard`, raw and multiline strings (`r"..."`, `"""..."""`, `r"""..."""`), top-of-file shebangs, bare `return` in `match` arms and block tails, and raw-quote expressions inside `{...}` string interpolation.

Build and test the parser:

```sh
tree-sitter generate
tree-sitter test
cc -shared -fPIC -O2 -Isrc src/parser.c -o parser.so
```

Neovim setup is documented in the repository's `doc/neovim.md`.

## Project template docs

`gob new` and `gob init` generate `doc/ai/gobln-*.md` files from `templates/project/doc/ai/`. Those files are synced from the repository's `doc/ai/` sources with the `gobln-` prefix:

- `doc/ai/cautions.md` → `gobln-cautions.md`
- `doc/ai/language.md` → `gobln-language.md`
- `doc/ai/stdlib.md` → `gobln-stdlib.md`
- `doc/ai/idioms.md` → `gobln-idioms.md`
- `doc/ai/coding-standard.md` → `gobln-coding-standard.md`

Edit the sources in `doc/ai/` (or regenerate `doc/ai/stdlib.md` with `gob doc --format ai-md -o doc/ai/stdlib.md`) and run `rake docs:sync_templates`. `rake docs:check_templates` verifies they match. Do not edit the template copies directly.

## Resolved caveat: non-capturing lambdas and effect dictionaries

Previously, `checker.rs:4773-4778` (formerly `4817-4822`) inherited enclosing `self.current_effects` when checking non-capturing lambdas passed to pure `fn(...) -> ...` parameters, causing `lower.rs:4009` to panic with ``missing effect dictionary for `Console` during IR lowering``. Both non-capturing and capturing lambdas passed to pure `fn(...)` parameters are now checked strictly against the declared `effects` row and rejected cleanly with `E0201_EFFECT_MISMATCH`.

Example that is now rejected cleanly at type-check time:

```gobln
fn takes_pure(f: fn() -> ()) {
  f()
}

fn main() with(Console) {
  takes_pure(|| {
    Console::println("hi")
  })
}
```

Keep lambdas passed to pure `fn(...)` parameters pure, or handle the effect before calling `takes_pure`.

## Other practical caveats

- `Shell::run_with` writes `stdin` synchronously. Payloads larger than roughly 64 KiB can block if the child process never reads stdin. Prefer `Shell::open`/`poll` for interactive children.
- The source-hash caches do not include the compiler version; after upgrading `gob`, pass `--no-cache` or delete `.gob-cache/`.
- `guard` is valid only inside traversal lambdas (`collect`, `fold`, and related traversals), not in ordinary function bodies (`E0106_INVALID_GUARD_CONTEXT`).
- `s.split(sep)` traps if `sep` is empty; use `s.split_whitespace()` or `s.chars()`.
- `step_by`, `windows`, and `chunks` trap when given a zero step or size.
- `xs.get(i)` returns `Option[T]`; indexing `xs[i]` returns `T` and traps on out-of-bounds, and is not available on `String` or `Map`.
- `string::index` and `string::slice` do not exist; use `s.split(sep)`, `s.split_once(sep)`, `s.lines()`, `s.strip_prefix(...)`, or byte/char vectors (`s.bytes()`, `s.chars()`).
- Recursion that is not structurally decreasing requires `with(Diverge)` (`E0212_NON_STRUCTURAL_RECURSION`).
- `builtin fn` declarations are valid only in `stdlib/*.gob`.
