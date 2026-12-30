# Control Flow and Match

## `if` / `else`

`if cond { ... } else { ... }` is an expression. Without `else`, it yields `()`. `let ... else` does not exist; use `match` or `Option::get_or`.

```gobln
let label = if n % 2 == 0 { "even" } else { "odd" };
```

## `match`

`match` arms use `->` (not `=>`) and must be exhaustive (`E0205_NON_EXHAUSTIVE_MATCH`):

```gobln
match shape {
  Shape::Dot -> 0.0,
  Shape::Circle(r) -> 3.141592653589793 * r * r,
  Shape::Rect(w, h) -> w * h,
}
```

- Patterns include literals, identifiers (bindings), `_`, tuple patterns, variants, and qualified constructors (`Some(v)`, `Ok(v)`, `Shape::Circle(r)`).
- A bare identifier that matches an in-scope unit enum variant matches that variant; a colliding `const`, type, trait, or effect name is `E0204_DUPLICATE_DEFINITION`.
- Match guards are written `pattern if cond -> expr`. Guarded arms do not count as irrefutable for exhaustiveness.
- `match` patterns for standard-library enums can use full paths, for example `std::iter::Ordering::Greater`.

## `?` propagation

`expr?` unwraps `Result[T, E]` in a function declaring `with(Failed[E])`:

```gobln
fn read_trimmed(path: String) -> String with(Fs, Failed[IoError]) {
  let text = Fs::read_to_string(path)?;
  text.trim()
}
```

- `?` promotes `Result[T, E]` into `T with(Failed[E])` (equivalent to `r.or_fail()` / `Result::or_fail(r)`).
- Applying `?` directly to `Option[T]` is rejected; use `opt.ok_or(err)?`.
- Multiple error types compose as `with(Failed[E1], Failed[E2])`.

## `guard`

`guard cond;` inside a traversal lambda skips the current element when `cond` is false. It is valid only in permitted traversal callbacks (`collect`, `fold`, and related traversals); elsewhere it is `E0106_INVALID_GUARD_CONTEXT`.

```gobln
fn positive_triples(xs: Vec[i64]) -> Vec[i64] {
  xs.collect(|x| {
    guard x > 0;
    x * 3
  })
}
```

In `collect` it lowers to `if cond { Some(rest) } else { None }`; in `fold`-style traversals it keeps the previous accumulator.

## No loops: `Step` and traversals

There are no `while`, `for`, or `loop` statements. Iteration uses the bounded traversal primitives in `std::iter`, short-circuiting variants that return `Step`, and `converge` / `event_loop`:

- `Continue(acc)` (or `Step::Continue(acc)`) continues with the next accumulator.
- `Stop(acc)` (or `Step::Stop(acc)`) ends the traversal and returns `acc`.

```gobln
fn sum_until(limit: i64) -> i64 {
  (0..).foldb(0i64, |acc, x| {
    if acc + x > limit {
      Stop(acc)
    } else {
      Continue(acc + x)
    }
  })
}
```

`Step.Continue` (dot syntax) fails with `E0109_FORBIDDEN_CONSTRUCT`; use `Continue`/`Stop` or `Step::Continue`/`Step::Stop`.

`event_loop(init, |state| ...)` repeats until `Stop` and requires `with(Diverge)`. `converge(init, max_steps, |state| ...)` is the bounded form returning `Option[S]`. Recursion without `with(Diverge)` must terminate structurally or by a guarded integer reduction (`E0401_NON_TERMINATING_RECURSION`).

## `handle` and `catch`

Effectful calls are handled with `handle expr { Effect::op(args) -> resume(value), ... }`; `resume` must be single-shot and tail-resumptive (`E0211_INVALID_CONTINUATION`). `Failed[E]` errors can be caught with `catch(|| { ... })` or `handle { ... } { Failed[E]::raise(e) -> ... }`.

```gobln
fn fallback(path: String) -> String with(Fs) {
  handle { read_trimmed(path) } {
    Failed[IoError]::raise(e) -> "error: {e.message}",
  }
}
```

`catch(|| { ... })` returns `Result[T, E]` instead of handling inline.

## Exit behavior

- Normal `main` return exits with code `0`.
- An unhandled `with(Failed[E])` prints the error to `stderr` and exits with code `1`.
- `Sys::exit(code: i32) -> ! with(Sys)` exits immediately with `code`, identically on `--target wasi` and `--target native`.
