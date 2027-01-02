# `combined_soa`: Explicit `f32x8` / `boolx8` Benchmark vs. `gob-full.gob` (`O3 + native`)

Date: 2027-01-03\
Build flags: `--target native --opt-level O3 --target-cpu native`\
Toolchain: `./target/release/gob` + `target/release/libgobln_runtime.a`\
Runner: `hyperfine --shell=none --warmup 2 --runs 5` (embedded PMU counters)

## 1. Diff Summary (`bench/combined_soa/gob-simd.gob`, `+18/-18`)

In both `step_bodies_simd` and `checksum_simd`:

- `chunks = n / 4usize` → `chunks = n / 8usize`, `idx = ci * 4usize` → `idx = ci * 8usize`, `tail_start = chunks * 4usize` → `tail_start = chunks * 8usize`
- `f32x4::splat(...)` → `f32x8::splat(...)`
- `col_load_f32x4` / `col_store_f32x4` → `col_load_f32x8` / `col_store_f32x8`
- `f32x4::select(r2.gt(eps_v), inv_r_raw, zero_v)` → `f32x8::select(r2.gt(eps_v), inv_r_raw, zero_v)`

`fma`, `rsqrt_approx`, arithmetic, `sum_reassoc()`, and the scalar tail loop structure are unchanged.

## 2. Output Parity

| Variant                                     | Output                                             | Match |
| :------------------------------------------ | :------------------------------------------------- | :---: |
| `bench/combined_soa/gob-full.gob`           | `0.5 4.99237060546875 9.996085166931152 8466306.0` | exact |
| `bench/combined_soa/gob-simd.gob` (`f32x8`) | `0.5 4.99237060546875 9.996085166931152 8466306.0` | exact |

## 3. LLVM IR Verification (`/tmp/combined_soa_simd_f32x8/gob_simd.ll` vs. `gob_full.ll`)

All `gob_soa_ensure_unique`, `gob_soa_len`, `gob_soa_col_ptr`, RC ops, and bounds checks (`lshr i64 %t408.i, 3`) are hoisted out of both inner loops (`step_bodies_simd` `t447.i` **4× unrolled** = 32 floats/branch; `checksum_simd` `t65.i.i` **8× unrolled** = 64 floats/branch):

| Pattern                                          | `gob_simd.ll` (`f32x8`) | `gob_full.ll` |
| :----------------------------------------------- | ----------------------: | ------------: |
| `<8 x float>`                                    |                     119 |            44 |
| `<4 x float>`                                    |                   **0** |             9 |
| `fcmp ogt <8 x float>`                           |                       5 |             — |
| `select <8 x i1>`                                |                       5 |             — |
| `@llvm.fma.v8f32`                                |                      25 |             8 |
| `@llvm.sqrt.v8f32`                               |                       6 |             — |
| `fdiv arcp afn <8 x float>`                      |                       5 |             1 |
| `vector.reduce.fadd`                             |                       2 |             4 |
| `lshr i64 .*, 3`                                 |                       3 |             — |
| `gob_soa_ensure_unique` (decl + preheader)       |                       2 |             — |
| `gob_soa_len` (decl + preheaders)                |                       5 |             — |
| `gob_soa_col_ptr` (decl + preheaders)            |                       6 |             — |
| `gob_contract_trap` (decl + single hoisted trap) |                       2 |             — |

Inner loop excerpt (`gob_simd.ll:433-469`, first slice of 4× unrolled `t447.i`, default `align 4`):

