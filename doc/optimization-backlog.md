# Compiler Optimization Backlog (`gobln`)

Snapshot recorded at `HEAD = d90d714` (`main`). This backlog is intentionally kept outside `spec/` and `doc/ai/` so specifications remain strict source-of-truth and AI agent context stays lean.

## 1. Completed Milestones (Since `v0.1.0` / `1b0eaf9`)

Benchmark settings:

- `sieve`: `N = 10_000_000`, stdout `'664579\n'`
- `fannkuch_redux`: `N = 10`, stdout `'73196\nPfannkuchen(10) = 38\n'`

| Commit (Results)      | Change                                                                                                    |                                         `sieve` Native / `.cwasm` |                                                                                     `fannkuch_redux` Native / `.cwasm` |
| :-------------------- | :-------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------: | ---------------------------------------------------------------------------------------------------------------------: |
| `1b0eaf9` (`v0.1.0`)  | Baseline                                                                                                  |                                       `1553.65 ms` / `2388.80 ms` |                                                                                             `349.28 ms` / `1337.98 ms` |
| `5e470a5` (`386e0d2`) | True-stride `step_by(p)` lowering + `step >= 2^63` trap fix                                               |                                         `128.83 ms` / `244.47 ms` |                                                                                                                      — |
| `ed91e2f` (`ea73e0a`) | Static non-RC scalar `VecSet` / `VecGetRaw` / `SliceGetRaw`                                               |                                         `133.92 ms` / `159.06 ms` |                                                                                              `253.61 ms` / `454.74 ms` |
| `f600e35` (`eec7fcb`) | Pack `[u8]` containers to `elem_size = 1` + drop byte I/O copies + Wasm `VecFromInlineArray` copy-len fix |           `67.78 ms` / `92.88 ms` (`13,888 KB` / `24,004 KB` RSS) |                                                                                                                      — |
| `df41f19`             | Attach `TBAA_VEC_SCALAR_PAYLOAD` metadata to scalar `VecGetRaw` / `VecSet`                                |                                                                 — |                                                                                                                      — |
| `03c5823` (`2f55d5b`) | Pre-RC inner scalar-`Vec` loop versioning (`VecDataPtr` / `VecGetUnchecked` / `VecSetUnchecked`)          | `55.37 ms` / `76.02 ms` (`2.86x` / `3.92x` vs Rust O2 `19.37 ms`) |                                                                                              `226.07 ms` / `414.02 ms` |
| `e3ce3e8`             | Wrapping `I64` `Sub`/`Add` for guarded `SubFromInv`/`AddConst` in fast loops                              |                                                                 — |                                                                                 _(scratch: `224.67 ms` / `403.55 ms`)_ |
| `f184a2b`             | `forward_copy_vec_reads` (`Copy` + read-only `VecGetRaw`/`VecLen`) + dead exit `Copy` pruning             |                                                                 — |                                                                                 _(scratch: `205.93 ms` / `298.27 ms`)_ |
| `9ca11b6` (`d90d714`) | Generalize tuple return unboxing to `2..=4` fields (`CallMulti`/`ReturnMulti`)                            |                               _(sanity: `54.35 ms` / `75.58 ms`)_ | **`173.90 ms` / `244.80 ms`** (`1.11x` / `1.56x` vs Rust O2 `156.48 ms`; `0.91x` / `1.28x` vs OCaml `mut` `191.29 ms`) |

## 2. High-Priority Opportunities (Measured via `d90d714` `sieve` Audit)

Phase-split measurement (`1` warmup + `5` interleaved rounds, stdout `'664579\n'`):

