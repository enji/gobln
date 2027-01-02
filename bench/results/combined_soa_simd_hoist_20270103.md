# `combined_soa`: `hoist_soa_simd_out_of_loops` Re-benchmark (`O3 + native`)

Date: 2027-01-03\
Build flags: `--target native --opt-level O3 --target-cpu native`\
Toolchain: `./target/release/gob` + `target/release/libgobln_runtime.a`\
Runner: `hyperfine --shell=none --warmup 2 --runs 5` (embedded PMU counters)

## 1. Change Summary (`crates/gobln-ir/src/opt.rs`)

Added `hoist_soa_simd_out_of_loops(module)` (called at the end of `optimize_pre_rc`, followed by copy propagation/const-fold and DCE when changed) with zero `.gob` syntax or `gob-simd.gob` edits:

- **Preconditions:** single-header natural loop with one outside predecessor ending in `Jump { target: header }`, containing >= 1 `SoaColLoadSimd` or `SoaColStoreSimd`, and no calls, closures, `RcInc`/`RcDec`, or resizing/mutating `Soa*` ops (`SoaPush`, `SoaSwapRemove`, `SoaColSet`, `SoaMapCol`, `SoaFused*`).
- **Mutating loops (containing `SoaEnsureUnique`):** validates a single closed `Copy`/`SoaEnsureUnique` family with one non-parameter loop-carried entry local (`entry_v`), hoists **one** `SoaEnsureUnique`, **one** `SoaLen`, and **one deduplicated `SoaColPtr` per unique `col` index** into the preheader, replaces loop-internal uses with the hoisted locals, and writes `Copy(entry_v, uniq_pre)` in the preheader (0-iteration loops with `rc > 1` return an observationally identical unique copy with `rc == 1` while leaving the original shared copy untouched).
- **Read-only loops (no `SoaEnsureUnique`):** hoists `SoaLen` and deduplicated `SoaColPtr` for any loop-invariant `SoaVecPtr` (handles `checksum_simd`).
- **RC safety:** directly rewrites `SoaColLoadSimd` / `SoaColStoreSimd` `col_ptr` operands to the hoisted locals so `rc.rs`'s `raw_ptr_owners` map points directly to `uniq_pre` across all iterations and back-edges.

## 2. Output Parity

| Variant                                     | Output                                             | Match |
| :------------------------------------------ | :------------------------------------------------- | :---: |
| `bench/combined_soa/gob-full.gob`           | `0.5 4.99237060546875 9.996085166931152 8466306.0` | exact |
| `bench/combined_soa/gob-simd.gob` (hoisted) | `0.5 4.99237060546875 9.996085166931152 8466306.0` | exact |

## 3. LLVM IR Verification (`O3 + native`)

All `gob_soa_ensure_unique`, `gob_soa_len`, and `gob_soa_col_ptr` calls moved completely **outside** both inner `ci` chunk loops:

- `checksum_simd` preheader (`gob_simd.ll:137-140`):
  ```llvm
  %t1.i.i  = call i64 @gob_soa_len(ptr readonly %l132.0.lcssa.i)
  %t21.i.i = call ptr @gob_soa_col_ptr(ptr readonly %l132.0.lcssa.i, i64 0)
  %t23.i.i = call ptr @gob_soa_col_ptr(ptr readonly %l132.0.lcssa.i, i64 2)
  ```
- `step_bodies_simd` preheader (`gob_simd.ll:340-347`):
  ```llvm
  %t431.i = call i64 @gob_soa_len(ptr %l60.074.i)
  %t432.i = call ptr @gob_soa_ensure_unique(ptr %l60.074.i)
  %t433.i = call i64 @gob_soa_len(ptr nonnull %t432.i)
  %t438.i = call ptr @gob_soa_col_ptr(ptr nonnull %t432.i, i64 1)
  %t440.i = call ptr @gob_soa_col_ptr(ptr nonnull %t432.i, i64 2)
  %t442.i = call ptr @gob_soa_col_ptr(ptr nonnull %t432.i, i64 0)
  ```
- `step_bodies_simd` inner loop body `bb32.i` (`gob_simd.ll:397-418`): **0** calls to `gob_soa_ensure_unique`, **0** calls to `gob_soa_len`, **0** calls to `gob_soa_col_ptr`!
  ```llvm
  bb32.i:
    %t519.i = getelementptr [4 x i8], ptr %t442.i, i64 %t470.i
    %t520.i = load <4 x float>, ptr %t519.i, align 4
    %t550.i = getelementptr [4 x i8], ptr %t438.i, i64 %t470.i
    %t551.i = load <4 x float>, ptr %t550.i, align 4
    %t581.i = getelementptr [4 x i8], ptr %t440.i, i64 %t470.i
    %t582.i = load <4 x float>, ptr %t581.i, align 4
    ...
    %t598.i = fcmp ogt <4 x float> %t590.i, splat (float f0x38D1B717)
    %t602.i = select <4 x i1> %t598.i, <4 x float> %t595.i, <4 x float> zeroinitializer
    ...
    store <4 x float> %t618.i, ptr %t581.i, align 4
    %t655.i = load i64, ptr %t432.i, align 8   ; inline RcInc/RcDec remaining inside loop
  ```

## 4. Three-Way Benchmark Comparison (`O3 + native`, 2 warmups, 5 runs)

| Variant                              | Median (ms) |  Mean (ms) |   Min (ms) |  ±σ (ms) | vs. `gob-full`               | vs. prior `gt`+`select`               | Instructions (med) |    Cycles (med) |  Cache Misses | Branch Misses |
| :----------------------------------- | ----------: | ---------: | ---------: | -------: | :--------------------------- | :------------------------------------ | -----------------: | --------------: | ------------: | ------------: |
| `gob-full.gob` (current)             |       93.26 |      94.37 |      92.54 |     1.96 | baseline                     | —                                     |      1,122,021,035 |     396,439,957 |     1,577,694 |        10,189 |
| `gob-simd.gob` (prior `gt`+`select`) |      885.79 |     885.50 |     881.07 |     3.13 | +792.53 ms (9.5× slower)     | baseline                              |     12,422,381,943 |   3,864,313,958 |     1,585,659 |        11,735 |
| `gob-simd.gob` (hoisted)             |  **179.94** | **181.55** | **179.33** | **2.64** | **+86.68 ms (1.93× slower)** | **-705.85 ms (-79.7%, 4.92× faster)** |  **3,522,081,254** | **777,686,988** | **1,568,528** |    **10,265** |

## 5. Remaining Gap Takeaway (`179.94 ms` vs. `93.26 ms`, `1.93×`)

Hoisting eliminated **8.90 billion instructions (-71.6%)**, **3.09 billion cycles (-79.9%)**, and **705.85 ms (-79.7%)**. The remaining `2.40B`-instruction / `86.68 ms` gap breaks down into:

1. **Redundant intra-loop inline `RcInc` / `RcDec` (`gob_simd.ll:416-418`):** Because `Copy(l1, uniq_pre)` aliases `uniq_pre` across the hoisted `col_ptr` uses, `rc.rs` emits an inline RC check/inc/dec on `%t432.i`'s header word inside `bb32.i`. Eliding RC churn on unique hoisted `SoaVec` loops removes both instructions and the header memory dependency.
2. **Per-iteration bounds check** (`idx <= len && len - idx >= 4`) not yet hoisted out of `bb32.i`.
3. **128-bit (`<4 x float>`) vs. 256-bit (`<8 x float>`) width**, plus missing `noalias` metadata on distinct hoisted `SoaColPtr`s and `align 4` vs. provable `align 16` for `idx = ci * 4`.
