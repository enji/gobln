# `nbody` (`O3 + native`) After Stack `alloca` for Non-Escaping `VecGetRaw` POD Temporaries

- **Date:** `2027-01-03` | **Host:** `AMD Ryzen 5 5600G with Radeon Graphics` (`znver3`), `LLVM 23.1.7`, `rustc 1.102.0-nightly`
- **Protocol:** `hyperfine --style none --shell=none --warmup 1 --runs 3`
- **Parity:** Exact match (`-0.169075164` / `-0.169059907`)

## Comparison Table (`O3 + native`)

| Variant                                                   | Median [ms] |    Min [ms] | ±σ [ms] | Ratio (Gobln/Rust) | Delta vs Prior Gobln `O3+native`                                             |
| :-------------------------------------------------------- | ----------: | ----------: | ------: | -----------------: | :--------------------------------------------------------------------------- |
| Original Gobln `O3+native` (`nbody_o3_vs_o2_20270103.md`) |     2418.31 |     2417.82 |    7.59 |             1.300× | —                                                                            |
| Prior Gobln `O3+native` (`nbody_rt_attrs_20270103.md`)    |     2404.78 |     2401.74 |    2.05 |             1.288× | `-13.53 ms` (`-0.56%`)                                                       |
| **New Gobln `O3+native` (`VecGetRaw` stack `alloca`)**    | **2112.13** | **2111.17** |    2.56 |         **1.134×** | **`-292.65 ms` (`-12.17%`) vs prior / `-306.18 ms` (`-12.66%`) vs original** |
| Prior Rust `O3+native`                                    |     1866.42 |     1864.96 |    1.01 |             1.000× | —                                                                            |
| New Rust `O3+native`                                      |     1862.58 |     1857.41 |   48.23 |             1.000× | —                                                                            |

## Perf Counters (Median)

| Variant                                                |                              Instructions |                   CPU Cycles |        Branch Misses |
| :----------------------------------------------------- | ----------------------------------------: | ---------------------------: | -------------------: |
| Prior Gobln `O3+native` (`nbody_rt_attrs_20270103.md`) |                            24,200,420,206 |               10,524,210,725 |               13,154 |
| **New Gobln `O3+native` (`VecGetRaw` stack `alloca`)** | **18,150,418,784** (`-6.05B` / `-25.00%`) | **9,253,542,631** (`-1.27B`) | **7,493** (`-43.0%`) |
| Prior Rust `O3+native`                                 |                            14,250,323,203 |                8,162,753,540 |                6,325 |
| New Rust `O3+native`                                   |                            14,250,323,901 |                8,157,439,518 |                6,315 |

## IR & Disassembly Highlights (`gob_attrs.ll` vs `gob_alloca.ll`)

| Metric                                         |        Prior (`gob_attrs.ll` / `gob_attrs_entry.s`) | New (`gob_alloca.ll` / `gob_alloca_entry.s`) |
| :--------------------------------------------- | --------------------------------------------------: | -------------------------------------------: |
| IR lines                                       |                                                 903 |                                        1,385 |
| `@__gob_fn_2_energy`                           | Separate fn (`memory(readwrite, target_mem: read)`) |                            **Fully inlined** |
| `gob_alloc_uninit` / `gob_free` calls (module) |                                               6 / 1 |                                    **5 / 0** |
| `llvm.trap` / `ud2`                            |                                               0 / 0 |                                    **0 / 0** |
| `llvm.assume` calls (module)                   |                                                   3 |                                        **0** |
| Heap loads/stores inside 50M-step loop         |                              Rolled (per-step loop) |              **0 / 0** (all 5 bodies in SSA) |
| `n == 5` unrolled straight-line 50M-step loop  |                                                  No |                  **Yes** (1 backward branch) |
| `vsqrt` / `vdiv` (entry fn)                    |                   3 / 5 (scalar `vsqrtsd`/`vdivsd`) |             **10 / 12** (`vsqrtpd`/`vdivpd`) |
| `vsqrt` / `vdiv` (50M-step loop)               |                                      3 / 3 (scalar) |      **4 / 4** (`1 × ymm + 3 × xmm` packed!) |
| Branches (`j*` / `jmp`, entry fn)              |                                                  24 |                                        **9** |

## Findings

- **Full `n == 5` unrolling + SLP vectorization unlocked:** Replacing the non-escaping 80-byte `Body` `VecGetRaw` temporary with an entry-block `alloca [80 x i8], align 16` (`rc = -1`, zero `gob_alloc_uninit`/`gob_free`) allowed LLVM 23 to prove `energy()` does not mutate `bodies.len()`, inline `energy()` completely, constant-fold `n == 5` across `energy()` + `ensure_unique()`, unroll both nested `0..5` / `i+1..5` loops into a single straight-line 50M-step loop with **0 heap loads/stores**, **1 backward branch**, **1 × `v4f64` + 3 × `v2f64` `sqrt`/`fdiv`**, and **0 `llvm.trap`/`llvm.assume`/`gob_free`**.
- **Remaining `1.134×` gap (`+3.90B` insns, `78` insns/iter vs Rust):**
  - The 50M-step loop (`gob_loop.s`, `484` lines) currently has **`128` `[rsp+...]` stack spills** and **`63` `vperm`/`vunpck`/`vshuf`/`vinsert`/`vextract` instructions** because `ymm` (`v4f64`) SLP packing exceeds the 16 AVX2 vector registers on `x86_64` (unlike Rust's narrower `v2f64` SLP layout).
