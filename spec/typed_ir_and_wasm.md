# Gobln Compiler Specification: Typed IR, FBIP Reference Counting, Loop Fusion, and Wasm / CLI (`typed_ir_and_wasm.md`)

This document defines **Gobln**'s Typed IR instruction set, GC-free implicit unique ownership with Perceus/FBIP reference counting, single-pass loop fusion for bounded traversals, static trait/prelude dispatch and effect dictionaries, WebAssembly memory layout, and unified target execution and hash caching in `gob build` / `gob run` / `gob test`.

---

## 1. Pipeline Separation Principle

Wasm and LLVM code generation must **never read from the AST directly**. Bidirectional inference/conversions (tuples, arrays, and `Option` auto-lifting), nominal record constructors (positional, declaration-order named with default evaluation, and expected-type tuple conversion — all lowering uniformly to `IrInst::StructNew`), `bitcast` / `retag` / `widen` / `narrow`, closed built-in trait resolution (monomorphized generics + direct static derived calls + unified float total order), first-argument type-directed static dispatch (lowering directly to `IrInst::Call`), loop fusion, effect dictionary passing, and FBIP reference-count insertion are all completed during `Typed AST -> Typed IR` lowering.

```text
Source (.gob)
  └─> [1. Lexer & Parser]      -> Raw AST (Byte Spans, Shebang-stripped, `::` paths)
  └─> [2. Resolver & Typeck]   -> Typed AST (Bidirectional Inference, Closed Traits, Static Dispatch, Effects, Totality, Contracts)
  └─> [3. IR Lowering]         -> Typed IR (Flat CFG, Direct Calls / Effect Dicts, Fused Loops, FBIP RC, No-GC)
        ├─> [4a. Wasm Backend] -> .wasm binary (`wasm-encoder` + WASI / Web, No WasmGC) [PRIMARY]
        └─> [4b. LLVM Backend] -> Native binary (LLVM IR text + `opt` + `llc`) [SECONDARY]
```

---

## 2. GC-Free Memory Model: Acyclic DAG and Perceus / FBIP Reference Counting

Gobln has **no tracing GC and no cycle detector**.

1. **Acyclic Heap DAG:**
   Semantic immutability ensures newly allocated objects can reference only pre-existing objects, keeping the heap reference graph a strict DAG. Cyclic structures are represented with `Arena[T]` + `Id[T]`.
2. **Implicit Unique Ownership and Perceus / FBIP:**
   Heap objects carry a common 8-byte header `[rc: i32, meta: i32]` on 32-bit Wasm (16-byte header on 64-bit native; static literals use an immortal sentinel `rc = -1`).
   - `rc == 1` (unique owner): Updates perform **in-place mutation (`StructSetInPlace` / `ArraySetInPlace`)** without a new allocation and deterministically free via `RcDec` immediately after last use.
   - `rc > 1` (shared): Automatically performs copy-on-write and emits `RcDec` for the previous object.
   - **Borrow inference:** Arguments not consumed or returned by a function are inferred as `Ownership::Borrowed`, eliding caller/callee `RcInc`/`RcDec` pairs.
3. **Forbidden Runtime Representations:**
   Do NOT use `Box`, `Rc`, `Arc`, `Cell`, `RefCell`, `Mutex`, `&[T]`, `&str`, `Cow`, `LinkedList`, random-seeded `HashMap`, or raw pointers for Gobln runtime representations.

---

## 3. Typed IR Data Structures and Instruction Set

### 3.1 IR Types (`IrType`)

```text
IrType ::=
  | Unit
  | I32 | I64 | U8 | U16 | U32 | U64 | Usize | F32 | F64 | Bool
      // No `I128`/`U128`. `U8`/`U16`/`U32`/`char` lower as `i32`; `Usize` lowers as `i64`
      // on both Wasm and Native (exception: `4B i32` inside Wasm32 unboxed `Vec[POD]`/`Slice[POD]` fields).
  | StringPtr                             // 8B header (Wasm) / 16B header (Native) + UTF-8 bytes
  | StructPtr(StructId)                   // record / anonymous tuple
  | EnumPtr(EnumId)                       // sum type with payloads (`[rc, tag, ...]`)
  | EnumScalar(EnumId)                    // zero-payload enum (heap-free `i32` tag)
  | InlineArray(ArrayLayoutId)            // stack/inline fixed-size `Array[T, N]` (heap RC-promoted on escape)
  | VecPtr                                // heap FBIP contiguous `Vec[T]` / `Arena[T]` / `NonEmpty[T]`
  | SlicePtr                              // FBIP RC-backed immutable view `Slice[T]`
  | DequePtr                              // heap FBIP ring-buffer `Deque[T]`
  | MapPtr                                // heap FBIP deterministic fixed-seed flat hash `Map[K, V]` / `Set[T]`
  | SortedMapPtr                          // heap FBIP sorted contiguous `SortedMap[K, V]`
  | HeapPtr                               // heap FBIP binary min-heap `Heap[T]`
  | GridPtr                               // heap FBIP 2D flat row-major `Grid[T]`
  | BitSetPtr                             // heap FBIP dense `BitSet`
  | DictPtr                               // static immortal trait dictionary pointer
  | EffectDictPtr                         // RC algebraic effect dictionary pointer (`[rc, n_ops, env_ptr, slot_0, ...]`)
  | RawPtr                                // opaque C ABI raw pointer (`std::ffi::RawPtr`)
  | OutBufPtr                             // C ABI out-parameter buffer pointer (`std::ffi::OutBuf[T]`)
  | ManagedPtr                            // FBIP RC C handle (`std::ffi::ManagedPtr`)
  | BigIntPtr                             // RC arbitrary-precision signed integer (`std::bigint::BigInt`)
  | RegexPtr                              // RC compiled regular expression handle (`std::regex::Regex`, `RcKind::Regex = 12`)
  | FnPtr                                 // 2-word fat pointer `(code, env_ptr)`: packed `i64` (Wasm) / `{ ptr, ptr }` (LLVM)
```

### 3.2 Core Instructions (`IrInst`)

