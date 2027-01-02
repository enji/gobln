# `combined_soa`: Intra-Loop RC Elimination & SIMD Bounds-Check Hoisting (`O3 + native`)

Date: 2027-01-03\
Build flags: `--target native --opt-level O3 --target-cpu native`\
Toolchain: `./target/release/gob` + `target/release/libgobln_runtime.a`\
Runner: `hyperfine --shell=none --warmup 2 --runs 5` (embedded PMU counters)

## 1. Diff Summary (`crates/gobln-ir/src/opt.rs`)

No edits to `crates/gobln-ir/src/rc.rs`, `.gob` syntax, or benchmark sources.

- **Intra-loop `RcInc` / `RcDec` root cause & fix:** `hoist_soa_simd_out_of_loops` previously kept loop-internal `Copy { dst, src }` edges between `family` locals (including `Copy(entry_v, uniq_pre)` from the removed `SoaEnsureUnique`). That kept `entry_v` / `uniq_pre` loop-carried, causing `rc.rs` to emit inline RC header load/inc/dec checks every iteration. Dropping redundant loop-internal `Copy` edges within `family` and rewriting `BinOp` operands matching `len_pre` directly to the hoisted locals removes all RC ops from the inner loop body.
- **Counted SIMD bounds-check hoisting (`hoist_counted_simd_bounds_checks`):** Hoists `idx <= len && len - idx >= width` diamonds (trapping via `IrInst::ContractTrap` + `Terminator::Trap`) to one preheader guard per distinct width: `chunks <= (len_pre >> log2(width))` (safe for `chunks == 0`). Preconditions:
  - Header condition is unsigned `Usize` `ci < chunks` (`IrBinOp::Ult`), with `chunks` invariant in `loop_set`.
  - `ci` is not a function parameter, is initialized to `0` on a block dominating `pre_idx` (never assigned a non-zero value outside `loop_set`), and is updated inside `loop_set` solely via `ci + 1` (`ci_defs_count == 1`).
  - `idx` equals `ci * width` or `ci << log2(width)` with `width` in `{2, 4}`.
  - Matches `bb_a` (`Ule(idx, len_pre)` → `bb_rem` / `bb_fail`), single-predecessor `bb_rem` (`Sub(len_pre, idx)` + `Uge(rem, width)` → `bb_ok` / `bb_fail`), and trap block `bb_fail` (`ContractTrap` + `Terminator::Trap`).

## 2. Test Results

- `cargo test --offline -p gobln-ir -p gobln-llvm --quiet`: **32/32** passed in `gobln-ir`, **13/13** passed in `gobln-llvm` (including `hoists_and_dedups_soa_ensure_unique_len_and_col_ptr`, `hoists_bounds_check_for_counted_mul4_loop`, and `keeps_bounds_check_for_non_mul_width_index`).
- `cargo test --offline --test e2e_simd`: **9/9** passed (including `soa_col_simd_oob_traps` and `soa_col_load_store_simd_aligned_unaligned_and_cow`).

## 3. Output Parity

| Variant                                    | Output                                             | Match |
| :----------------------------------------- | :------------------------------------------------- | :---: |
| `bench/combined_soa/gob-full.gob`          | `0.5 4.99237060546875 9.996085166931152 8466306.0` | exact |
| `bench/combined_soa/gob-simd.gob` (hoist2) | `0.5 4.99237060546875 9.996085166931152 8466306.0` | exact |

## 4. LLVM IR Verification (`O3 + native`)

Inside both `step_bodies_simd` (`t447.i`, **4× unrolled**) and `checksum_simd` (`t65.i.i`, **8× unrolled**), there are **0** RC header loads/stores, **0** bounds-check trap branches, and **0** `gob_soa_*` runtime calls.

Preheader check (`gob_simd.ll:441-443`):

```llvm
%t431.i = lshr i64 %t408.i, 2
%t435.not.i = icmp samesign ugt i64 %t22335.i, %t431.i
br i1 %t435.not.i, label %t644.i, label %bb28.preheader.i
```

Inner loop body (`gob_simd.ll:459-480`, first unrolled slice):