| Target            | `init` (ms) | `mark` (ms) | `count` (ms) | Total (ms) | Share (`init` / `mark` / `count`) |
| :---------------- | ----------: | ----------: | -----------: | ---------: | :-------------------------------- |
| Gobln Native (O2) |     `34.60` |     `12.71` |       `8.30` |    `55.61` | `62%` / `23%` / `15%`             |
| Gobln `.cwasm`    |     `56.20` |     `12.06` |       `5.46` |    `73.72` | `76%` / `16%` / `7%`              |
| Rust (O2)         |      `3.24` |      `7.84` |       `4.73` |    `15.81` | `20%` / `50%` / `30%`             |

Nine-round head-to-head LLVM IR scratch ablations (`W*` vs `rs_O2_ref` `16.64 ms`):

- `W0_base`: `54.86 ms` (`3.30x` Rust O2)
- `W1_init_memset`: `18.31 ms` (`-36.56 ms`, `1.10x` Rust O2)
- `W3_init+mark_ule`: `18.03 ms` (`-0.28 ms` vs `W1`, `1.08x` Rust O2)
- `W4_init+mark_unroll4`: `17.11 ms` (`-1.19 ms` vs `W1`, `1.03x` Rust O2)
- `W5_init+count_bl`: `15.51 ms` (`-2.80 ms` vs `W1`, `0.93x` Rust O2 — LLVM auto-vectorized SSE2 without hints)
- `W5c_init+unr+cbl`: `14.71 ms` (`-3.59 ms` vs `W1`, `0.88x` Rust O2)

### P1. Lower `vec::repeat` (`u8` and non-RC scalar `0`) to `memset` / Wasm `memory.fill`

- **Problem:** `vec::repeat(1u8, n + 1)` currently emits `VecWithCapacity` + a loop calling `@gob_vec_push64` / `$__rt_vec_push64` `10,000,001` times.
- **Locations:**
  - `crates/gobln-ir/src/lower.rs:7025-7079` (`IntrinsicOp::VecRepeat`)
  - `crates/gobln-ir/src/ir.rs:690-725` (add e.g. `IrInst::VecRepeatByte` or `VecRepeatScalar`)
  - `crates/gobln-llvm/src/codegen.rs:428, 2519-2535` (reuse `@llvm.memset.p0.i64`, store `len = count` at `+8`)
  - `crates/gobln-wasm/src/codegen.rs:6383-6397` (emit bulk `memory.fill`, store `len = count` at `+4`)
- **Safety notes:** Skip fill when `count == 0` (preserve empty `data == NULL` / `0` behavior; verify whether `count` is signed or unsigned `usize` before guarding `count <= 0`). Allocation via `gob_vec_new` / `__rt_vec_new` handles OOM/overflow; for non-RC scalars with `val == 0`, `calloc`/zeroed pages already hold zero bytes.
- **Size / risk:** ~60–90 LOC across 4 files; very low risk.
- **Expected impact:** Native `54.86 -> ~18.3 ms` (measured scratch `W1`); `.cwasm` roughly `73.7 -> ~17.5–22 ms` (estimate based on removing the `56.20 ms` init loop).
- **Tests:** Dual-backend E2E with `count = 0, 1, 15, 1024`, fill bytes `0u8, 1u8, 255u8`, CoW mutation after `repeat`, and Wasm `live_allocs == 0`.

### P2. Emit branchless overflow-free increment for bounded pure `FusedSink::Count`

- **Problem:** `filter(...).count()` emits two branches per byte (element predicate branch + `llvm.uadd.with.overflow.i64` / Wasm `i64.lt_u` trap check on `count + 1`) and a second `i64.lt_u` trap check on `i + 1` in Wasm.
- **Locations:** `crates/gobln-ir/src/lower.rs:16313-16324` (`FusedSink::Count`), `:19953-19957` (`acc` init).
- **Change:** When the filter predicate is pure (no traps/effects/allocations) and the source cannot yield `2^64` elements, emit `Bool -> I64 (0/1)` + wrapping `I64` `Add` unconditionally inside the loop block.
- **Safety notes:** Exclude unbounded / full `0..=u64::MAX` stride-1 inclusive ranges (finite `Vec`/`Slice`/`Array`, non-full ranges, and `step > 1` cannot reach `2^64` increments).
- **Size / risk:** ~30–50 LOC; low risk.
- **Expected impact:** Native `18.31 -> ~15.51 ms` (measured scratch `W5`, `0.93x` Rust O2) via LLVM auto-vectorization; removes branch + overflow trap on Wasm.
- **Tests:** Empty ranges, all-true/all-false/alternating filters, inclusive vs exclusive, `u64::MAX` boundary, and IR/LLVM check that bounded filters emit no `uadd.with.overflow`.