- **Constants and moves:** `ConstI32`, `ConstI64`, `ConstU64`, `ConstF32`, `ConstF64`, `ConstBool`, `ConstStr`, `Copy`
- **Arithmetic and logic:** `BinOp` (signed/unsigned `+`/`-`/`*` and integer `sum`/`product` lower with overflow/underflow `Trap`; `%` supports both integers and floats via Wasm `a - trunc(a / b) * b` / LLVM `frem`; `saturating_sub` lowers to saturating subtraction; integer `>>` performs arithmetic shift for signed and logical shift for unsigned with `rhs & (W - 1)` shift masking; float `==`/`<`/`<=`/`>`/`>=` lower via total-order normalization over raw IEEE `FloatIeeeEq`; IEEE 754-2019 `FloatMin`/`FloatMax` lower to Wasm `f32.min`/`f64.min`/`f32.max`/`f64.max` and LLVM `@llvm.minimum.*`/`@llvm.maximum.*` with no fast-math flags), `UnOp`
- **Explicit conversions:** `Bitcast` (same-bit-width primitive bit reinterpretation via Wasm `reinterpret` / LLVM `bitcast` or zero-instruction int-sign reinterpretation), `Widen` (lossless widening), `NarrowCast` (checked narrowing after range guard branch). `retag[Target](expr)` lowers to a zero-cost `Copy` that transfers ownership in `rc.rs` / `borrow.rs` while preserving `rc == 1` uniqueness for FBIP in-place updates.
- **Tuples / records:** `StructNew` (uniform target for positional `Point(1, 2)`, declaration-order named `Point(x: 1, y: 2)`, and expected-type tuple `let p: Point = (1, 2);`), `StructGet`, `StructSetInPlace`
- **Enums:** `EnumNew`, `EnumTag`, `EnumPayloadGet`
- **Arrays / collections:** `InlineArrayNew`/`Get`/`Set`, `VecNew`, `VecWithCapacity` (`cap == 0` performs zero data buffer allocation), `VecFromInlineArray`, `VecLen`, `VecGetRaw`/`Opt`, `VecPush`, `VecSet`, `VecPop`, `VecEnsureUnique`, `VecSwap` (FBIP in-place when `rc == 1`, CoW when `rc > 1`, traps on out-of-bounds), `VecAppend` (FBIP buffer reuse when `xs` has `rc == 1`, zero element RC traffic when `ys` also has `rc == 1`, `RcInc` per copied element when `ys` is shared), `VecReverse`, `VecTruncate`, `VecDropElems`, and `SliceFromVec`/`SliceFromSlice` (traps if `start > end || end > len`) / `SliceToVec` (`RcInc` per copied heap element). Higher-level `Vec` operations lower directly to Typed IR loops before backend emission:
  - `vec::update(xs, idx, f)` traps if `idx >= len(xs)`, mutates in-place via `VecSet` when `rc == 1` (CoW when `rc > 1`), and propagates callback effects.
  - `vec::sort_by_key(xs, key)` evaluates `key` once per element in order, performs bottom-up iterative stable merge sort on an `i64` index array, drops all computed heap-RC keys via `VecDropElems`, ensures `xs` uniqueness via `VecEnsureUnique`, and applies the permutation in-place via cycle-walk `VecSwap` (zero element RC traffic).
  - `vec::dedup(xs)` calls `VecEnsureUnique` (`rc == 1` in-place, `rc > 1` CoW), compacts consecutive duplicates with `VecSwap`, and shrinks length via `VecTruncate`.
  - `vec::binary_search(xs, target)` lowers to an `O(log n)` loop returning `Ok(idx)` or `Err(insert_idx)`.
  - `vec::permutations`, `vec::combinations`, and `vec::next_permutation` lower to iterative lexicographic loops (`vec::next_permutation` updates `xs` in-place via `VecSwap` when `rc == 1` and cleanly drops `xs` on single-predecessor `None` exits).
  - **Container overflow and out-of-bounds traps (`88ec714`, `ed954c4`):**
    - `VecWithCapacity` and `VecRepeatByte` overflow checks (`88ec714`): on Native LLVM (`crates/gobln-llvm/src/codegen.rs`), `cap` / `count` are guarded with `icmp ugt i64 ..., 9223372036854775807` (`i64::MAX`), branching to `call void @llvm.trap(); unreachable`, and `gob_vec_new` (`crates/gobln-runtime/src/lib.rs`) checks `c.checked_mul(es)` and traps via `gob_contract_trap("out of memory / capacity overflow")` (exit code `102`). On Core Wasm (`crates/gobln-wasm/src/codegen.rs`, `crates/gobln-wasm/src/runtime.rs`), unsigned `cap` / `count > 0x7FFF_FFFF` (`i32::MAX`) traps with `"capacity overflow"` before `i32.wrap_i64`, and `fn_vec_new` traps with `unreachable` when `(init_cap as u64) * (elem_size as u64) > 0x7FFF_FFFF` (resetting both `init_cap` and byte size to `0` when `init_cap <= 0`).
    - Unified Native OOB traps for `Vec`, `InlineArray`, and `Deque` (`ed954c4`): inline LLVM emission (`crates/gobln-llvm/src/codegen.rs`) checks `icmp uge i64 idx, len` and branches to `call void @llvm.trap(); unreachable` for `InlineArrayGetDyn`, `InlineArraySet`, and `VecGetRaw` (matching Core Wasm traps). Native runtime helpers (`crates/gobln-runtime/src/lib.rs`) `gob_vec_get_raw`, `gob_vec_set64`, `gob_vec_set128`, `gob_vec_set_bytes`, and `gob_deque_get_raw` check `idx < 0 || idx >= len` and call `gob_contract_trap("index out of bounds")` (exit code `102`) instead of ignoring out-of-bounds writes or reading past bounds. Note the Native trap exit mechanism difference: inline LLVM bounds/count traps emit `@llvm.trap()` (signal abort), whereas runtime helper traps call `gob_contract_trap` (stderr message + exit code `102`).
- **FBIP reference counting:** `RcInc`, `RcDec`, `RcIsUnique`
- **Calls:** `Call`, `CallIndirect`
- **Terminators (`Terminator`):** `Jump`, `Branch`, `Switch`, `Return`, `Trap`

---

## 4. Bounded Traversals and Single-Pass Loop Fusion

### 4.1 Full, Intermediate, and Short-Circuiting Primitives (Prelude)

Rather than Rust-style `Iterator` traits or lazy adapter structs, standard function/pipeline calls fuse into single loops during Typed IR lowering (with fallback behavior for standalone calls).

