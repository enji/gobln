# Memory and Performance

Gobln has no tracing garbage collector, no explicit references, and no smart pointers. Values are immutable from the language's point of view; the compiler recovers in-place updates through reference counting and loop fusion.

## Perceus and FBIP reference counting

- Heap values (`String`, `Vec[T]`, `Map`, `Set`, records, enums, closures) carry a reference count. Static literals have `rc = -1` and are never freed.
- Typed IR lowering inserts `RcInc` / `RcDec` using last-use analysis. When the last reference to a value is consumed by a function returning a transformation of it, the runtime updates the value in place (`rc == 1`). This is Functional But In-Place (FBIP).
- Shared values copy on write (CoW). There is no need for `Box`, `Rc`, `Arc`, `RefCell`, or unsafe references; graphs and cycles use `Arena[T]` + `Id[T]`.

Practical consequences:

- Passing a value through a chain of transformations costs one allocation as long as the value is not duplicated.
- Keeping both an original and a derived value allocates a copy for the derived value.
- `xs.push(x)` and `s.trim()` on uniquely owned values mutate in place; `let ys = xs.push(x);` consumes `xs` and returns the updated buffer.
- When you keep a small slice of a large vector long after the parent is dead, call `s.to_vec()` to detach the storage.

## In-place updates with `vec::*` and `string::*`

```gobln
let buffer = string::with_capacity(0usize);
let line = buffer.append("hello").push_char('!');
let joined = parts.join(", ");
```

`buffer.append(...)`, `buffer.push_char(...)`, and `parts.join(...)` grow the buffer in `O(N)` via FBIP. There is no `StringBuilder`. `xs.set(...)`, `xs.update(...)`, `m.insert(...)`, and `s.insert(...)` return a new value that shares or reuses the buffer according to the reference count.

## Loop fusion

Chained traversals (`filter` -> `map` -> `sum`/`collect`) do not allocate intermediate vectors. Adjacent source and stage operations fuse into one loop with a fused sink; `guard` lowers to a branch into the continuation block. Fusion is a compile-time transformation and does not change observable semantics.

## Short-circuit traversal

`eachb`, `foldb`, and `scanb` return `Step` (`Continue`/`Stop`); `find`, `find_map`, `position`, `nth`, `any`, and `all` short-circuit as well. These work on unbounded sources like `(0..)` directly because `Stop` terminates the loop. `each`, `fold`, `scan`, `collect`, `sum`, and `count` scan everything and reject unbounded sources.

## Container layout

- `Vec[T]` has a compact header (`rc`, `len`, `cap`, `elem_size`, `data_ptr`).
- Byte containers (`Vec[u8]`, `Slice[u8]`, `Array[u8, N]`) pack elements to 1 byte (`elem_size = 1`). Other narrow scalars keep a 4-byte slot floor.
- `String` is either a static literal (`rc = -1`) or a heap buffer; its UTF-8 byte length and capacity live in the header.
- `Array[T, N]` is stack-allocated when it does not escape and heap-promoted with reference counting when it escapes.
- `Slice[T]` is an immutable view sharing `Vec` storage; mutating the original triggers CoW.
- `Arena[T]` stores entries in a flat vector with generation counters (`Id[T]`); no `Rc` cycles.

## Performance checklist

- Prefer fused traversal chains over building intermediate `Vec`s.
- Use `foldb`/`find_map` for early exit rather than nested loops.
- Keep `Vec` updates in a local `let` before calling `xs.set(...)` so the reference count stays `1`.
- Use `string::with_capacity(0usize)` when a zero-allocation empty string is needed.
- Do not assume `with(Diverge)`-annotated code is faster; it only relaxes the termination proof.
- `std::bigint` and `std::regex` runtime archives are linked only when reachable after dead-code elimination.
