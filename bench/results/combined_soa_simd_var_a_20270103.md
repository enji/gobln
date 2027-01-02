# `combined_soa`: `var_a` (`@llvm.x86.avx.rsqrt.ps.256` + FMA-NR1) for `f32x8::rsqrt_approx` (`O3 + native`)

Date: 2027-01-03\
Build flags: `--target native --opt-level O3 --target-cpu native` (plus default baseline `--target native --opt-level O3` fallback check)\
Toolchain: `./target/release/gob` + `target/release/libgobln_runtime.a` (LLVM `23.1.7`, GCC `16.2.1`)\
Runner: `hyperfine --shell=none --warmup 3 --runs 7` (embedded PMU counters)

## 1. Diff Summary (`3 files changed, 248 insertions(+), 18 deletions(-)`)

- **`crates/gobln-llvm/src/lib.rs` (`+2/-2`):** Re-exported `emit_llvm_ir_with_cpu` and forwarded `target_cpu` in `emit_native_object_with_cpu`. No edits required in `crates/gobln-cli/`.
- **`crates/gobln-llvm/src/codegen.rs` (`+199` / `-18`):**
  - Added `emit_llvm_ir_with_cpu(ir, mode, target_cpu)` (keeping `emit_llvm_ir(ir, mode)` calling it with `None`).
  - Added `has_x86_64_avx_fma(target_cpu: Option<&str>) -> bool`: requires `is_x86_64_target() == true`; returns `false` for `None`; uses `std::arch::is_x86_feature_detected!("avx") && is_x86_feature_detected!("fma")` for `Some("native")`; matches explicit AVX+FMA CPU names (`x86-64-v3`, `x86-64-v4`, `haswell`..`lunarlake`, `znver1`..`znver5`); conservatively returns `false` for AVX-only CPUs (`sandybridge`, `ivybridge`), baseline `x86-64`/`x86-64-v2`, and unknown CPU names.
  - Emits `var_a` only for `IrType::F32x8` `RsqrtApprox` when `has_x86_64_avx_fma` is `true`:
    ```llvm
    %y0  = call <8 x float> @llvm.x86.avx.rsqrt.ps.256(<8 x float> %vv)
    %y2  = fmul <8 x float> %y0, %y0
    %ny2 = fneg <8 x float> %y2
    %s   = call <8 x float> @llvm.fma.v8f32(<8 x float> %ny2, <8 x float> %vv, <8 x float> splat (float 3.000000e+00))
    %h   = fmul <8 x float> %y0, splat (float 5.000000e-01)
    %t   = fmul <8 x float> %h, %s
    ```
  - Declares `@llvm.x86.avx.rsqrt.ps.256` and `@llvm.fma.v8f32` (`nounwind willreturn memory(none)`) **only** when `emitted_avx_rsqrt_256` is `true` so baseline IR stays clean.
  - `IrType::F32x4`, `IrType::F64x2`, and baseline/fallback `F32x8` remain unchanged (`fdiv arcp afn` / `sqrt`).
- **`tests/e2e_simd.rs` (`+63`):** Added `f32x8_rsqrt_approx_native_cpu_and_baseline_masked_edge_cases`.

## 2. Test Results & Edge-Case Note

- `env -u RUST_MIN_STACK cargo test --offline -p gobln-llvm -p gobln-ir --quiet`: **14/14** `gobln-llvm` (including new `f32x8_rsqrt_approx_uses_avx_fma_var_a_and_falls_back_on_baseline`), **34/34** `gobln-ir`.
- `env -u RUST_MIN_STACK cargo test --offline --test e2e_simd --quiet`: **16/16** passed (both default CPU and `--target-cpu native`).
- **Edge-case note:** For `x == 0.0`, raw `vrsqrtps(0.0) = +Inf`, so NR1 yields `fma(-Inf * +Inf, 0.0, 3.0) = NaN` (unlike `1.0 / sqrt(0.0) = +Inf`). Callers using `f32x8::select(r2.gt(eps), r2.rsqrt_approx(), zero_v)` mask `0.0`, negative values, `<= eps`, and `NaN` to exact `+0.0` (verified in `f32x8_rsqrt_approx_native_cpu_and_baseline_masked_edge_cases`).