| Primitive                                                                         | Category                      | Semantics & Lowering                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           |
| :-------------------------------------------------------------------------------- | :---------------------------- | :------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `map`, `filter`, `filter_map`, `flat_map`, `flatten`, `step_by`, `zip_with_index` | Intermediate transform        | Element mapping, predicate filtering, `Option` unwrapping filter, nested single-pass flattening (`flat_map` fuses nested ranges/pipelines/collections directly with zero intermediate `Vec` allocation; `flatten` flattens nested iterables), strided sampling (`step_by(step: usize)` traps before loop entry if `step == 0`), and 0-based `(T, usize)` indexing (`enumerate` is removed)                                                                                                                     |
| `chain(xs, ys)` / `zip(xs, ys)`                                                   | Multi-source fused transform  | Sequential concatenation (`chain` feeds `xs` then `ys` into downstream stages/sinks with zero intermediate combined `Vec`) and lockstep pairing (`zip` uses pull cursors / push-pull fusion to stop at the shorter input with zero intermediate `Vec`; bounded when at least one input is bounded)                                                                                                                                                                                                             |
| `string::bytes` / `string::chars` / `windows(xs, size)` / `chunks(xs, size)`      | Lazy source transform         | Lazy UTF-8 byte/scalar iteration; overlapping sliding `Slice[T]` windows (`windows`) and contiguous non-overlapping `Slice[T]` chunks (`chunks`, final chunk may be shorter) over `Vec[T]` or `Slice[T]`. Both trap before loop entry if `size == 0`, return `[]` when empty (or `len < size` for `windows`), share `backing_vec` with CoW safety when materialized, and reuse a stack `SliceViewAlloc` with zero heap `Slice` header allocations when non-escaping in a fused pipeline                        |
| `take`, `take_while`, `drop`, `drop_while` (`skip_while`), `rev`                  | Short-circuit, skip & reverse | Early exit to `bb_exit` at count limit, skip leading elements to `bb_next`, or reverse traversal (fuses directly after `Range`/`Vec`/`Slice`/`Array`/`windows`/`chunks` sources into an underflow-safe descending zero-allocation single-pass loop; in-place reverse when `rc == 1` and CoW when shared for standalone `rev(vec)`; rejects unbounded `RangeFrom`)                                                                                                                                              |
| `collect(xs)` / `collect(xs, \|x\| ...)`                                          | Materialize / map-collect     | Type-directed materialization or `guard`-filtered mapping into built-in target container (`Vec`, `Set`, `Map`, `Deque`, or `String` from `char`, fusing into a single-pass loop; rejects unbounded `RangeFrom`)                                                                                                                                                                                                                                                                                                |
| `each(xs, \|x\| ...)`                                                             | Full effect consumer          | Full traversal for side effects such as `Html`/`Console` (returns `()`; rejects unbounded `RangeFrom`)                                                                                                                                                                                                                                                                                                                                                                                                         |
| `fold(xs, init, \|acc, x\| ...)`                                                  | Full fold consumer            | State reduction; keeps `acc` unchanged when `guard` is false (rejects unbounded `RangeFrom`)                                                                                                                                                                                                                                                                                                                                                                                                                   |
| `unfold(seed, \|s\| Option[(T, S)])`                                              | Lazy fused source             | Compile-time `MayTerminate` fused recipe source (`PreLoweredSource::Unfold`); zero runtime `Stream` boxing, `take(n)` enforces check-before-step (`take(0)` runs 0 steps, `take(5)` runs at most 5), and Phase 1+2 SROA eliminates `Option[(T, S)]` / tuple state boxing. Sets `FnEffectFlags::MAY_DIVERGE` when consumed                                                                                                                                                                                      |
| `scan(xs, init, \|state, x\| ...)`                                                | Lazy stateful scan            | Prefix scan returning a fused recipe (`FusedRecipe`, Rust `scan` order: emits `next_state` after each step, does not emit `init`; preserves upstream boundedness). Emits `VecWithCapacity` when consumed by `.collect()` with known input length; `take(n)` immediately following `scan` enforces check-before-step                                                                                                                                                                                            |
| `sum(xs)` / `product(xs)` / `max(xs)` / `min(xs)` / `count(xs)`                   | Aggregate consumers           | `Numeric` sum/product (with integer overflow trap), `Ord` max/min (`Option[T]`), and `usize` count with zero intermediate allocation (rejects unbounded `RangeFrom` / `Unbounded` recipes)                                                                                                                                                                                                                                                                                                                     |
| `eachb`, `foldb`, `scanb`, `find`, `find_map`, `position`, `nth`, `any`, `all`    | Early-exit / short-circuit    | Directly accept `RangeFrom[T]` (`0..`) and `Unbounded` recipes. `eachb(xs, \|x\| Step[()])`, `foldb(xs, init, \|acc, x\| Step[Acc]) -> Acc`, `scanb(xs, init, \|state, x\| Step[State])` (lazy `MayTerminate` recipe emitting `last_state` on `Stop(last_state)` before jumping to `stop_bb`; `.collect()` materializes `Vec[State]`), `find_map` (first `Some(u)`), `position` (first matching `0`-based index), and `nth(xs, n: usize)` (direct `0`-based early exit without evaluating subsequent elements) |

### 4.2 Single-Pass Loop Fusion Algorithm

Chains such as `(1..1000).filter(|x| x % 3 == 0 || x % 5 == 0).map(|x| x * 2).take(10).sum()`, `(1..=5).flat_map(|n| 0..n).take(5).sum()`, and `(0..).foldb((0, 1, 2), |(acc, a, b), _| ...)` fuse during `Typed AST -> Typed IR` lowering into `Source -> 0+ FusedStage -> FusedSink`—a **single-pass loop with zero intermediate `Vec` allocations**:

