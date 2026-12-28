# Compiler Optimization Backlog (`gobln`)

Snapshot updated after correctness fixes `55b74b4` (`InlineArrayFromVec`), `88ec714` (`VecRepeat`/`VecWithCapacity` overflow traps), and `ed954c4` (Native OOB trap unification) on `main`. This backlog is intentionally kept outside `spec/` and `doc/ai/` so specifications remain strict source-of-truth and AI agent context stays lean.

## 1. Completed Milestones (Since `v0.1.0` / `1b0eaf9`)

Benchmark settings:

- `sieve`: `N = 10_000_000`, stdout `'664579\n'`
- `fannkuch_redux`: `N = 10`, stdout `'73196\nPfannkuchen(10) = 38\n'`

| Commit (Results)      | Change                                                                                                       |                                                                                          `sieve` Native / `.cwasm` |                                                                                     `fannkuch_redux` Native / `.cwasm` |
| :-------------------- | :----------------------------------------------------------------------------------------------------------- | -----------------------------------------------------------------------------------------------------------------: | ---------------------------------------------------------------------------------------------------------------------: |
| `1b0eaf9` (`v0.1.0`)  | Baseline                                                                                                     |                                                                                        `1553.65 ms` / `2388.80 ms` |                                                                                             `349.28 ms` / `1337.98 ms` |
| `5e470a5` (`386e0d2`) | True-stride `step_by(p)` lowering + `step >= 2^63` trap fix                                                  |                                                                                          `128.83 ms` / `244.47 ms` |                                                                                                                      — |
| `ed91e2f` (`ea73e0a`) | Static non-RC scalar `VecSet` / `VecGetRaw` / `SliceGetRaw`                                                  |                                                                                          `133.92 ms` / `159.06 ms` |                                                                                              `253.61 ms` / `454.74 ms` |
| `f600e35` (`eec7fcb`) | Pack `[u8]` containers to `elem_size = 1` + drop byte I/O copies + Wasm `VecFromInlineArray` copy-len fix    |                                                            `67.78 ms` / `92.88 ms` (`13,888 KB` / `24,004 KB` RSS) |                                                                                                                      — |
| `df41f19`             | Attach `TBAA_VEC_SCALAR_PAYLOAD` metadata to scalar `VecGetRaw` / `VecSet`                                   |                                                                                                                  — |                                                                                                                      — |
| `03c5823` (`2f55d5b`) | Pre-RC inner scalar-`Vec` loop versioning (`VecDataPtr` / `VecGetUnchecked` / `VecSetUnchecked`)             |                                                  `55.37 ms` / `76.02 ms` (`2.86x` / `3.92x` vs Rust O2 `19.37 ms`) |                                                                                              `226.07 ms` / `414.02 ms` |
| `e3ce3e8`             | Wrapping `I64` `Sub`/`Add` for guarded `SubFromInv`/`AddConst` in fast loops                                 |                                                                                                                  — |                                                                                 _(scratch: `224.67 ms` / `403.55 ms`)_ |
| `f184a2b`             | `forward_copy_vec_reads` (`Copy` + read-only `VecGetRaw`/`VecLen`) + dead exit `Copy` pruning                |                                                                                                                  — |                                                                                 _(scratch: `205.93 ms` / `298.27 ms`)_ |
| `9ca11b6` (`d90d714`) | Generalize tuple return unboxing to `2..=4` fields (`CallMulti`/`ReturnMulti`)                               |                                                                                _(sanity: `54.35 ms` / `75.58 ms`)_ | **`173.90 ms` / `244.80 ms`** (`1.11x` / `1.56x` vs Rust O2 `156.48 ms`; `0.91x` / `1.28x` vs OCaml `mut` `191.29 ms`) |
| `989fef2`             | P1: Lower `vec::repeat` for `u8` (`IrInst::VecRepeatByte`) to `@llvm.memset.p0.i64` / Wasm `memory.fill`     |                                                                               _(scratch: `17.66 ms` / `26.61 ms`)_ |                                                                                                                      — |
| `957eb6c` (`376a8e1`) | P2: Branchless overflow-free wrapping `I64` `FusedSink::Count` for bounded filters + `Bool -> I64` `IntCast` | **`16.87 ms` / `28.10 ms`** (`0.91x` / `1.51x` vs Rust O2 `18.55 ms`; `0.45x` / `0.75x` vs OCaml `mut` `37.40 ms`) |                                                                                  _(sanity: `173.47 ms` / `246.87 ms`)_ |

## 2. Completed High-Priority Opportunities (`d90d714` `sieve` Audit → `957eb6c` / `376a8e1`)

Both P1 and P2 shipped in `989fef2` and `957eb6c`, closing the `sieve` gap against Rust O2/O3 (`55.37 ms` / `76.02 ms` at `03c5823` → **`16.87 ms` / `28.10 ms`** at `376a8e1`, `0.91x` Rust O2 `18.55 ms`, `0.95x` Rust O3 `17.76 ms`, `0.45x` OCaml `mut` `37.40 ms`; Peak RSS `13,760 KB`, matching Rust).