## 3. Dual-Build Verification (`/tmp/combined_soa_simd_var_a/`)

| Build                                  | Output Parity                                      |    `llvm.x86.avx.rsqrt.ps.256` | `fdiv arcp afn <8 x float>` | Status              |
| :------------------------------------- | :------------------------------------------------- | -----------------------------: | --------------------------: | :------------------ |
| `gob-full.gob` (`O3 + native`)         | `0.5 4.99237060546875 9.996085166931152 8466306.0` |                              — |                           — | exact               |
| `gob-simd.gob` (`O3 + native`)         | `0.5 4.99237060546875 9.996085166931152 8466306.0` | **6** (decl + 4 slices + epil) |                       **0** | exact               |
| `gob-simd.gob` (`O3` default `x86-64`) | `0.5 4.99237060546875 9.996085166931152 8466306.0` |                          **0** |                       **1** | exact (no `SIGILL`) |

`t447.i` ASM (`--target-cpu native`, `68` insns/iter, `llvm-mca -mcpu=znver3`: **`26.10` cyc/iter, `IPC=2.61`, `FP0=23.99`, `FP1=24.01`, `spills=0`, `vaddps=0`, `vmovaps=12`, `vfnmadd=8`**):

```asm
vmovaps      ymm1, YMMWORD PTR [r13+rdi*1-0x60]
vmovaps      ymm0, YMMWORD PTR [rax+rdi*1-0x60]
add          rsi, 0x4
vfmadd213ps  ymm1, ymm1, ymm4
vfmadd231ps  ymm1, ymm0, ymm0
vrsqrtps     ymm2, ymm1
vmulps       ymm3, ymm2, ymm2
vmulps       ymm2, ymm2, ymm6
vfnmadd213ps ymm3, ymm1, ymm5
vcmpltps     ymm1, ymm4, ymm1
vmulps       ymm2, ymm2, ymm3
vandps       ymm1, ymm1, ymm2
vmulps       ymm2, ymm1, ymm1
vmulps       ymm1, ymm1, ymm2
vmulps       ymm0, ymm1, ymm0
vfnmadd213ps ymm0, ymm8, YMMWORD PTR [r12+rdi*1-0x60]
vmovaps      YMMWORD PTR [r12+rdi*1-0x60], ymm0
```

## 4. Three-Way Benchmark Comparison (`O3 + native`, 3 warmups, 7 runs)

| Variant                                       | Median (ms) | Mean (ms) |  Min (ms) |  ±σ (ms) | vs. `gob-full`                      | vs. prior `87.88 ms`                            | Instructions (med) |    Cycles (med) |  Cache Misses | Branch Misses |
| :-------------------------------------------- | ----------: | --------: | --------: | -------: | :---------------------------------- | :---------------------------------------------- | -----------------: | --------------: | ------------: | ------------: |
| `gob-full.gob` (current)                      |       94.01 |     94.00 |     92.34 |     1.35 | baseline                            | —                                               |      1,122,021,333 |     399,224,717 |     1,610,716 |        10,302 |
| `gob-simd.gob` (prior `align 32` + `noalias`) |       87.88 |     88.94 |     86.95 |     2.16 | -6.13 ms (-6.5%)                    | baseline                                        |        921,918,231 |     375,860,654 |     1,575,481 |        10,199 |
| `gob-simd.gob` (**`var_a`**)                  |   **84.41** | **83.97** | **81.87** | **1.66** | **-9.60 ms (-10.2%, 1.11× faster)** | **-3.47 ms (-3.9% med, -4.97 ms / -5.6% mean)** |    **871,918,227** | **354,717,753** | **1,640,948** |    **10,195** |

Exact parity holds across all three builds, matching the `/tmp` prototype (`84.27 ms` median / `84.15 ms` mean) within noise while dropping **50.0M instructions** and **21.1M cycles (-5.6%)** relative to the prior `align 32` + `noalias` baseline.
