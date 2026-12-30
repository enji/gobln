# Data Structures and Iteration

## Building blocks: `Vec[T]` and collections

`Vec[T]` is the Prelude growable array (`vec::*` namespace). Common operations:

```gobln
let xs: Vec[i64] = [1, 2, 3];
let ys = xs.push(4).reverse();
let v = xs.get(0usize).get_or(0);
let s = xs.slice(0usize, 2usize);
```

Collection helpers live in `std::collections::*` (each imported with `use std::collections::<name>::...;` or called via full `std::collections::<name>::...` paths; `Vec`, `map::*`, `set::*` operations are Prelude-visible). Constructors use static paths (`map::new`, `set::new`, `grid::new(...)`), and operations on an existing value use dot calls:

- `Map[K, V]` (`std::collections::map`): `map::new`, `m.insert(k, v)`, `m.get(k)`, `m.contains(k)`, `m.remove(k)`, `m.keys()`, `m.values()`, `m.update(k, default, f)`, `m.sorted_keys()`, `m.sorted_entries()`.
- `Set[T]` (`std::collections::set`): `set::new`, `s.insert(x)`, `s.contains(x)`, `s.remove(x)`, `s.to_vec()`, `s.union(other)`, `s.intersection(other)`, `s.difference(other)`, `s.to_sorted_vec()`.
- `SortedMap[K, V]` (`std::collections::sorted_map`): ordered keys, `m.min_key()`, `m.min_entry()`.
- `Deque[T]`, `Heap[T]` (signed-`i64`-safe scalar `Ord` only), `PriorityQueue[T]` (max-heap over `Vec[T]`, any `T: Ord`), `Arena[T]` + `Id[T]` (generational handles; graphs and cycles without `Rc`), `Grid[T]` (row-major 2D grid with `g.get(x, y)` / `g.set(x, y, val)` / `g.coords()` / `g.entries()`), `NonEmpty[T]`, `BitSet` (fixed-length bit vector), `Array[T, N]`, `Slice[T]`.

`HashMap` with random seeds and `LinkedList` do not exist; maps and sets are deterministic insertion-ordered flat hash tables.

## Traversal primitives

Iteration is standardized around `std::iter` (Prelude-visible) plus `std::sort`:

- Full traversals: `each(xs, |x| ...)`, `fold(xs, init, |acc, x| ...)`, `scan(xs, init, |state, x| ...)`.
- Short-circuiting traversals: `eachb`, `foldb`, `scanb`, returning `Step[A]` (`Continue(acc)` / `Stop(acc)`).
- Lazy sources and stages: `unfold(seed, |s| Option[(T, S)])`, `map`, `filter`, `filter_map`, `flat_map`, `flatten`, `take`, `take_while`, `drop`, `drop_while`, `skip_while`, `step_by`, `chain`, `zip`, `zip_with_index`, `windows`, `chunks`, `rev`, `cartesian`.
- Consumers: `collect`, `sum`, `product`, `max`, `min`, `count`, `any`, `all`, `find`, `find_map`, `position`, `nth`.
- Bounded loop helpers: `converge(init, max_steps, |s| Step) -> Option[S]`; `event_loop(init, |s| Step) -> S with(Diverge)`.

```gobln
let total = [1, 2, 3, 4].filter(|x| x % 2 == 0).map(|x| x * 10).sum();
let indexed = ["a", "b"].zip_with_index().collect();
let first_big = xs.find_map(|x| if x > 100 { Some(x) } else { None });
let with_index = xs.zip_with_index();
```

Use `zip_with_index(xs)` for indices (it yields `(T, usize)`); `enumerate` does not exist. `xs.nth(2)` and `xs.position(pred)` return `Option`.

### `Step` for early exit

```gobln
fn sum_until(xs: Vec[i64], limit: i64) -> i64 {
  xs.foldb(0i64, |acc, x| {
    if acc + x > limit {
      Stop(acc)
    } else {
      Continue(acc + x)
    }
  })
}
```

`Step::Continue` and `Step::Stop` are the qualified forms; `Step.Continue` (dot) is `E0109_FORBIDDEN_CONSTRUCT`.

### Unbounded sources and affine recipes

- `(0..)` is an unbounded `RangeFrom[T]`. Materializing or fully scanning it (`collect`, `fold`, `sum`, `count`) is `E0208_INVALID_OPERATION` unless bounded first (`take`, `take_while`, `zip` with a bounded input). Short-circuiting consumers (`foldb`, `find`, `find_map`, `position`, `nth`, `any`, `all`) can consume `(0..)` directly.
- `scan` and `scanb` return lazy fused recipes, not `Vec`s; append `.collect()` to materialize.
- A lazy recipe bound with `let` is affine and single-use: it cannot be aliased, returned, stored, passed to regular functions, or consumed inside lambdas or `handle` boundaries (`E0208_INVALID_OPERATION`). There are no first-class `Stream` or `Iterator` types.

## Loop fusion

Chained stages such as `xs.filter(p).map(f).sum()` lower to a single fused loop without intermediate `Vec` allocations. `fold`/`foldb` accumulators and `collect` destinations are fused sinks, and `guard cond;` inside traversal lambdas compiles to a branch to the continuation block:

```gobln
fn keep_positive_doubled(xs: Vec[i64]) -> Vec[i64] {
  xs.collect(|x| {
    guard x > 0;
    x * 2
  })
}
```

## Sorting

`std::sort` provides stable iterative bottom-up merge sort (`O(n log n)` worst case, `O(n)` auxiliary buffer, no recursion overflow): `merge_sort`, `merge_sort_by`, `merge_sort_by_key`, `is_sorted`, `is_sorted_by`. The `Vec` wrappers are available as methods after `use std::collections::vec;` (`xs.sort()`, `xs.sort_by(cmp)`, `xs.sort_by_key(key)`, `xs.is_sorted()`, `xs.is_sorted_by(cmp)`), alongside `xs.slice(...).sort()`, `ne.sort()`, and `Ord`-based `xs.dedup()`.

## Configuration parsing: `std::cmdopt`

For CLI applications, `std::cmdopt` offers a declarative builder (`command`, `flag`, `opt`, `pos`, `add_flag`, `add_opt`, `add_pos`, `add_subcommand`, `subcommand_required`) and typed extraction (`cmd.parse_argv(argv)`, `cmd.parse_with_env(env)`, `m.require_opt[T](name)`, `m.get_opts[T](name)`, `m.require_pos[T](name)`, `m.get_pos_many[T](name)`, `cmd.render_help()`, `cmd.render_usage()`, `cmdopt::run(cmd)`, `cmdopt::unwrap_or_exit(cmd, res)`). Constructors and chained builders use static calls (`cmdopt::command("app").add_flag(...)`); parse/extract operations are dot calls on `Command` and `Matches`. `CliError` covers help/version requests, unknown flags/options/subcommands, missing values or required arguments, and invalid values; `err.to_error()` (or `cmdopt::to_error(err)`) converts it to `Error`.