```llvm
t447.i:                                           ; preds = %t447.i, %t447.i.preheader.new
  %l72.060.i = phi i64 [ 0, %t447.i.preheader.new ], [ %t503.i.3, %t447.i ]
  %niter = phi i64 [ 0, %t447.i.preheader.new ], [ %niter.next.3, %t447.i ]
  %t444.i = shl i64 %l72.060.i, 2
  %t450.i = getelementptr [4 x i8], ptr %t419.i, i64 %t444.i
  %t451.i = load <4 x float>, ptr %t450.i, align 4
  %t454.i = getelementptr [4 x i8], ptr %t417.i, i64 %t444.i
  %t455.i = load <4 x float>, ptr %t454.i, align 4
  %t458.i = getelementptr [4 x i8], ptr %t415.i, i64 %t444.i
  %t459.i = load <4 x float>, ptr %t458.i, align 4
  %t463.i = call <4 x float> @llvm.fma.v4f32(<4 x float> %t455.i, <4 x float> %t455.i, <4 x float> splat (float f0x38D1B717))
  %t467.i = call <4 x float> @llvm.fma.v4f32(<4 x float> %t451.i, <4 x float> %t451.i, <4 x float> %t463.i)
  %t469.i = call <4 x float> @llvm.sqrt.v4f32(<4 x float> %t467.i)
  %t472.i = fdiv arcp afn <4 x float> splat (float 1.000000e+00), %t469.i
  %t475.i = fcmp ogt <4 x float> %t467.i, splat (float f0x38D1B717)
  %t479.i = select <4 x i1> %t475.i, <4 x float> %t472.i, <4 x float> zeroinitializer
  %t482.i = fmul <4 x float> %t479.i, %t479.i
  %t485.i = fmul <4 x float> %t479.i, %t482.i
  %t488.i = fneg <4 x float> %t451.i
  %t491.i = fmul <4 x float> %t485.i, %t488.i
  %t495.i = call <4 x float> @llvm.fma.v4f32(<4 x float> %t491.i, <4 x float> splat (float f0x3C23D70A), <4 x float> %t459.i)
  store <4 x float> %t495.i, ptr %t458.i, align 4
```

## 5. Three-Way Benchmark Comparison (`O3 + native`, 2 warmups, 5 runs)

| Variant                        | Median (ms) |  Mean (ms) |   Min (ms) |  ±σ (ms) | vs. `gob-full`               | vs. prior hoisted                   | Instructions (med) |    Cycles (med) |  Cache Misses | Branch Misses |
| :----------------------------- | ----------: | ---------: | ---------: | -------: | :--------------------------- | :---------------------------------- | -----------------: | --------------: | ------------: | ------------: |
| `gob-full.gob` (current)       |       93.29 |      93.19 |      92.48 |     0.46 | baseline                     | —                                   |      1,122,021,041 |     396,151,699 |     1,691,859 |        10,285 |
| `gob-simd.gob` (prior hoisted) |      179.94 |     181.55 |     179.33 |     2.64 | +86.65 ms (1.93× slower)     | baseline                            |      3,522,081,254 |     777,686,988 |     1,568,528 |        10,265 |
| `gob-simd.gob` (hoist2)        |  **168.79** | **168.84** | **167.06** | **1.40** | **+75.50 ms (1.81× slower)** | **-11.15 ms (-6.2%, 1.07× faster)** |  **1,821,957,747** | **726,362,194** | **1,551,992** |    **10,272** |

## 6. Remaining Gap Takeaway (`168.79 ms` vs. `93.29 ms`, `1.81×`)

Eliminating intra-loop RC churn and hoisting the bounds checks cut **1.70 billion instructions (-48.3%, 1.93× fewer)** — bringing `gob-simd.gob` down from `12.42B` (pre-hoist) → `3.52B` (hoist1) → **`1.82B`** instructions (and `179.94 ms` → **`168.79 ms`**). Wall time improved modestly relative to instruction count because Zen 3's OoO engine already overlapped the predictable RC/bounds checks with the 128-bit `vrsqrtps` + FP dependency chain.

What remains:

1. **128-bit `<4 x float>` (`xmm`) vs. 256-bit `<8 x float>` (`ymm`):** `gob-full.gob` auto-vectorizes to AVX2 8-wide `ymm` registers (`1.12B` instructions), whereas `gob-simd.gob` uses explicit 4-wide `f32x4` (`xmm`), executing roughly 2× as many vector FP ops.
2. **Missing `noalias` metadata on distinct hoisted `SoaColPtr`s:** `%t415.i` / `%t417.i` / `%t419.i` come from separate `gob_soa_col_ptr` calls without `noalias`, so LLVM schedules each 4-float slice's `store` before the next slice's `load` in the 4× unrolled loop.
3. **`align 4` vs. provable `align 16`:** loads/stores emit `vmovups` with `align 4` rather than aligned `align 16` accesses.
