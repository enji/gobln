# `combined_soa`: Branchless `f32x4::gt` + `f32x4::select` Re-benchmark (`O3 + native`)

Date: 2027-01-03\
Build flags: `--target native --opt-level O3 --target-cpu native`\
Toolchain: `./target/release/gob` + `target/release/libgobln_runtime.a`\
Runner: `hyperfine --shell=none --warmup 2 --runs 5` (embedded PMU counters)

## 1. Change in `bench/combined_soa/gob-simd.gob`

Hoisted `let zero_v = f32x4::splat(0.0f32);` alongside `eps_v` / `dt_v` / `k_v` and replaced the 4-lane scalar `r2.lane(j) > eps` `.select(...)` + `f32x4::new(...)` repack with branchless `f32x4::select(r2.gt(eps_v), inv_r_raw, zero_v)`. Everything else (`col_load_f32x4`, `col_store_f32x4`, `fma`, `rsqrt_approx`, scalar tail, `checksum_simd`) remained unchanged.

## 2. Output Parity

| Variant                                      | Output                                             | Match |
| :------------------------------------------- | :------------------------------------------------- | :---: |
| `bench/combined_soa/gob-full.gob`            | `0.5 4.99237060546875 9.996085166931152 8466306.0` | exact |
| `bench/combined_soa/gob-simd.gob` (`select`) | `0.5 4.99237060546875 9.996085166931152 8466306.0` | exact |

## 3. LLVM IR Comparison (`O3 + native`)

| Metric (text occurrences)                   | `gob-full.ll` (39,027 B) | Prior `gob-simd.ll` (39,051 B) | New `gob-simd.ll` (34,969 B) |
| :------------------------------------------ | -----------------------: | -----------------------------: | ---------------------------: |
| `<8 x float>` (AVX2)                        |                       71 |                              0 |                            0 |
| `<4 x float>` (SSE)                         |                       15 |                             57 |                           43 |
| `fcmp ogt <4 x float>`                      |                        0 |                              0 |                        **1** |
| `select <4 x i1>`                           |                        0 |                              0 |                        **1** |
| `call ptr @gob_soa_ensure_unique`           | 1 _(outside inner loop)_ |         1 _(inside `ci` loop)_ |       1 _(inside `ci` loop)_ |
| `call i64 @gob_soa_len`                     |                        3 |         4 _(inside `ci` loop)_ |       4 _(inside `ci` loop)_ |
| `call ptr @gob_soa_col_ptr`                 |                        6 |         6 _(inside `ci` loop)_ |       6 _(inside `ci` loop)_ |
| `call i64 @gob_soa_col_get`                 |        3 _(printf only)_ |            8 _(tail + printf)_ |          8 _(tail + printf)_ |
| `call ptr @gob_soa_col_set`                 |                        0 |                     1 _(tail)_ |                   1 _(tail)_ |
| `@llvm.fma.v8f32` / `v4f32` / `f32`         |                8 / 2 / 5 |                      0 / 5 / 5 |                    0 / 5 / 5 |
| `@llvm.sqrt.v8f32` / `v4f32` / `f32`        |                2 / 0 / 3 |                      0 / 2 / 3 |                    0 / 2 / 3 |
| `fdiv arcp afn <8 x float>` / `<4 x float>` |                    1 / 0 |                          0 / 1 |                        0 / 1 |
| `vector.reduce.fadd`                        |                        4 |                              2 |                            2 |

Hot-loop excerpt (`gob_simd.ll` lines 370–400): the entire scalar branch/`phi`/repack cascade is gone and replaced by two branchless vector instructions:

```llvm
%t459.i = call ptr @gob_soa_col_ptr(ptr %l79.068.i, i64 0)
%t463.i = load <4 x float>, ptr %t462.i, align 4
%t494.i = call ptr @gob_soa_col_ptr(ptr %l79.068.i, i64 1)
%t498.i = load <4 x float>, ptr %t497.i, align 4
%t529.i = call ptr @gob_soa_col_ptr(ptr %l79.068.i, i64 2)
%t533.i = load <4 x float>, ptr %t532.i, align 4
...
%t546.i = fdiv arcp afn <4 x float> splat (float 1.000000e+00), %t543.i
%t549.i = fcmp ogt <4 x float> %t541.i, splat (float f0x38D1B717)
%t553.i = select <4 x i1> %t549.i, <4 x float> %t546.i, <4 x float> zeroinitializer
...
%t601.i = call ptr @gob_soa_ensure_unique(ptr %l79.068.i)
%t602.i = call i64 @gob_soa_len(ptr nonnull %t601.i)
%t605.i = call ptr @gob_soa_col_ptr(ptr nonnull %t601.i, i64 2)
store <4 x float> %t569.i, ptr %t609.i, align 4
```

## 4. Three-Way Benchmark Comparison (`O3 + native`, 2 warmups, 5 runs)

| Variant                                    | Median (ms) |  Mean (ms) |   Min (ms) |  ±σ (ms) | Delta vs. `gob-full`         | Delta vs. prior `gob-simd` | Instructions (med) |      Cycles (med) |  Cache Misses | Branch Misses |
| :----------------------------------------- | ----------: | ---------: | ---------: | -------: | :--------------------------- | :------------------------- | -----------------: | ----------------: | ------------: | ------------: |
| `gob-full.gob` (current)                   |       95.19 |      95.55 |      94.38 |     1.24 | baseline                     | —                          |      1,122,021,043 |       398,467,119 |     1,595,611 |        10,368 |
| `gob-simd.gob` (prior, scalar lane branch) |      965.08 |     968.41 |     963.03 |     8.69 | +868.96 ms (10.0× slower)    | baseline                   |     16,122,382,035 |     4,216,690,154 |     1,766,095 |        11,820 |
| `gob-simd.gob` (`f32x4::gt` + `select`)    |  **885.79** | **885.50** | **881.07** | **3.13** | **+790.60 ms (9.3× slower)** | **-79.29 ms (-8.2%)**      | **12,422,381,943** | **3,864,313,958** | **1,585,659** |    **11,735** |

## 5. Remaining Gap Takeaway

- Replacing the per-lane scalar branching/repack with branchless `f32x4::gt` + `f32x4::select` cleanly eliminated **3.70 billion instructions (-22.95%)**, **352M cycles**, and **79.29 ms (-8.22% median)**, and brought cache misses down to match `gob-full.gob` (`1.59M` vs. `1.60M`).
- The **remaining 11.30B-instruction / 790.60 ms (9.3×) gap** vs. `gob-full.gob` is now almost entirely due to **per-iteration runtime calls inside the `ci` chunk loop**:
  - `1× gob_soa_ensure_unique` (`100M` calls across `4,000 × 25,000` chunks)
  - `1× gob_soa_len` (`100M` calls)
  - `4× gob_soa_col_ptr` (`400M` calls)
  - Plus 128-bit (`<4 x float>`) vs. 256-bit (`<8 x float>`) vector width.
- Hoisting `gob_soa_ensure_unique`, `gob_soa_len`, and `gob_soa_col_ptr` out of the loop (e.g., via a chunked/fused SIMD `SoaVec` loop API with `noalias align 32` column pointers) is the single dominant remaining win.
