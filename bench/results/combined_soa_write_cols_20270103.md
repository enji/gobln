# `combined_soa`: `write_cols` Variant vs. Single-Column `gob-full.gob` (`O3 + native`)

Date: 2027-01-03\
Build flags: `--target native --opt-level O3 --target-cpu native`\
Toolchain: `./target/release/gob` + `target/release/libgobln_runtime.a`\
Runner: `hyperfine --shell=none --warmup 2 --runs 5` (embedded PMU counters)

## 1. Design Note & `gob-multicol.gob` Changes

Inspecting [gob-full.gob](file:///home/enji/ai/gobln/bench/combined_soa/gob-full.gob) showed that `step_bodies` only updates a **single** column (`s.vx`) via `.write_col(s, s.vx)`; `x`, `y`, and `vy` are read-only in that benchmark, so there are no separate `write_col` passes inside `gob-full.gob` to merge.

To keep `gob-full.gob` untouched and preserve exact numerical parity (`0.5 4.99237060546875 9.996085166931152 8466306.0`), [gob-multicol.gob](file:///home/enji/ai/gobln/bench/combined_soa/gob-multicol.gob) rewrites the step sink as a 2-column `.write_cols(s, s.vx, s.vy)` returning `(ax.fma(dt, vx), vy)` (pass-through `vy`), keeping identical `n = 100000usize`, `4000` steps, `eps`, `dt`, `k`, `fma`, `select`, `rsqrt_approx`, and `sum_reassoc`.

Because LLVM proves the pass-through `s.vy[i] = s.vy[i]` store is redundant under `O3`, a supplementary 2-column **genuine update** (`(ax.fma(dt, vx), ay.fma(dt, vy))`) comparison (`two_pass_vx_vy.gob` vs. `one_pass_vx_vy.gob`) was also run strictly under `/tmp/combined_soa_audit/` to measure the real-world win of merging two `.write_col` passes into one `.write_cols` pass.

## 2. Output Parity

| Variant                                      | Output                                                  | Match |
| :------------------------------------------- | :------------------------------------------------------ | :---: |
| `bench/combined_soa/gob-full.gob`            | `0.5 4.99237060546875 9.996085166931152 8466306.0`      | exact |
| `bench/combined_soa/gob-multicol.gob`        | `0.5 4.99237060546875 9.996085166931152 8466306.0`      | exact |
| `/tmp/combined_soa_audit/two_pass_vx_vy.gob` | `0.5 -0.005898850038647652 9.996085166931152 3422973.0` | exact |
| `/tmp/combined_soa_audit/one_pass_vx_vy.gob` | `0.5 -0.005898850038647652 9.996085166931152 3422973.0` | exact |

## 3. LLVM IR Comparison

### Primary: `gob-full.gob` vs. `gob-multicol.gob`

Pre-inlining (`--opt-level O0 --emit-llvm`) confirms single-pass 2-column fusion with zero tuple allocation:

- `gob-full.gob` (`write_col`):
  `define internal fastcc void @__gob_fn_3___gob_soa_fused_63(i64 %p0, ptr noalias align 32 %p1, ptr noalias readonly align 32 %p2, ptr noalias readonly align 32 %p3, ptr noalias readonly align 32 %p4, float %p5, float %p6, float %p7)` (1 writable, 3 readonly)
- `gob-multicol.gob` (`write_cols`):
  `define internal fastcc void @__gob_fn_3___gob_soa_fused_63(i64 %p0, ptr noalias align 32 %p1, ptr noalias align 32 %p2, ptr noalias readonly align 32 %p3, ptr noalias readonly align 32 %p4, float %p5, float %p6, float %p7)` (2 writable, 2 readonly)

Optimized (`O3 + native`, fused kernel inlined into `main`):

| Metric                               | `gob-full.ll` (39,027 B) | `gob-multicol.ll` (39,035 B) |
| :----------------------------------- | -----------------------: | ---------------------------: |
| `gob_soa_ensure_unique` (decl+calls) |                        2 |                            2 |
| `gob_soa_len` (decl+calls)           |                        4 |                            4 |
| `gob_soa_col_ptr` (decl+calls)       |                        7 |                            7 |
| `gob_alloc` (decl+calls)             |                        3 |                            3 |
| `<8 x float>` occurrences            |                       71 |                           71 |
| `<4 x double>` occurrences           |                        0 |                            0 |
| `@llvm.fma.*` occurrences            |                       15 |                           15 |
| `@llvm.sqrt.*` occurrences           |                        5 |                            5 |

_(Counts above reflect regex occurrences across the emitted LLVM IR including declarations, matching both `gob_full.ll` and `gob_multicol.ll` identically; `O0` verifies exactly 1 `gob_soa_ensure_unique`, 1 fused kernel call, and 0 tuple `gob_alloc` in `step_bodies`.)_

Under `O3 + native`, LLVM eliminates the redundant `s.vy[i] = s.vy[i]` store and produces an identical `<8 x float>` AVX2 `vector.body` (3× `@llvm.fma.v8f32`, 1× `@llvm.sqrt.v8f32` + `fdiv arcp afn`).

### Supplementary: Genuine 2-Column `(vx, vy)` Update (`/tmp/combined_soa_audit/`)

Pre-inlining (`O0`) confirms 2 separate fused kernels in `two_pass_vx_vy.gob` (`@__gob_fn_3___gob_soa_fused_64` + `@__gob_fn_4___gob_soa_fused_65`, 1 writable col each) collapse into 1 fused kernel in `one_pass_vx_vy.gob` (`@__gob_fn_3___gob_soa_fused_63`, 2 writable cols `ptr noalias align 32`).

| Metric                               | `two_pass.ll` (45,749 B) | `one_pass.ll` (40,280 B) |
| :----------------------------------- | -----------------------: | -----------------------: |
| `gob_soa_ensure_unique` (decl+calls) |                        3 |                        2 |
| `gob_soa_len` (decl+calls)           |                        6 |                        4 |
| `gob_soa_col_ptr` (decl+calls)       |                       11 |                        7 |
| `gob_alloc` (decl+calls)             |                        3 |                        3 |
| `<8 x float>` occurrences            |                      103 |                       83 |
| `@llvm.fma.*` occurrences            |                       21 |                       17 |
| `@llvm.sqrt.*` occurrences           |                        8 |                        5 |

## 4. Benchmark Results (`O3 + native`, 2 warmups, 5 runs)

### Primary: `gob-full.gob` vs. `gob-multicol.gob`

| Variant            |          Median (ms) |            Mean (ms) |             Min (ms) | ±σ (ms) | Instructions (med) |   CPU Cycles (med) | Cache Misses (med) | Branch Misses (med) |
| :----------------- | -------------------: | -------------------: | -------------------: | ------: | -----------------: | -----------------: | -----------------: | ------------------: |
| `gob-full.gob`     |                95.73 |                95.72 |                92.93 |    2.69 |      1,122,021,037 |        404,830,758 |          1,546,914 |              10,265 |
| `gob-multicol.gob` |                93.06 |                93.85 |                92.37 |    1.78 |      1,122,017,039 |        396,949,407 |          1,676,786 |              10,222 |
| **Delta**          | **-2.67 ms (-2.8%)** | **-1.87 ms (-2.0%)** | **-0.56 ms (-0.6%)** |       — |         **-3,998** | **-7.88M (-1.9%)** |           +129,872 |                 -43 |

_Interpretation:_ With pass-through `vy`, both variants compile to identical AVX2 hot loops; the small wall-time difference is within run-to-run jitter (min `92.93 ms` vs. `92.37 ms`).

### Supplementary: Genuine 2-Column `(vx, vy)` Update (`/tmp/combined_soa_audit/`)

| Variant                                 |                   Median (ms) |                     Mean (ms) |               Min (ms) | ±σ (ms) |    Instructions (med) |      CPU Cycles (med) |    Cache Misses (med) | Branch Misses (med) |
| :-------------------------------------- | ----------------------------: | ----------------------------: | ---------------------: | ------: | --------------------: | --------------------: | --------------------: | ------------------: |
| `two_pass_vx_vy.gob` (2× `.write_col`)  |                        186.35 |                        186.04 |                 181.04 |    4.09 |         2,272,498,747 |           802,144,098 |             2,928,950 |              14,506 |
| `one_pass_vx_vy.gob` (1× `.write_cols`) |                        118.36 |                        117.68 |                 114.38 |    2.43 |         1,322,046,677 |           482,493,738 |             2,092,501 |              10,269 |
| **Delta**                               | **-67.99 ms (-36.5%, 1.57×)** | **-68.36 ms (-36.7%, 1.58×)** | **-66.66 ms (-36.8%)** |       — | **-950.45M (-41.8%)** | **-319.65M (-39.9%)** | **-836,449 (-28.6%)** | **-4,237 (-29.2%)** |

Merging two real `(vx, vy)` updates into a single `.write_cols(s, s.vx, s.vy)` pass eliminates the duplicate `r2` / `rsqrt_approx` / `inv_r3` computation and second pass over `x`, `y`, `vx`, `vy`, cutting instructions by **41.8%**, cache misses by **28.6%**, and runtime by **36.7% (1.58× faster)**.