- **Pre-loop evaluation, trap checks, and bounds-check elision:** Evaluates source length (`Range`, `RangeFrom`, `Vec`, `Slice`, `Array`) and runtime guard traps (`step_by(0)`, `windows(0)`, `chunks(0)`) once before loop entry, and emits unchecked indexing (`VecGetRaw` / `SliceGetRaw` / `InlineArrayGetDyn`) inside the loop body.
- **Nested & multi-source fusion (`flat_map`, `flatten`, `chain`, `zip`):** `ConsumerFrame` tracks separate `stop_bb` targets so upstream `take`/`take_while` stages inside `chain` or `flat_map` transition cleanly while downstream `take`/short-circuit sinks exit the entire pipeline. `flat_map` fuses nested ranges, pipelines, and inlined pure helper functions directly into nested IR loops without allocating per-element intermediate `Vec`s; `zip` fuses lockstep sources via pull cursors (and push-pull fusion when one operand contains an unbounded `flat_map`/`flatten`).
- **Stack-view elision for `windows` and `chunks`:** Escape analysis (`frames_escape_view`) detects non-escaping fused consumers (`sum`, `product`, `count`, `map`, `fold`, `each`, `position`, `flatten`, etc.) and reuses a single stack `SliceViewAlloc` (`SliceViewSet`) with zero heap `Slice` header allocations per iteration; escaping or materialized `Vec[Slice[T]]` uses RC-backed `SliceFromVec`/`SliceFromSlice` preserving CoW safety.
- **Inlining lambdas and named functions:** Inlines both Rust-style lambdas `|x| ...` and named local functions (e.g., `xs.filter(is_even).map(double)`) into the loop body with alpha-renaming to avoid variable collisions.
- **Eliminating `Step` boxing and scalarizing tuple state:** Lowers `Continue(v)` / `Stop(v)` in tail position directly to state updates (including appending `last_state` in `scanb`) plus `Jump`, eliminating `EnumNew(Step)` inside the loop. When `foldb` accumulator state is a scalar-only tuple (e.g., `(i64, i64, i64)`), splits fields into scalar locals to avoid per-iteration `StructNew` and enable LLVM SROA register promotion after loop exit.
- **Pre-allocation on known size (`VecWithCapacity`):** When `collect()` or `scan` is the sink, source length is known, and no length-uncertain stage (`filter`, `filter_map`, `flat_map`, `flatten`, `step_by`, `take_while`, `drop_while`, `collect(..., |x| { guard ... })`) is present, allocates the output `Vec` once with exact capacity (reflecting `drop`/`take`).
- **RC and borrow integration:** Gives each skip branch (`filter`, `filter_map` `None`, `find_map` `None`, etc.) and `stop_bb` (where `None` is constructed lazily only on exhaustion) a single predecessor block so last-use RC analysis cleanly releases temporaries (`Option`, inner `Vec`, etc.) with zero leaks.

---

## 5. WebAssembly Memory Layout and `gob` CLI Execution Model

### 5.1 Wasm Linear Memory (Non-WasmGC)

```text
0x0000_0000 .. 0x0000_00FF : Reserved / null-pointer guard
0x0000_0100 .. <data_end>  : Static data segment (string literals, static dicts; rc = -1)
<heap_base> .. <mem_end>   : 8-byte aligned heap ($heap_ptr bump; free-list reuse in Phase 2)
```

- **Records / tuples:** `[rc: i32 (+0), size: i32 (+4), field_0 (+8), ...]`
- **Enums with payloads:** `[rc: i32 (+0), tag: i32 (+4), payload_0 (+8), ...]`
- **Zero-payload enums:** Plain `i32` tags (zero heap allocation)
- **Strings (`String`):**
  - Static literals (data segment): `[rc: i32 = -1 (+0), len: i32 (+4), bytes (+8..)]`
  - Dynamic FBIP strings (heap): `[rc: i32 (+0), len: i32 (+4), cap: i32 (+8), data_ptr: i32 (+12)]` (mutates in place when `rc == 1` and `len + add <= cap`; doubles and frees old buffer when `rc == 1` and growing; performs Copy-on-Write into a fresh heap `String` when `rc > 1` or on static literals; `string::with_capacity(0)` returns a static empty sentinel with zero heap allocation; used by `string::with_capacity`, `string::append`, `string::push_char`, `string::from_bytes`, `string::from_chars`, `string::replace`, `string::join`, and single-buffer string interpolation).
  - Strict parsing, UTF-8 validation & M2 `O(1)` buffer steal (`365cf87`, `49c57d9`): `string::parse[T]` / `string::parse_radix[T]` lower integer/bool parsing directly in Typed IR with non-trapping range checks and `StringParseFloat` for IEEE-754 `f32`/`f64` parity across WASI and Native; `string::from_bytes` performs two-pass RFC 3629 validation with zero heap allocation on invalid UTF-8 and lowers Pass 2 to consuming `IrInst::StringFromUtf8Bytes` (steals `data_ptr`/`len`/`cap` in `O(1)` when `Vec[u8]` has `rc == 1`, returns static empty sentinel when `len == 0` while calling `rc_dec` so `cap > 0` buffers never leak, and falls back to `O(N)` `memcpy` + `rc_dec` when `rc >= 2`). Non-fused `string::bytes(s)` lowers to consuming `IrInst::U8VecFromString` (`O(1)` steal when `s` is a unique heap `String` with `rc == 1`, `O(N)` `memcpy` + `rc_dec` for static `rc == -1` literals and shared `rc >= 2` strings; fused `SourceLoop::StringBytes` is unchanged). Native `gob_str_from_u8_vec_unchecked` / `gob_u8_vec_from_str` (`GobString` `32 B`, `GobVec` `48 B`) and Wasm `RT_STR_FROM_U8_VEC = 73` / `RT_U8_VEC_FROM_STR = 74` share identical semantics. `string::split(s, sep)` enforces `requires len(sep) > 0` with a deterministic runtime `Trap` on `sep == ""`.
  - Wasm float formatting & runtime table indices (`crates/gobln-wasm/src/runtime.rs`, `math_rt.rs`): `RT_STR_FROM_F64 = 43` uses an exact table-free, libc-free Dragon4 shortest round-trip decimal formatter matching Native `gob_str_from_f64`; `IrInst::FloatFormatFixed` lowers to `RT_STR_FORMAT_FIXED_F64 = 72` (shift-and-multiply, round-half-to-even, traps if `digits > 1024`). Current Wasm index bases: `RT_STR_FROM_U8_VEC = 73`, `RT_U8_VEC_FROM_STR = 74`, `USER_FUNC_BASE = 75`, `TYPE_START = 75`, `TYPE_THUNK_1..4 = 76..79`, `USER_TYPE_BASE = 80`.
  - WASI `Console::println` (`emit_wasi_write_all`): emits a 1-iovec (`iovs_len = 1`) `fd_write` loop for payload and trailing `"\n"`, trapping on `errno != 0`, `n == 0`, or `n >u len`.
