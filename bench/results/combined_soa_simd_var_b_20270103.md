# Combined SoA SIMD `var_b` (`0.5³ = 0.125` Scaling Fold Peephole) Report

Date: `2027-01-03`\
Host: `AMD Ryzen 5 5600G` (`znver3`, AVX2 + FMA)\
Toolchain: LLVM `23.1.7`, `hyperfine --shell=none --warmup 3 --runs 7`\
Artifacts: `/tmp/combined_soa_simd_var_b/`

## 1. Diff Summary

Only the scoped compiler, test, and report files were modified (`M bench/binary_trees/rust.rs` was pre-existing and left untouched):

| File                                                |   LOC Delta | Purpose                                                                                                                                                                                                                                                                                                            |
| --------------------------------------------------- | ----------: | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `crates/gobln-llvm/src/codegen.rs`                  | `+599 / -5` | Add `var_b_unscaled_rsqrt` / `var_b_scaled_dt_fma` state, `register_fn_var_b_folds(&mut self, ir_fn: &IrFunction)` pre-scan gated on `self.use_avx_fma_rsqrt_256`, omit `fmul y0, 0.5` at matched `RsqrtApprox` sites, fold `dt * 0.125` directly at matched `SimdFma` sites, and add positive/negative unit tests |
| `tests/e2e_simd.rs`                                 | `+114 / -0` | Add `f32x8_var_b_folded_pattern_native_cpu_edge_cases` (`--target-cpu native` vs. baseline execution parity covering `0.0`, negative, `== eps`, `< eps`, `NaN`, `dt == 0.01`, `dt == -0.0`, and dynamic `dt`)                                                                                                      |
| `bench/results/combined_soa_simd_var_b_20270103.md` |    new file | This benchmark & verification report                                                                                                                                                                                                                                                                               |

No changes were made to `gobln-ir`, `gobln-wasm`, `gobln-syntax`, `gobln-typeck`, `gobln-runtime`, `library/`, any `.gob` benchmark source, `Cargo.toml`, `Cargo.lock`, `.github/workflows/ci.yml`, or `bench/binary_trees/rust.rs`.

### Preconditions Enforced in `register_fn_var_b_folds`

- Gated strictly on `self.use_avx_fma_rsqrt_256 == true`.
- Exact single-BB `f32x8` chain: `y_raw = RsqrtApprox(r2)`, `mask = Cmp(Gt|Ge, r2, eps_v)` (or flipped `Lt|Le, eps_v, r2`), `y_sel = Select(mask, y_raw, zero_v)`, `y2 = Mul(y_sel, y_sel)`, `y3 = Mul(y2, y_sel)` (or commuted), `prod = Mul(y3, other)` (or commuted), `consumer = SimdFma(prod, dt_v, acc)` (or commuted).
- Single-definition checks (`def_counts == 1`, including `ir_fn.params` as 1 implicit def) on `cons_dst`, `dt_v`/`dt_scalar`, `prod`, `y3`, `y2`, `y_sel`, `zero_v`/`zero_scalar`, `y_raw`, `r2`, `mask`, and `eps_v`/`eps_scalar`.
- Exact whole-function reference counts: `prod == 1`, `y3 == 1`, `y2 == 1`, `y_sel == 3` (2 in `y2`, 1 in `y3`), `y_raw == 1`.
- Constant bounds: `zero_val.to_bits() == 0` (exact `+0.0f32`), `eps_val.is_finite() && eps_val >= 1.0e-24f32`, `dt_val.is_finite() && (dt_val == 0.0 || dt_val.abs() >= 9.404e-38f32)`.
- `SimdSelect` (`vandps`) remains strictly before `y2` and `y3`.

## 2. Test Results

All commands ran offline with `env -u RUST_MIN_STACK`:

- `cargo test --offline -p gobln-llvm -p gobln-ir --quiet`:
  - `gobln-ir`: **34 passed, 0 failed**
  - `gobln-llvm`: **15 passed, 0 failed**
- `cargo build --offline -p gobln-cli --bin gob && cargo test --offline --test e2e_simd`:
  - `e2e_simd`: **17 passed, 0 failed**

`f32x8_var_b_scaling_fold_positive_and_negative_cases` verified all 18 cases on `Some("znver3")` (plus baseline `None`):

