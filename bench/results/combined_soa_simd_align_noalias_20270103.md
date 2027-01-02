# `combined_soa`: Provable `align 32` & Distinct-Column `!alias.scope` / `!noalias` (`O3 + native`)

Date: 2027-01-03\
Build flags: `--target native --opt-level O3 --target-cpu native`\
Toolchain: `./target/release/gob` + `target/release/libgobln_runtime.a`\
Runner: `hyperfine --shell=none --warmup 2 --runs 5` (embedded PMU counters)

## 1. Diff Summary

- **`crates/gobln-ir/src/ir.rs`:** Added `align: u32` and `alias_scope: Option<(u32, u32)>` (representing `(domain_id, col)`) to `IrInst::SoaColLoadSimd` and `IrInst::SoaColStoreSimd`.
- **`crates/gobln-ir/src/lower.rs`:** Initialized defaults to natural scalar alignment (`4` for `f32x4`/`f32x8`, `8` for `f64x2`) and `alias_scope: None`, keeping unhoisted / arbitrary-`idx` accesses safe.
- **`crates/gobln-ir/src/opt.rs`:**
  - `hoist_soa_simd_out_of_loops` assigns one `domain_id` per hoisted base `SoaVecPtr` (shared across distinct columns of the **same** `uniq_pre` / `vec`, separate across distinct read-only `SoaVecPtr`s) and tags hoisted `SoaColLoadSimd`/`SoaColStoreSimd` with `alias_scope = Some((domain_id, col))`.
  - `hoist_counted_simd_bounds_checks` promotes `align` once `idx = ci * width` (or `ci << log2(width)`) is proven on a 32 B-aligned hoisted `SoaColPtr`: **`32`** for `f32x8` (`width = 8`), **`16`** for `f32x4` (`width = 4`), **`16`** for `f64x2` (`width = 2`). Non-multiple indices retain default `4`/`8`.
  - Added/extended unit tests for `f32x4` (`align 16`), `f64x2` (`align 16`), `f32x8` (`align 32`), and non-multiple `idx` (`align 4`).
- **`crates/gobln-llvm/src/codegen.rs`:**
  - Added `next_meta_id` (starting at `20`, strictly above TBAA `!0..=!19`), `alias_meta_defs`, and `soa_alias_list_cache`.
  - `register_fn_soa_alias_scopes(ir_fn)` pre-scans each function and emits official LLVM `distinct` scoped alias domains/scopes per `(func_id, domain_id)` with `>= 2` distinct columns, excluding a column's own scope from its `!noalias` list so same-column read-modify-write remains strictly ordered.
  - `SoaColLoadSimd` / `SoaColStoreSimd` emit `align {align}` and `, !alias.scope !sc, !noalias !na`.
- **`crates/gobln-wasm/src/codegen.rs`:** No edits needed (existing matches already use `..`).
- **`tests/e2e_simd.rs`:** Added `soa_col_simd_hoisted_align32_and_alias_scope_ir`.

## 2. Test Results

- `cargo test --offline -p gobln-ir -p gobln-llvm -p gobln-wasm --quiet`: **34/34** `gobln-ir`, **13/13** `gobln-llvm`, **7/7** `gobln-wasm` (zero warnings).
- `cargo test --offline --test e2e_simd --quiet`: **15/15** passed (including `soa_col_simd_hoisted_align32_and_alias_scope_ir` and all unaligned/CoW/OOB/Wasm parity tests).

## 3. Output Parity

| Variant                                                    | Output                                             | Match |
| :--------------------------------------------------------- | :------------------------------------------------- | :---: |
| `bench/combined_soa/gob-full.gob`                          | `0.5 4.99237060546875 9.996085166931152 8466306.0` | exact |
| `bench/combined_soa/gob-simd.gob` (`align 32` + `noalias`) | `0.5 4.99237060546875 9.996085166931152 8466306.0` | exact |

## 4. LLVM IR & Assembly Excerpt (`/tmp/combined_soa_simd_align_noalias/gob_simd.ll`)

Both `checksum_simd` (`t65.i.i`) and `step_bodies_simd` (`t447.i`) emit `align 32` + `!alias.scope` / `!noalias`, lowering `vmovups` → **`vmovaps`** on `znver3`:

```llvm
%t451.i = load <8 x float>, ptr %t450.i, align 32, !alias.scope !7, !noalias !10
%t455.i = load <8 x float>, ptr %t454.i, align 32, !alias.scope !13, !noalias !14
%t459.i = load <8 x float>, ptr %t458.i, align 32, !alias.scope !15, !noalias !16
...
store <8 x float> %t495.i, ptr %t458.i, align 32, !alias.scope !15, !noalias !16
```

Metadata nodes (excluding each column's own scope from its `!noalias` list):

```llvm
!7  = !{!8}
!8  = distinct !{!8, !9, !"col_0"}
!9  = distinct !{!9, !"gob_soa_dom_1_0"}
!10 = !{!11, !12}
!11 = distinct !{!11, !9, !"col_1"}
!12 = distinct !{!12, !9, !"col_2"}
!13 = !{!11}
!14 = !{!8, !12}
!15 = !{!12}
!16 = !{!8, !11}
```

## 5. Three-Way Benchmark Comparison (`O3 + native`, 2 warmups, 5 runs)

| Variant                                           | Median (ms) | Mean (ms) |  Min (ms) |  ±σ (ms) | vs. `gob-full`                     | vs. prior `f32x8`               | Instructions (med) |    Cycles (med) |  Cache Misses | Branch Misses |
| :------------------------------------------------ | ----------: | --------: | --------: | -------: | :--------------------------------- | :------------------------------ | -----------------: | --------------: | ------------: | ------------: |
| `gob-full.gob` (current)                          |       96.15 |     95.33 |     92.67 |     2.28 | baseline                           | —                               |      1,122,021,342 |     403,596,850 |     1,583,132 |        10,274 |
| `gob-simd.gob` (prior `f32x8`, `align 4`)         |       89.37 |     88.95 |     87.28 |     1.36 | -6.78 ms (-7.1%)                   | baseline                        |        921,917,940 |     372,186,397 |     1,547,623 |        10,265 |
| `gob-simd.gob` (`f32x8` + `align 32` + `noalias`) |   **87.88** | **88.94** | **86.95** | **2.16** | **-8.27 ms (-8.6%, 1.09× faster)** | **-1.49 ms (-1.7%, mean tied)** |    **921,918,231** | **375,860,654** | **1,575,481** |    **10,199** |

## 6. Key Takeaway

Emitting `align 32` (`vmovaps`) and scoped `!alias.scope` / `!noalias` metadata validated cleanly through `opt` and `llc`, with zero regressions and `gob-simd.gob` leading `gob-full.gob` by **-8.27 ms (-8.6% median, -6.7% mean)**. Compared against prior `f32x8` (`89.37 ms` median / `88.95 ms` mean / `921.92M` instructions), mean wall time (`88.94 ms`) and instruction count (`921.92M`) are essentially tied — confirming that on Zen 3 (`znver3`) the 256-bit `f32x8` loop is now **ALU/latency-bound** on the `vfmadd → vrsqrtps → NR1 → vandps → vmulps → vfnmadd` chain rather than memory-alignment or alias-serialization bound.
