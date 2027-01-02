# `combined_soa`: Explicit `f32x4` SIMD (`gob-simd.gob`) vs. Auto-Vectorized `gob-full.gob` (`O3 + native`)

Date: 2027-01-03\
Build flags: `--target native --opt-level O3 --target-cpu native`\
Toolchain: `./target/release/gob` + `target/release/libgobln_runtime.a`\
Runner: `hyperfine --shell=none --warmup 2 --runs 5` (embedded PMU counters)

## 1. Summary of `bench/combined_soa/gob-simd.gob`

[gob-simd.gob](file:///home/enji/ai/gobln/bench/combined_soa/gob-simd.gob) leaves [gob-full.gob](file:///home/enji/ai/gobln/bench/combined_soa/gob-full.gob) untouched and implements the same problem (`n = 100000usize`, `4000` steps, `eps = 0.0001f32`, `dt = 0.01f32`, `k = -1.0f32`) using the Phase 1–3 explicit SIMD API:

- Main update loop steps over `chunks = n / 4usize` via `(0usize..chunks).fold(s, |acc, ci| ...)`, calling `col_load_f32x4` for `x`, `y`, `vx`, `f32x4` `fma`/`rsqrt_approx`/arithmetic, and `col_store_f32x4` for `vx`, followed by a scalar tail loop (`tail_start..n`).
- **Workaround for missing `boolx4` / `f32x4::select`:** Because Phases 1–3 do not yet provide lane comparisons or SIMD `select`, the exact `r2 > eps` guard is computed per lane (`(r2.lane(j) > eps).select(inv_r_raw.lane(j), 0.0f32)`) and repacked via `f32x4::new(...)`.
- Reduction (`checksum_simd`) accumulates `acc_v: f32x4` with `vx.fma(vx, x)` across chunks, finishes with `acc_v.sum_reassoc()`, and handles the scalar tail.

## 2. Output Parity

| Variant                           | Output                                             | Match |
| :-------------------------------- | :------------------------------------------------- | :---: |
| `bench/combined_soa/gob-full.gob` | `0.5 4.99237060546875 9.996085166931152 8466306.0` | exact |
| `bench/combined_soa/gob-simd.gob` | `0.5 4.99237060546875 9.996085166931152 8466306.0` | exact |

## 3. LLVM IR Comparison (`O3 + native`)

| Metric (text occurrences)                        | `gob-full.ll` (39,027 B) |          `gob-simd.ll` (39,051 B) |
| :----------------------------------------------- | -----------------------: | --------------------------------: |
| `<8 x float>` (AVX2 256-bit)                     |                       71 |                                 0 |
| `<4 x float>` (SSE 128-bit)                      |                       15 |                                57 |
| `call ptr @gob_soa_ensure_unique` (static sites) | 1 _(outside inner loop)_ | 1 _**(inside `ci` chunk loop!)**_ |
| `call i64 @gob_soa_len`                          |                        3 |      4 _(inside `ci` chunk loop)_ |
| `call ptr @gob_soa_col_ptr`                      |                        6 |      6 _(inside `ci` chunk loop)_ |
| `call i64 @gob_soa_col_get`                      |        3 _(printf only)_ |        8 _(scalar tail + printf)_ |
| `call ptr @gob_soa_col_set`                      |                        0 |                 1 _(scalar tail)_ |
| `@llvm.fma.v8f32`                                |                        8 |                                 0 |
| `@llvm.fma.v4f32`                                |                        2 |                                 5 |
| `@llvm.fma.f32`                                  |                        5 |                                 5 |
| `@llvm.sqrt.v8f32`                               |                        2 |                                 0 |
| `@llvm.sqrt.v4f32`                               |                        0 |                                 2 |
| `fdiv arcp afn <8 x float>`                      |                        1 |                                 0 |
| `fdiv arcp afn <4 x float>`                      |                        0 |                                 1 |
| `vector.reduce.fadd`                             |                        4 |                                 2 |

Key hot-loop excerpt from `gob_simd.ll` (lines 453–483):

```llvm
bb87.i:
  %t746.i = fcmp ogt float %t668.i, f0x38D1B717
  %t703.i = extractelement <4 x float> %t543.i, i64 3
  %spec.select105.i = select i1 %t746.i, float %t703.i, float 0.000000e+00
  br label %bb101.i
...
bb101.i:
  %t709.i = insertelement <4 x float> poison, float %6, i64 0
  %t711.i = insertelement <4 x float> %t709.i, float %7, i64 1
  %t713.i = insertelement <4 x float> %t711.i, float %8, i64 2
  %t715.i = insertelement <4 x float> %t713.i, float %9, i64 3
  ...
  %t763.i = call ptr @gob_soa_ensure_unique(ptr %l77.0113.i)
  %t764.i = call i64 @gob_soa_len(ptr nonnull %t763.i)
  %t767.i = call ptr @gob_soa_col_ptr(ptr nonnull %t763.i, i64 2)
  %t771.i = getelementptr [4 x i8], ptr %t767.i, i64 %t417.i
  store <4 x float> %t731.i, ptr %t771.i, align 4
```

## 4. Benchmark Comparison (`O3 + native`, 2 warmups, 5 runs)

| Variant        | Median (ms) | Mean (ms) | Min (ms) | ±σ (ms) | Delta (median)                       | Instructions (med) | CPU Cycles (med) | Cache Misses | Branch Misses |
| :------------- | ----------: | --------: | -------: | ------: | :----------------------------------- | -----------------: | ---------------: | -----------: | ------------: |
| `gob-full.gob` |       96.12 |     95.07 |    91.64 |    2.80 | baseline                             |      1,122,021,045 |      409,216,940 |    1,584,443 |        10,166 |
| `gob-simd.gob` |      965.08 |    968.41 |   963.03 |    8.69 | **+868.96 ms (+904%, 10.0× slower)** |     16,122,382,035 |    4,216,690,154 |    1,766,095 |        11,820 |

_(Note: `gob_simd_bin` executed **14.4× more instructions** with almost unchanged cache misses — `1.77M` vs `1.58M` — confirming the gap is compute/call/branch overhead rather than memory bandwidth. Also, `perf` standalone was unavailable in the sandbox; PMU counters above are the embedded `hyperfine` counters.)_

## 5. Key Takeaway

The explicit `f32x4` manual-loop approach is **10.0× slower (median)** than `gob-full.gob`'s fused auto-vectorized loop for three concrete reasons, in order of impact:

1. **Per-iteration CoW & metadata calls (primary blocker):** Calling `col_store_f32x4` inside `(0..chunks).fold(...)` executes `gob_soa_ensure_unique`, `gob_soa_len`, and `gob_soa_col_ptr` **100M times** (`4,000 × 25,000`) and prevents LLVM from hoisting base column pointers or proving `noalias`. A chunked/fused SIMD loop API (or loop-hoisted uniqueness check + raw `noalias align 32` column pointers) is required to eliminate this overhead.
2. **Missing `f32x4` lane comparison / `select` (`boolx4`):** Extracting all 4 lanes for scalar total-order `r2 > eps` branches and repacking via 4× `insertelement` emits a nested scalar branch/PHI cascade inside the hot loop instead of branchless `vcmpps` + `vandps`.
3. **128-bit (`<4 x float>`) vs. 256-bit (`<8 x float>`):** Explicit `f32x4` uses half the AVX2 lane width of `gob-full.gob`.