- **Arrays, Vectors, Slices, and Hash Collections (`Array[T, N]` / `Vec[T]` / `Slice[T]` / `Map[K, V]` / `Set[T]`):**
  - `Array[T, N]` (Option B1): uses a uniform header (`[rc: i32 (+0), total_size: i32 (+4), data (+8)]`, align 8 on Core Wasm; `[rc: i64 (+0), total_size: i64 (+8), data (+16)]`, align 16 on Native LLVM). Non-escaping local arrays stay on the stack with `rc = -1` (immortal sentinel; RC elements recursively dropped via `InlineArrayDropElems`; non-loop-carried Wasm shadow-stack slots are hoisted to the function prologue matching LLVM entry `alloca`). Escaping arrays—promoted by `promote_escaping_inline_arrays` on `Return`, struct/enum fields, containers, closures, effect dicts, escaping calls, nested inner arrays, and `Copy` of RC-element arrays—allocate on the heap (`rc = 1`) and drop via array drop thunks. `InlineArrayFromVec` (`array::from_vec`) allocates a heap RC box on `Some` and allocates nothing on `None`.
  - `Vec[T]` uses `[rc(+0), len(+4), cap(+8), elem_size(+12), data_ptr(+16)]`. `[u8]` containers (`Vec[u8]`, `Slice[u8]`, `Deque[u8]`, `Array[u8, N]`) pack elements to `1 B` (`load i8` + `zext` / `store i8` `align 1` on Native LLVM; `i32.load8_u` / `i32.store8` `align 0` on Core Wasm), matching `String` byte buffers. Other narrow scalars (`u16`, `bool`, `i32`, `u32`, `f32`), `Grid`, `Map`, and `Set` keep a `4 B` slot floor. Pure-scalar flat POD structs (`MAX_INLINE_POD_BYTES = 128`, `MAX_INLINE_POD_FIELDS = 16`, natural alignment, stride floored at 4B, `tag = 0`) are stored unboxed inline inside `Vec[T]` and `Slice[T]`, excluding `Unit`, `is_closure_env`, `is_c_repr`, empty structs, nested `StructPtr`/`EnumPtr`, `InlineArray`, `FnPtr`, and RC/raw/opaque pointer types.
  - **Wasm32 `Vec[POD]` / `Slice[POD]` `Usize` constraint:** On `PodTarget::Wasm32`, `IrType::Usize` occupies 4B (`i32`, converted via `i32.wrap_i64` / `i64.extend_i32_u`) inside unboxed `Vec[POD]` / `Slice[POD]` versus 8B (`i64`) inside boxed `StructPtr` (`wasm_pod_matches_boxed` falls back to field-by-field copy for `U8`, `U16`, and `Usize`). `usize` values exceeding `u32::MAX` wrap to 32 bits inside `Vec[POD]` / `Slice[POD]` on Wasm32.
  - `Slice[T]` uses an RC-backed immutable view `[rc(+0), backing_vec(+4), data_ptr(+8), len(+12)]` sharing `Vec` storage and triggering CoW on original `Vec` mutation.
  - `Map[K, V]` and `Set[T]` use a deterministic fixed-seed flat hash / IndexMap layout for $O(1)$ lookup and deterministic contiguous iteration.
- **Test block DCE and `gob test`:** `gob build` and `gob run` strip unreachable `test "..." { ... }` blocks and test-only code. `gob test [path]` runs each `test` block as an entry point using the shared target resolution (`--target` -> `gob.toml` -> `wasi`).

### 5.2 `gob.toml`, CLI Target Matrix, Cache Systems, and `gob clean`

Default target configuration generated by `gob new` / `gob init` in project-root `gob.toml`:

```toml
[build]
# Explicit default target: "llvm" (native) or "wasi" (WASI .wasm + gobln_host)
target = "llvm"
```

- **Target precedence (shared by `gob build`, `gob run`, and `gob test` for `.gob` sources):**
  1. CLI flag `--target <llvm|native|wasi|web>` (`native` is accepted as an alias for `llvm`)
  2. `[build].target` in nearest ancestor `gob.toml` (unknown values fail cleanly)
  3. Built-in default `llvm` (`Target::Native`) — also used when `[build]` or `target` is omitted
- **Flat `target/` layout (no `debug`/`release` or per-target subdirectories):** Project outputs are identified by filename/extension: `target/<pkg>` for `llvm`/`native`, `target/<pkg>.wasm` for `wasi`/`web`.
- **`gob clean [--dry-run]`:** Resolves the project root via `gob.toml`, prints status if `target/` is absent, and removes only `<project_root>/target/` after verifying via `symlink_metadata` + `canonicalize` that it is not a symlink, is a directory strictly inside the project root, and is not `/`, `$HOME`, or equal to the project root.

#### Command-to-Target Resolution Matrix

| Command                                               | Resolved Target                              | Notes                                                                                                                                                                        |
| :---------------------------------------------------- | :------------------------------------------- | :--------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `gob build`                                           | `gob.toml` `[build].target` → default `llvm` | Writes flat `target/<pkg>` or `target/<pkg>.wasm`.                                                                                                                           |
| `gob build --target llvm` / `native` / `wasi` / `web` | Explicit CLI flag                            | Overrides `gob.toml`; `--reactor` requires `wasi`/`web`.                                                                                                                     |
| `gob run` (project root)                              | `gob.toml` `[build].target` → default `llvm` | Runs `<project>/src/main.gob` with source-hash cache unless `--no-cache` (no deprecation warning).                                                                           |
| `gob run <file>` _(deprecated)_                       | Delegates to `gob exec <file>`               | Prints deprecation warning to `stderr` pointing to `gob exec <file>` and delegates identically.                                                                              |
| `gob exec <file.gob>`                                 | `gob.toml` `[build].target` → default `llvm` | Single-file execution; `--target llvm\|wasi` overrides `gob.toml` (`web` is not directly runnable); rejects `--allow-precompiled`.                                           |
| `gob exec app.wasm`                                   | Fixed `wasi` (`gobln_host`)                  | Content-detected (`\0asm\x01\x00\x00\x00`); rejects `--target`, `--no-cache`, and `--allow-precompiled`. Validates optional `"gobln_abi"` custom section (`b"wasi-abi-v4"`). |
| `gob exec --allow-precompiled app.cwasm`              | Fixed `wasi` (`gobln_host`)                  | Content-detected via `Engine::detect_precompiled`; refused without flag, rejects `--target` / `--no-cache`, deserializes from the already-read byte slice to avoid TOCTOU.   |
| `gob clean [--dry-run]`                               | N/A                                          | Removes only the resolved project's `target/` directory safely.                                                                                                              |