## 3. Medium / Optional Opportunities

### M1. Guarded `add` / `icmp ule` latch (+ unrolling) for `step_by` loops

- **Location:** `crates/gobln-ir/src/lower.rs:14641-14755` (`emit_range_step_latch`).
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
- Optionally skip unused `raw_len` calculation in `init_source_loop` (`crates/gobln-ir/src/lower.rs:14669-14687`) when `step_local` is present (currently harmless wrapping `I64`).

### M5. Cold slow-path hint for non-versioned scalar `VecSet`

- **Location:** `crates/gobln-llvm/src/codegen.rs`.
- **Idea:** Mark `@gob_vec_set64` slow-path calls `cold` (or attach branch-weight metadata) to help code placement in loops ineligible for versioning.

## 4. Correctness, Audit & Tooling Follow-Ups (Separate From Perf)

- **Native vs Wasm OOB divergence** (surfaced during `ed91e2f` audit): Native `gob_vec_set64` is a no-op on OOB and Native `VecGetRaw` is unchecked, whereas Wasm traps on OOB for `VecSet`, `VecGetRaw`, and `SliceGetRaw` (both targets trap on `SliceGetRaw` OOB). Audit caller-side checks in `gobln-ir` and decide whether to unify.
- **Native `VecFromInlineArray` copy length**: `f600e35` fixed a Wasm bug copying `layout.total_size` instead of `layout.len * esize`. Verify Native LLVM lowering does not share the same bug.
- **`bench/run_suite_compare.py` stale note**: Still emits hardcoded `elem_size = 4, u32 slots` text for `sieve` (manually corrected in recent `bench/results/sieve_compare_*.{json,md}` files).
- **Local binary sync**: Ensure installed `gob` CLI matches `main` post-`f600e35` (`gobln_host` guest `Vec[u8]` layout changed from `4 B` to `1 B`).
- **Pre-`emit-llvm` inspection**: `gob build --emit-llvm` emits post-`opt` LLVM IR; consider whether a pre-`opt` dump flag is useful for future diagnostics.
- **Target CPU / algorithmic ceiling (non-parity)**: Neither Gobln nor Rust O2 passes `-mcpu=native` (`znver3`). Beyond ~14.7 ms on `sieve`, further gains would require algorithmic changes (odd-only, wheel factorization, segmented L1 sieve) or target-CPU tuning.

## 5. Evaluated & Rejected / Not Worthwhile

- **Replacing `calloc` with `malloc` before `memset(1)`** (`W2_init_malloc_memset`): `-0.04 ms` vs `W1` (`20.91 ms` vs `20.94 ms`, noise).
- **Relying on LLVM `IndVarSimplify` for `step_by` countdowns**: Failed on LLVM O2 and does not run for Core Wasm.
- **Raising `OptOptions::default().inline_max_ops` (`32 -> 80`) for `next_perm`** (`crates/gobln-ir/src/opt.rs:51`): Risked code bloat; superseded by `9ca11b6` tuple return unboxing.
- **Packing `u16` to `2 B` (`Option C`)**: Adds `es == 2` branching to every generic runtime helper for limited benchmark payoff.
- **Explicit `!llvm.loop.vectorize.enable` metadata on `FusedSink::Count`**: Unnecessary — LLVM auto-vectorized `W5_init+count_bl` identically without hints.