```llvm
  %t431.i = lshr i64 %t408.i, 3
  %t435.not.i = icmp samesign ugt i64 %t22335.i, %t431.i
  br i1 %t435.not.i, label %t644.i, label %bb28.preheader.i
...
t447.i:
  %t444.i = shl i64 %l72.060.i, 3
  %t450.i = getelementptr [4 x i8], ptr %t417.i, i64 %t444.i
  %t451.i = load <8 x float>, ptr %t450.i, align 4
  %t454.i = getelementptr [4 x i8], ptr %t415.i, i64 %t444.i
  %t455.i = load <8 x float>, ptr %t454.i, align 4
  %t458.i = getelementptr [4 x i8], ptr %t419.i, i64 %t444.i
  %t459.i = load <8 x float>, ptr %t458.i, align 4
  %t463.i = call <8 x float> @llvm.fma.v8f32(<8 x float> %t455.i, <8 x float> %t455.i, <8 x float> splat (float f0x38D1B717))
  %t467.i = call <8 x float> @llvm.fma.v8f32(<8 x float> %t451.i, <8 x float> %t451.i, <8 x float> %t463.i)
  %t469.i = call <8 x float> @llvm.sqrt.v8f32(<8 x float> %t467.i)
  %t472.i = fdiv arcp afn <8 x float> splat (float 1.000000e+00), %t469.i
  %t475.i = fcmp ogt <8 x float> %t467.i, splat (float f0x38D1B717)
  %t479.i = select <8 x i1> %t475.i, <8 x float> %t472.i, <8 x float> zeroinitializer
  %t482.i = fmul <8 x float> %t479.i, %t479.i
  %t485.i = fmul <8 x float> %t479.i, %t482.i
  %t488.i = fneg <8 x float> %t451.i
  %t491.i = fmul <8 x float> %t485.i, %t488.i
  %t495.i = call <8 x float> @llvm.fma.v8f32(<8 x float> %t491.i, <8 x float> splat (float f0x3C23D70A), <8 x float> %t459.i)
  store <8 x float> %t495.i, ptr %t458.i, align 4
```

On `znver3` (AVX2), LLVM lowers each slice directly to 256-bit `ymm` instructions (`vmovups`, `vfmadd213ps`, `vfmadd231ps`, `vrsqrtps` + NR1, `vcmpltps` + `vandps`, `vfnmadd213ps`).

## 4. Three-Way Benchmark Comparison (`O3 + native`, 2 warmups, 5 runs)

| Variant                         | Median (ms) | Mean (ms) |  Min (ms) |  ±σ (ms) | vs. `gob-full`                     | vs. prior `f32x4` hoist2             | Instructions (med) |    Cycles (med) |  Cache Misses | Branch Misses |
| :------------------------------ | ----------: | --------: | --------: | -------: | :--------------------------------- | :----------------------------------- | -----------------: | --------------: | ------------: | ------------: |
| `gob-full.gob` (current)        |       94.41 |     95.60 |     93.93 |     2.10 | baseline                           | —                                    |      1,122,021,059 |     402,612,021 |     1,567,275 |        10,347 |
| `gob-simd.gob` (`f32x4` hoist2) |      168.79 |    168.84 |    167.06 |     1.40 | +74.38 ms (1.79× slower)           | baseline                             |      1,821,957,747 |     726,362,194 |     1,551,992 |        10,272 |
| `gob-simd.gob` (`f32x8`)        |   **89.37** | **88.95** | **87.28** | **1.36** | **-5.04 ms (-5.3%, 1.06× faster)** | **-79.42 ms (-47.1%, 1.89× faster)** |    **921,917,940** | **372,186,397** | **1,547,623** |    **10,265** |

## 5. Takeaway & Remaining Differences

Widening `f32x4` → `f32x8` cut instructions nearly in half (`1.82B → 0.92B`, **-49.4%**) and wall time nearly in half (`168.79 ms → 89.37 ms`, **1.89× faster**), **surpassing auto-vectorized `gob-full.gob` (`94.41 ms`) by `-5.04 ms` (`-5.3%` median, `-7.0%` mean, `-17.8%` instructions, `-7.6%` cycles)** because:

1. **2-instruction branchless mask (`vcmpltps` + `vandps`)** vs. `gob-full.gob`'s 4-instruction NaN-safe mask (`vcmpordps` + `vcmpnltps` + `vandps` + `vandnps`).
2. **4× unrolling** (32 floats per loop branch vs. 8 floats in `gob-full.gob`).
3. **Full 256-bit `ymm` utilization** (`<4 x float>: 0`).

Only two optional micro-optimizations remain for `gob-simd.gob`:

- **`noalias` metadata** on distinct hoisted `SoaColPtr`s (so LLVM can schedule slice `i+1` loads before slice `i`'s `store`).
- **Provable `align 32`** for `idx = ci * 8` (currently emits `vmovups` with `align 4`).