#### Cache Systems Inventory & Invalidation Rules

1. **Source compilation cache — Wasm (`compile_cached` / `source_cache_key` in `crates/gobln-cli/src/runner.rs`):**
   - Path: `<project_root>/.gob-cache/<hash>.wasm` (or `<temp_dir>/gob-cache/<hash>.wasm` outside a project).
   - Key: 128-bit FNV-1a over `WASI_ABI_TAG` (`b"wasi-abi-v4"`), `target.as_str()`, and `.gob` source bytes. Note: does **not** include compiler version or binary mtime.
   - `--no-cache` bypasses reading and writing this cache.
2. **Source compilation cache — Native (`compile_native_cached` / `native_cache_key` in `crates/gobln-cli/src/native.rs`):**
   - Path: `<project_root>/.gob-cache/<hash>.bin` (or `<temp_dir>/gob-cache/<hash>.bin` outside a project), written via `<hash>.<pid>.tmp` atomic rename.
   - Key: 128-bit FNV-1a over `b"native-v2"`, `.gob` source bytes, `[ffi].links`, `[ffi].search_paths`, and `[ffi].c_sources` path + file bytes. Note: does **not** include compiler version or binary mtime.
   - `--no-cache` compiles to `<temp_dir>/gob_run_<pid>_<seq>.bin` and deletes it after execution.
3. **Doctest `.cwasm` cache (`crates/gobln-cli/src/doc.rs` / `WasiCapturedRunner::run_captured_cached`):**
   - Path: `$XDG_CACHE_HOME/gobln/doctest/<fingerprint>/` (when non-empty & absolute), else `$HOME/.cache/gobln/doctest/<fingerprint>/` (Unix), else `%LOCALAPPDATA%\gobln\doctest/<fingerprint>/` (Windows), else UID-scoped `<temp_dir>/gobln-doctest-<uid>/<fingerprint>/`.
   - Fingerprint: 128-bit FNV-1a over `b"doctest-cache-v1"` (or `b"project-doctest-cache-v1"`), `CARGO_PKG_VERSION`, `current_exe()` size + mtime nanoseconds, and all sorted source `(path, source)` pairs. Entries are `<source_cache_key(Target::Wasi, &dt.program)>.cwasm`.
   - Pruning & safety: refuses symlink or wrong-UID directories; prunes old hex fingerprint dirs keeping at most `DOCTEST_CACHE_MAX_KEEP = 8` and skipping entries younger than `DOCTEST_CACHE_MIN_AGE = 600s`. Trusted because the cache is scoped to the per-user dir and exact compiler binary fingerprint.
4. **Direct `.wasm` / `.cwasm` execution (`run_wasi_artifact_with_args`):**
   - Uses **no** persistent cache (which is why `--no-cache` is rejected as compile-only).
   - `.wasm` checks the optional `"gobln_abi"` custom section (`b"wasi-abi-v4"` — error with rebuild hint on mismatch, `stderr` warning if absent) before safe `Module::new` validation.
   - `.cwasm` requires `--allow-precompiled` and relies on Wasmtime's own metadata compatibility check during `unsafe Module::deserialize`.
5. **Cargo & scratch conventions:** Use `$CARGO_HOME` and `$HOME/.cache/` for large scratch builds/artifacts rather than RAM-backed `/tmp`.

- **Structured JSON diagnostics (`--error-format=json`):**
  - Supported across `gob build`, `gob run`, and `gob test`, emitting `error_code`, `span`, `ast_path`, `expected`, `actual`, `hint`, and (for `?hole`) `suggestions`.
- **In-memory execution for WASI:** On cache miss for WASI, `gob run` builds `.wasm` in memory, writes it to cache, binds standard WASI Preview 1 imports (`proc_exit`, `fd_write`, `fd_read`, `clock_time_get`, `args_sizes_get`, `args_get`, `environ_sizes_get`, `environ_get`) plus remaining `gobln_host` imports only when reachable post-DCE (`23` core ops including `shell_stream_{spawn,poll,stop}` + `11` on-demand `regex_*` ops = `34` total; see `spec/wasm-host-abi.md`) in the embedded `wasmtime` runtime, runs `_start`, and propagates the exit code to the host process. Standalone `Console`-only modules (`print`, `println`, `eprint`, `eprintln`, `read_line`) emit zero `gobln_host` imports.

---

## 6. Phase 5: LLVM Native Backend (`--target native`), Runtime, and Optimizations

### 6.1 Pipeline Separation and Object Emission (`gobln-llvm`)

- `gobln-llvm` takes **only `gobln-ir::IrModule` (`Typed IR`)** as input; direct AST code generation is forbidden.
- Lowers `Typed IR` -> 64-bit native LLVM IR -> LLVM `opt -S -passes='default<O2>'` (or `O3`) -> `llc -filetype=obj -relocation-model=pic` to emit native `.o` files.
- Applies the same reachability DCE across `gob build --target native`, `gob run --target native`, and `gob test --target native`, stripping unused stdlib functions and `test` blocks from production binaries.

### 6.2 Native Runtime (`gobln-runtime` `staticlib`)

