# Syntax and Comments

Gobln source files are UTF-8 with the `.gob` extension. Every construct has one canonical spelling.

## Shebang, whitespace, and comments

- A shebang `#!...` at byte offset 0 is ignored, so scripts can start with `#!/usr/bin/env -S gob exec`.
- Only line comments exist: `// ...`. Block comments `/* ... */` are forbidden (`E0109_FORBIDDEN_CONSTRUCT`).
- **Module docs:** a contiguous `//!` block at the top of a file documents the module.
- **Item docs:** contiguous `///` lines immediately above a top-level `fn`, `builtin fn`, `type`, `enum`, or `effect` (no blank line in between) document that item.
- Detached or misplaced `///` / `//!` comments (separated by a blank line, before `use`/`test`, at EOF, inside function bodies, or dangling inside an `effect`) are syntax errors (`E0112_MISPLACED_DOC_COMMENT`).

````gobln
//! Module documentation goes at the top of the file.

/// Adds two integers.
///
/// # Examples
/// ```gobln
/// assert_eq(add(2, 3), 5);
/// ```
fn add(a: i64, b: i64) -> i64 {
  a + b
}
````

The first non-empty line of every `///` block must be a concise summary sentence (at most 80 characters); it is reused by `gob doc` and `gob query`. Inside `///` blocks, the only allowed Markdown headings are `# Complexity`, `# Traps`, `# FBIP`, `# Examples`, and `# Notes`.

## Identifiers and keywords

- `snake_case` identifiers name modules, variables, functions, and tuple fields.
- `PascalCase` identifiers name types, enum variants, traits, and effects.
- Keywords: `fn let const type enum effect with handle match if else guard return derive impl for use as mod test requires ensures true false bitcast retag widen narrow`.
- `while`, `loop`, `break`, `continue`, `goto`, `null`, `nil`, `do`, `mut`, `var`, `trait` are unconditionally forbidden (`E0109_FORBIDDEN_CONSTRUCT`).

## Literals

- **Integers:** decimal (`42`, `1_000`), hex (`0xFF`), binary (`0b1010`). Suffixes: `i32`, `i64` (default), `u8`, `u16`, `u32`, `u64`, `usize`. `i128` and `u128` do not exist. Out-of-range literals fail at compile time, and unsuffixed literals unify contextually with `usize` / `u*` / `i32` when expected.
- **Floats:** require a digit on both sides of the dot (`0.0`, `0.5`, `1.25f32`, `1.0e-5`). `0.` and `.5` are `E0103_INVALID_LITERAL`.
- **Characters:** `'a'`, `'\n'`, `'\''` (Unicode scalar values).
- **ASCII bytes (`u8`):** `b'a'`, `b'\n'`, `b'\x7F'`; non-ASCII characters in `b'...'` are rejected.
- **Booleans:** `true`, `false`.
- **Ranges:** `a..b` (half-open), `a..=b` (closed), `a..` (unbounded `RangeFrom[T]`). `range(a, b)` is forbidden.

### Strings, raw strings, and interpolation

- `"..."` supports `{expr}` interpolation (desugared to `Show::show(expr)`) and escapes (`\\`, `\"`, `\'`, `\n`, `\r`, `\t`, `\0`, `\{`, `\}`, `{{`, `}}`).
- `r"..."` is raw: no escapes, no interpolation.
- `"""..."""` and `r"""..."""` are multiline strings with Swift / C# 11 style automatic dedentation: the first newline after the opening `"""` is stripped; the whitespace before the closing `"""` defines the baseline indentation removed from every line.
- Inside `{expr}`, the content is verbatim Gobln source, so nested strings use ordinary unescaped quotes: `"{join(xs, ", ")}"`.
- `writer`-style single-string building is done with `string::with_capacity` (constructor) and `s.append(...)`, `s.push_char(...)`, `parts.join(...)`; there is no `StringBuilder`.

```gobln
let greeting = "Hello, {name}!";
let raw = r"no \n escapes or {interpolation}";
let sql = """
  SELECT *
  FROM users
  WHERE id = {id}
  """;
```

## Typed holes

`?` or `?snake_ident` (for example `?parse_port`) is a typed hole. `gob check` reports `E0501_TYPED_HOLE` with the expected type and in-scope `suggestions` (also in `--error-format=json`).

## Operators and precedence

From high to low: postfix call/field/tuple-index/index/`?`; unary `-`, `!`, `~`; `* / %`; `+ -`; `<< >>`; `&`; `^`; `|`; comparisons `== != < <= > >=` (non-associative, so chained comparisons are rejected); `&&`; `||`; ranges `..` / `..=` (non-associative).

- `!` applies to `bool` only; `-` is forbidden on unsigned types.
- Compound assignment (`+=`, `-=`, `*=`, ...) and reassignment (`x = expr;`) are forbidden. Use `let x = expr;` shadowing.
- Numeric conversions use `widen[T](x)`, `narrow[T](x)`, `bitcast[T](x)`, and `retag[T](x)`, or a primitive numeric `x as T` cast. Non-numeric `as` casts fail.
- Indexing `expr[index]` takes a `usize` and returns `T` directly for `Vec[T]`, `Array[T, N]`, and `Slice[T]` only; `String` and `Map` reject `[]` with `E0208_INVALID_OPERATION`. Prefer `.get(...)` for non-trapping `Option[T]` lookup.