### P1. Lower `vec::repeat` (`u8`) to `memset` / Wasm `memory.fill` — **DONE (`989fef2`)**

- **Shipped:** Added `IrInst::VecRepeatByte` strictly for `IrType::U8` (Core Wasm's free-list `$__rt_alloc` does not zero reused blocks, so non-`u8` repeats stay on the push loop). Preserves signed `count > 0` guard (`vec::repeat` takes unsigned `usize`), matching empty-vec behavior when `count == 0`.
- **Locations:**
  - `crates/gobln-ir/src/lower.rs:7074-7140` (`IntrinsicOp::VecRepeat`)
  - `crates/gobln-ir/src/ir.rs:690-738` (`VecWithCapacity`, `VecRepeatByte`, `VecPush`)
  - `crates/gobln-llvm/src/codegen.rs:428, 2545-2620` (`@llvm.memset.p0.i64`, `VecWithCapacity`/`VecRepeatByte` `> i64::MAX` guards, `len = count` at `+8` with `TBAA_VEC_LEN`)
  - `crates/gobln-wasm/src/codegen.rs:6395-6458` (`> 0x7FFF_FFFF` guard, bulk `memory.fill`, `data != 0` guard, `len = count` at `+4`)
- **Result:** Scratch `sieve` dropped `54.35 ms` / `75.58 ms` → **`17.66 ms` / `26.61 ms`**. Covered by `tests/e2e_vec_repeat_byte.rs` (dual-backend parity, CoW, append/slice, non-`u8` negative check, Wasm `live_allocs == 0`).

### P2. Emit branchless overflow-free increment for bounded pure `FusedSink::Count` — **DONE (`957eb6c`)**

- **Shipped:** Added `(Bool -> I64 | U64 | Usize)` `IntCast` (`zext i1` on LLVM; `i32.const 0; i32.ne; i64.extend_i32_u` on Wasm) and `count_source_cannot_yield_u64_max` to emit unconditional wrapping `I64` increments for bounded finite containers and proven non-full `Range`s (`!inclusive`, `step >= 2`, narrow ints, literal `start > MIN` or `end < MAX`), keeping dynamic possibly-full `start..=end` and `RangeFrom` checked.
- **Locations:** `crates/gobln-ir/src/lower.rs:16372-16404` (`FusedSink::Count`), `:20069-20073` (`acc` init).
- **Result:** LLVM auto-vectorized `sieve`'s counting loop (`vector.body` + `llvm.vector.reduce.add.v2i64`) without hints; Wasm dropped both the element branch and the `count + 1` `i64.lt_u` trap (only the loop index `i + 1` `i64.lt_u` trap from `emit_initialized_source_loop` remains). Final `sieve` measured **`16.87 ms` / `28.10 ms`** (`bench/results/sieve_compare_957eb6c.{json,md}`). Covered by `tests/e2e_fused_count_branchless.rs`.

## 3. Medium / Optional Opportunities

### M1. Guarded `add` / `icmp ule` latch (+ unrolling) for `step_by` loops

- **Location:** `crates/gobln-ir/src/lower.rs:14700-14821` (`emit_range_step_latch`).
- **Idea:** Add a preheader check `bound <= u64::MAX - step` so the inner fast latch uses `add` + `icmp ule` instead of `sub` + `icmp ult` + `add`, allowing LLVM to drop per-store exit checks when unrolling.
- **Measured scratch delta:** `W3` (`-0.28 ms` vs `W1`), `W4` 4x unroll (`-1.19 ms` vs `W1`), `W5c` combined (`14.71 ms`, `0.88x` Rust O2). Only pursue if chasing the final ~1 ms.

### M2. `O(1)` unique-ownership `String::bytes` / `String::from_bytes`

- **Opportunity:** After `f600e35`, `Vec[u8]` uses packed `1 B` UTF-8-compatible byte buffers matching `String` data layout. When `rc == 1`, converting between `String` and `Vec[u8]` can avoid the `O(n)` copy (keeping UTF-8 validation on `String::from_bytes`).
- **Prerequisite:** Reconcile `GobString` vs `GobVec` header layouts and immortal (`rc < 0`) `GobString` handling.

### M3. Remaining `fannkuch_redux` micro-items (~17.4 ms vs Rust O2)

- `count_flips::bb10`: per-flip `cur` null check and `data_ptr` reload.
- `count_flips::bb12`: `uadd.with.overflow.i64(k, 1)` for `half = (k + 1) / 2` (runs once per flip).
- Preheader guard overhead inside `version_scalar_vec_loops` on short inner loops (`N = 10`).

### M4. Broaden `step_by` / `raw_len` fast paths

- Fold chained `step_by(a).step_by(b)` via checked multiplication (preserving `b == 0` trap).
- Extend true-stride lowering to `RangeFrom`, `emit_recipe_consumer`, and `emit_pull_advance` (currently kept on countdown fallback; `step >= 2^63` trap bug is already fixed on both paths).
- Optionally skip unused `raw_len` calculation in `init_source_loop` (`crates/gobln-ir/src/lower.rs:14908-14923`, function start `:14882`) when `step_local` is present (currently harmless wrapping `I64`).

### M5. Cold slow-path hint for non-versioned scalar `VecSet`

- **Location:** `crates/gobln-llvm/src/codegen.rs`.
- **Idea:** Mark `@gob_vec_set64` slow-path calls `cold` (or attach branch-weight metadata) to help code placement in loops ineligible for versioning.

## 4. Correctness, Audit & Tooling Follow-Ups (Separate From Perf)

- ~~**Native vs Wasm OOB divergence**~~: **Resolved (`ed954c4`)** — unified Native traps (`icmp uge` → `@llvm.trap()` on `VecGetRaw` with `TBAA_VEC_LEN`, `InlineArrayGetDyn`, `InlineArraySet`; `gob_contract_trap("index out of bounds")` on `gob_vec_get_raw`, `gob_vec_set64`/`128`/`_bytes`, `gob_deque_get_raw`), verified by `tests/e2e_oob_trap_parity.rs` and `gobln-runtime` unit test. `GridGetRaw` remains internal-only (unchecked on both targets). Post-`ed954c4` scratch sanity (side-by-side 9-round `sieve`: `20.87 ms` vs `20.21 ms` prev, noise; `fannkuch_redux`: `176.74 ms` / `244.16 ms` vs `173.90 ms` / `244.80 ms` at `9ca11b6`).
- ~~**`VecFromInlineArray` / `InlineArrayFromVec` copy length**~~: **Resolved (`55b74b4`)** — Native `VecFromInlineArray` already copied element-wise (no `total_size` bug), and Wasm `InlineArrayFromVec` (`crates/gobln-wasm/src/codegen.rs:5889-5950`) now copies exact `layout.len * layout.elem_size` bytes guarded by `byte_len > 0` (eliminating the `Array[u8, 0]` address-`0` read and odd-length tail over-reads). Covered by `tests/e2e_inline_array_from_vec.rs`. (`InlineArraySet` padding copy between equal-sized buffers remains optional low-priority cleanup.)
- ~~**`VecRepeatByte` / `VecWithCapacity` overflow & `u64::MAX` traps**~~: **Resolved (`88ec714`)** — Wasm traps on unsigned `count > 0x7FFF_FFFF` before `i32.wrap_i64` and `fn_vec_new` (`crates/gobln-wasm/src/runtime.rs:1831-1887`) clamps `init_cap <= 0` and traps on `init_cap * elem_size > i32::MAX`; Native traps on unsigned `count > i64::MAX` before `gob_vec_new` and `gob_vec_new` (`crates/gobln-runtime/src/lib.rs:1445-1468`) uses `checked_mul`. Covered by `tests/e2e_vec_repeat_overflow.rs`. (Note: `effects.rs` allows DCE to drop unused `VecRepeatByte`/`VecWithCapacity` allocations.)
- ~~**`bench/run_suite_compare.py` stale note**~~: **Resolved (`376a8e1`)** — updated line `63` to describe packed `elem_size = 1` (`1 B`/flag).
- **Local binary sync**: Ensure installed `gob` CLI matches `main` post-`f600e35` (`gobln_host` guest `Vec[u8]` layout changed from `4 B` to `1 B`).
- **Pre-`emit-llvm` inspection**: `gob build --emit-llvm` emits post-`opt` LLVM IR; consider whether a pre-`opt` dump flag is useful for future diagnostics.
- **Target CPU / algorithmic ceiling (non-parity)**: Neither Gobln nor Rust O2 passes `-mcpu=native` (`znver3`). Beyond ~14.7 ms on `sieve`, further gains would require algorithmic changes (odd-only, wheel factorization, segmented L1 sieve) or target-CPU tuning.

## 5. Evaluated & Rejected / Not Worthwhile

- **Replacing `calloc` with `malloc` before `memset(1)`** (`W2_init_malloc_memset`): `-0.04 ms` vs `W1` (`20.91 ms` vs `20.94 ms`, noise).
- **Relying on LLVM `IndVarSimplify` for `step_by` countdowns**: Failed on LLVM O2 and does not run for Core Wasm.
- **Raising `OptOptions::default().inline_max_ops` (`32 -> 80`) for `next_perm`** (`crates/gobln-ir/src/opt.rs:52`): Risked code bloat; superseded by `9ca11b6` tuple return unboxing.
- **Packing `u16` to `2 B` (`Option C`)**: Adds `es == 2` branching to every generic runtime helper for limited benchmark payoff.
- **Explicit `!llvm.loop.vectorize.enable` metadata on `FusedSink::Count`**: Unnecessary — LLVM auto-vectorized `W5_init+count_bl` identically without hints.