- Links `libgobln_runtime.a` (zero-dependency pure Rust `staticlib`; rebuild explicitly via `cargo build --offline -p gobln-runtime` / `--release` — not via `--bin gob` — and isolate `alloc-telemetry` in `target/rt-telemetry`) providing:
  - **System-allocator FBIP RC memory management:** 16-byte header `[rc: i64 (+0), meta_or_tag: i64 (+8)]` (`rc = -1` for static literals and stack-promoted objects), `rc == 1` in-place updates, deterministic `rc == 0` teardown (invoking registered C destructors for `RcKind::ManagedPtr`), and optional `alloc-telemetry` counters (`gob_get_alloc_count` / `gob_get_live_allocs`, off by default in release builds).
  - **Native direct I/O and process control:** Host implementations for `Console`, `Fs`, `Clock`, `Shell` (`Shell::run` / `Shell::run_with` returning `Result[CmdOutput, IoError]` with `code: Option[i32]` and lossy UTF-8 stdout/stderr; `Shell::{open, poll, stop}` using re-entrancy-free `spawn`/`poll`/`stop` ops and safe monotonic handle tables emitting packed `Vec[u8]` chunks with `elem_size = 1`), and `Sys` (`Sys::exit(code)`). Normal `main` exit returns `0`; uncaught `Failed[E]` writes to `stderr` and exits with `1`; `Sys::exit(code)` exits immediately with `code` identically across WASI and Native.
  - **Multi-threaded structured concurrency:** Thread-backed execution for `Async::all`, `Async::race`, `Async::timeout`, and `Async::offload`.

### 6.3 C ABI FFI (`std::ffi`) and `gob.toml` `[ffi]`

- `type` tuples with `derive(CRepr)` pass and return by value using C ABI struct layout (`%crepr.<id>`), and zero-payload enums pass as `i32` tags.
- `std::ffi` primitives (`Ffi::with_c_str`, `Ffi::with_slice`, `Ffi::out_ptr`, `Ffi::read_out`, `Ffi::manage`, `Ffi::managed_raw`, `Ffi::ptr_is_null`) require `with(Ffi)`. `rc.rs` transitively extends owner RC handle lifetimes across uses of raw pointers derived from `Ffi::managed_raw` / `Ffi::with_slice` to prevent use-after-free.
- `[ffi]` in `gob.toml` supports `c_sources` (compiled automatically via `clang -c`), `search_paths` (`-L`), and `links` (`-l`) consistently across `gob build`, `gob run`, and `gob test`.

### 6.4 Borrow Inference, SROA, and LLVM Attributes

- **Borrow inference (`gobln-ir/src/borrow.rs`):** Interprocedural escape analysis marks non-escaping, non-returned heap RC parameters as `Ownership::Borrowed`, eliminating caller `RcInc` and callee `RcDec`.
- **SROA / scalarization and LLVM attributes:** Promotes non-escaping local `StructNew` / `EnumNew` and `InlineArray[T, N]` values to entry-block stack `alloca`s (`rc = -1`) so LLVM `O2` SROA / Mem2Reg eliminates `@gob_alloc` heap allocations, while annotating `@gob_alloc` with `noalias` and borrowed parameters with `readonly`.
- **Unsigned range-interval overflow hoisting (`bfa8a02`):** Inside `version_scalar_vec_loops` (`crates/gobln-ir/src/opt.rs`), `collect_u128_range_overflow_sites` proves bounded `Usize | U64` `Add`/`Sub`/`Mul` operations cannot overflow when the loop bound and invariant operands satisfy unsigned `IrBinOp::Ule` preheader guards (`<= 0x7FFF_FFFF`). Fast clones rewrite only proven sites to wrapping `I64` `Add`/`Sub`/`Mul` (no `nsw`/`nuw`/trap), preserving the original checked loop verbatim as the slow fallback and keeping strict IEEE 754 floating-point semantics (no `reassoc`).

### 6.5 Math & Bit-Intrinsic Lowering (`std::math`, WASI & Native Parity)

- **Bit intrinsics (`IrInst::BitUnary`):** First-argument static dispatch across `u32`, `u64`, and `usize` lowers directly to hardware instructions (`i32/i64.{popcnt,clz,ctz}` on Wasm; `@llvm.{ctpop,ctlz,cttz}` with `is_zero_poison = false` on LLVM). `IrType::Usize` lowers uniformly to 64-bit `i64` on both targets, so `leading_zeros(0usize) == 64u32` and `trailing_zeros(0usize) == 64u32`.
- **128-bit modular multiplication (`IrInst::MulModU64`):** Backs `mod_pow` and `mod_inv` so `u64` products up to `u64::MAX` never overflow before modulo reduction. Lowers to `zext i64 -> i128` + `mul`/`urem`/`trunc` on LLVM and an overflow-free binary Russian-peasant helper (`RT_MUL_MOD_U64`) on Wasm; traps if `modulus == 0`.
- **IEEE 754 `f64` primitives (`IrInst::MathF64Unary` / `IrInst::MathF64Binary`):**
  - `sqrt`, `floor`, `ceil`, and `abs` lower to hardware `f64.{sqrt,floor,ceil,abs}` on Wasm and `@llvm.{sqrt,floor,ceil,fabs}.f64` on LLVM.
  - `round` implements IEEE 754 **half-away-from-zero** (`round(2.5) == 3.0`, `round(-2.5) == -3.0`) via `@llvm.round.f64` on native and `RT_F64_ROUND` on Wasm (explicitly NOT Wasm `f64.nearest`, which rounds half-to-even).
  - `IrInst::FloatFormatFixed` lowers to `gob_str_format_fixed_f64` on native and `RT_STR_FORMAT_FIXED_F64 = 72` on Wasm (identical shift-and-multiply binary-to-decimal implementation, round-half-to-even, traps if `digits > 1024`).
  - `cbrt`, `hypot`, `exp`, `ln`, `log2`, `log10`, `sin`, `cos`, `tan`, and `atan2` lower to pure-Wasm IEEE 754 runtime helpers (`crates/gobln-wasm/src/math_rt.rs`) on Wasm and `gob_math_*` (`libm`) runtime wrappers on native, ensuring deterministic cross-target parity.
- **Deterministic overflow & domain traps:** Checked arithmetic and `requires` contracts trap identically on WASI and native for `Signed::abs(i32::MIN)` / `Signed::abs(i64::MIN)`, `next_power_of_two` above half-max (`> 2^31` for `u32`, `> 2^63` for `u64`/`usize`), `lcm` / `pow_u64` / `binomial` `u64` overflow, and `mod_inv` / `mod_pow` with modulus `0`.

### 6.6 Bottom Type (`!`), `Failed[E]` Unwind Safety, and `std::sys` Lowering