- **Positive (folded, `5.000000e-01` omitted, `dt * 0.125` emitted at `@llvm.fma.v8f32`, `select <8 x i1>` before `y2`, validated through `O3 znver3`, unscaled `dt` DCE'd):** `Positive`, `FlippedCmp`, `CommutedMulAndFma`, `NegZeroDt` (preserves `-0.0` bit pattern).
- **Negative (NOT folded — keeps `5.000000e-01` and does not emit scaled `dt`):** `ExtraUseYRaw`, `ExtraUseYSel`, `ExtraUseY2`, `ExtraUseY3`, `ExtraUseProd`, `NegZeroFalseArm` (`-0.0f32`), `NonZeroFalseArm` (`1.0f32`), `EpsTooSmall` (`1.0e-30f32`), `DynamicDt`, `SubnormalDt` (`1.0e-38f32`), `DifferentMaskR2`, `DoubleDefR2`, `CrossBlockUse`, `F32x4` (plus baseline `None` fallback to `fdiv arcp afn <8 x float>` with unscaled `dt`).

## 3. Dual-Build Parity, ASM/IR Verification, and `llvm-mca`

All 3 release binaries produced exact output parity:

```text
gob_full_bin:         0.5 4.99237060546875 9.996085166931152 8466306.0
gob_simd_native_bin:  0.5 4.99237060546875 9.996085166931152 8466306.0
gob_simd_default_bin: 0.5 4.99237060546875 9.996085166931152 8466306.0
```

### Native (`O3 --target-cpu native`) Hot Loop (`t447.i`)

One unrolled slice (15 SIMD instructions; 4 slices = 60 SIMD insns + 4 loop-control insns = 64 insns total):

```asm
19180: vmovaps      ymm1, YMMWORD PTR [r13+rdi*1-0x60]
19187: vmovaps      ymm0, YMMWORD PTR [r12+rdi*1-0x60]
1918e: add          rsi, 0x4
19192: vfmadd213ps  ymm1, ymm1, ymm4
19197: vfmadd231ps  ymm1, ymm0, ymm0
1919c: vrsqrtps     ymm2, ymm1
191a0: vmulps       ymm3, ymm2, ymm2
191a4: vfnmadd213ps ymm3, ymm1, ymm5
191a9: vcmpltps     ymm1, ymm4, ymm1
191ae: vmulps       ymm2, ymm2, ymm3
191b2: vandps       ymm1, ymm1, ymm2
191b6: vmulps       ymm2, ymm1, ymm1
191ba: vmulps       ymm1, ymm1, ymm2
191be: vmulps       ymm0, ymm1, ymm0
191c2: vfnmadd213ps ymm0, ymm7, YMMWORD PTR [rax+rdi*1-0x60]
191c9: vmovaps      YMMWORD PTR [rax+rdi*1-0x60], ymm0
```

- **LLVM IR (`gob_simd_native.ll`):** All 4 unrolled slices + epilogue emit `@llvm.x86.avx.rsqrt.ps.256` and `@llvm.fma.v8f32(<8 x float> %t492.i, <8 x float> splat (float 1.250000e-03), <8 x float> %t459.i)`. Zero `splat (float 5.000000e-01)` or `splat (float 1.000000e-02)` remain in the hot loop.
- **Hoisted constant:** `.rodata` offset `0xec01c` holds `0ad7a33a` (`0x3AA3D70A` = `0.00125f32`), broadcast into `ymm7` before the loop (`1911b: vbroadcastss ymm7, DWORD PTR [rip+0xd2ef8]`).
- **Loop counts:** `15` SIMD insns/slice (`64` total loop insns incl. `add`, `sub`, `cmp`, `jne`), `vaddps = 0`, `vmovaps = 12` (4 slices × (2 loads + 1 store)), `spills = 0`.
- **`llvm-mca -mcpu=znver3 -x86-asm-syntax=intel -iterations=100`:**
  - `Total Cycles: 2432` (**`24.32` cyc/iter**)
  - `Total uOps: 6400` (`64` uOps/iter), `IPC: 2.63`, `Block RThroughput: 20.0`
  - Port pressure per iteration: `FP0 [8] = 22.00`, `FP1 [9] = 22.00`, `FP2 [10] = 2.00`, `FP3 [11] = 2.00`, `LSU/LD [12.0/12.1] = 8.00 / 8.00`, `ST [13] = 4.00`

### Default `x86-64` Fallback (`O3`, no `--target-cpu`)

`gob_simd_default.ll` confirms clean fallback:

- `llvm.x86.avx.rsqrt.ps.256` count: **0**
- Line 357: `%t472.i = fdiv arcp afn <8 x float> splat (float 1.000000e+00), %t469.i`
- Line 364: `%t495.i = call <8 x float> @llvm.fma.v8f32(<8 x float> %t491.i, <8 x float> splat (float f0x3C23D70A), <8 x float> %t459.i)` (unscaled `dt = 0.01f32`)

## 4. 3-Way Benchmark Table (`O3 + native`, 3 warmups, 7 runs)

| Variant                                |         Median |           Mean |            Min |        Max |    Stddev |      Instructions |        CPU Cycles | Cache Misses | Branch Misses |
| -------------------------------------- | -------------: | -------------: | -------------: | ---------: | --------: | ----------------: | ----------------: | -----------: | ------------: |
| `gob-full.gob` (current run)           |     `95.49 ms` |     `95.63 ms` |     `92.65 ms` | `99.40 ms` | `2.41 ms` |   `1,122,021,330` |     `398,414,867` |  `1,578,090` |      `10,324` |
| `gob-simd.gob` (`var_a`, prior report) |     `84.41 ms` |     `83.97 ms` |     `81.87 ms` |          — | `1.66 ms` |     `871,918,227` |     `354,717,753` |  `1,640,948` |      `10,195` |
| `gob-simd.gob` (`var_b`, new)          | **`78.27 ms`** | **`78.83 ms`** | **`76.29 ms`** | `82.38 ms` | `2.20 ms` | **`821,914,226`** | **`330,091,273`** |  `1,551,498` |      `10,306` |

- **`var_b` vs. `var_a`:** `-6.14 ms` median (`-7.3%`), `-50,004,001` instructions (`-5.7%`), `-24,626,480` cycles (`-6.9%`).
- **`var_b` vs. `gob-full.gob`:** `-17.22 ms` median (`-18.0%`), `-300,107,104` instructions (`-26.7%`), `-68,323,594` cycles (`-17.1%`).

## 5. Working Tree Check

```text
 M bench/binary_trees/rust.rs
 M crates/gobln-llvm/src/codegen.rs
 M tests/e2e_simd.rs
?? bench/results/combined_soa_simd_var_b_20270103.md
```

Only the scoped files (`crates/gobln-llvm/src/codegen.rs`, `tests/e2e_simd.rs`) and this new report were changed; pre-existing `M bench/binary_trees/rust.rs` was left untouched. No commits or pushes were made.