- **Bottom type (`!`) -> `Terminator::Unreachable`:** Calls or expressions of type `!` (and 0-arm `match` on `!` / empty enums) terminate the current Typed IR basic block with `Terminator::Unreachable` without emitting dead post-call copies or join edges. `gobln-wasm` lowers `Terminator::Unreachable` to Wasm `unreachable`, and `gobln-llvm` lowers it to LLVM `unreachable`.
- **`Failed[E]` unwind `RcDec` safety:** `Failed::fail(err)` / `Failed::raise(err)` lowers directly to explicit CFG early-return / `Jump` edges into enclosing `Failed::catch` / `handle` frames (`emit_raise_failed`, terminating dead post-raise blocks with `Terminator::Unreachable`). Because unwinding is ordinary IR control flow, Perceus RC (`rc.rs`) deterministically inserts `RcDec` for every live heap-allocated local (`String`, `Vec`, etc.) in every intermediate frame on both `--target wasi` and `--target native` with zero leaks.
- **`std::sys` WASI & native bindings:**
  - `Sys::args()` lowers on WASI to standard WASI Preview 1 `args_sizes_get` + `args_get` (allocating RC-managed `Vec[String]` with `rc == 1` elements) and on native to `@gob_sys_args()` (reading `argc`/`argv` initialized via `@gob_sys_init_args` at `@main` entry, tagging element RC kind so dropping the `Vec[String]` frees every element with zero leaks).
  - `Sys::env(key)` lowers on WASI to WASI Preview 1 `environ_sizes_get` + `environ_get` and on native to `@gob_sys_env(key, out)` (`std::env::var`), borrowing `key` so Perceus `RcDec`s it cleanly.
  - `Sys::exit(code)` lowers to WASI `proc_exit(code)` on Wasm and `@gob_system_exit(code)` (flushing stdout/stderr before `std::process::exit`) on native, followed by `Terminator::Unreachable`.
  - `Sys::cwd()` (`-> String with(Sys, Failed[Error])`) lowers on native to `@gob_sys_cwd(out)` (`std::env::current_dir()`, mapping OS errors to `ErrorKind::NotFound` / `PermissionDenied` / `Io` via `Failed::fail(Error(...))`) and on WASI returns `PWD` when available or raises `Error(kind: ErrorKind::Unsupported, message: "cwd is not supported on wasi")`.
  - `Sys::os()` and `Sys::arch()` lower to immortal static string literals (`"wasi"` / `"wasm32"` on Wasm; `std::env::consts::OS` / `ARCH` on native) with zero heap allocation.

### 6.7 Conditional Runtime Crate Linking (`required_runtime_features`), `std::bigint`, & `std::regex`

- **Post-DCE feature reachability (`IrModule.required_runtime_features: BTreeSet<String>`):** After reachability DCE (`gobln-ir/src/dce.rs`), `compute_required_runtime_features` scans only surviving reachable functions and instructions (including trait hooks such as `string::parse[BigInt]`, `BigInt` `Show`/`Eq`/`Ord`/`Hash`/`Numeric` lowering, `RcKind::BigInt`, `IrType::RegexPtr`, `IrInst::Regex*`, and `RcKind::Regex`) to populate `required_runtime_features`. Dead references to optional stdlib modules never trigger linking.
- **Native modular static archives (`libgobln_rt_<feature>.a`):** `RUNTIME_FEATURE_SPECS` (`crates/gobln-llvm/src/runtime_link.rs`) registers optional Rust-backed runtime crates separate from core `gobln-runtime`: `"bigint"` (`gobln-rt-bigint` / `libgobln_rt_bigint.a` / `GOBLN_RT_BIGINT_LIB`) and `"regex"` (`gobln-rt-regex` / `libgobln_rt_regex.a` / `GOBLN_RT_REGEX_LIB`). On `--target native`, `resolve_runtime_feature_libs` locates or builds and caches each required archive on demand (rebuilding when its `Cargo.toml` or `src/` is newer) and passes it to `clang` **only** when its feature is in `required_runtime_features`. `gobln-llvm` omits `@gob_bigint_*` / `@gob_regex_*` declarations when absent, so binaries that do not reach those modules contain zero symbols from them.
- **Shared indirect `drop_fn` dispatch (`RcKind` `6 | 8 | 12`):** Native `gob_rc_dec` (`crates/gobln-runtime/src/lib.rs`) handles `ManagedPtr` (`6`), `BigInt` (`8`), and `Regex` (`12`) through one indirect `drop_fn(payload)` arm before `gob_free(ptr)`, keeping core `gobln-runtime` free of `num-bigint` and `regex` dependencies.
- **Native & WASI `std::bigint`:** Native `BigInt` uses `[rc: i64 (+0), _pad: i64 (+8), payload: *mut BigInt (+16), drop_fn (+24)]` (`RcKind::BigInt = 8`). On `--target wasi`, `gobln-wasm` emits the sign-magnitude base-$2^{32}$ `__bi_*` helpers (`crates/gobln-wasm/src/bigint_rt.rs`) **only** when `"bigint"` is in `required_runtime_features` (0 bytes when unused), using `[rc, sign, len, cap, limbs_ptr(+16)]` (`RcKind::WithDataAt16`).
- **Native & WASI `std::regex` (`36c060a`, `2461c60`):** `IrInst::Regex*` covers `RegexCompile`, `RegexIsMatch`, `RegexFind`, `RegexFindAllPairs`, `RegexCapturesFlat`, `RegexCapturesAllFlat`, `RegexReplace`, `RegexReplaceAll`, `RegexSplit`, `RegexEscape`, and `RegexSliceUtf8`. Native uses flat `gob_regex_*` C ABI (`GobRegex` with `RcKind::Regex = 12`); `lower.rs` builds `Result[Regex, RegexError]`, `Option[Match]`, `Vec[Match]`, `Option[Vec[Option[String]]]`, and `Vec[Vec[Option[String]]]` with compiler-known layouts and exact `elem_ty` drop thunks. On WASI, Core Wasm **never** bundles a regex engine: `IrInst::Regex*` delegates on demand post-DCE to `gobln_host::regex_*` (`spec/wasm-host-abi.md` §3.4) with `8 B` `[rc: i32 (+0), handle_id: i32 (+4)]` wrappers and a conditional `kind == 12` `fn_rc_dec` arm emitted via `emit_runtime_bodies_with_options` only when `regex_drop` is imported (`IrInst::RegexSliceUtf8` stays pure in-guest Wasm).
