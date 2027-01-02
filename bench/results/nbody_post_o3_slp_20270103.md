# `nbody` (`O3 + native`) After Post-`default<O3>` `function(slp-vectorizer,instcombine,dce)`

- **Date:** `2027-01-03` | **Host:** `AMD Ryzen 5 5600G with Radeon Graphics` (`znver3`), `LLVM 23.1.7`, `rustc 1.102.0-nightly` (`LLVM 23.1.5`)
- **Protocol:** `hyperfine --style none --shell=none --warmup 1 --runs 3` (`nbody`), `--warmup 2 --runs 5` (`combined_soa`)
- **Parity:** Exact match on `nbody` (`-0.169075164` / `-0.169059907`) and `combined_soa/gob-full.gob` (`0.5 4.99237060546875 9.996085166931152 8466306.0`)

## Comparison Table (`nbody`, `O3 + native`)

| Variant                                                     | Median [ms] |    Min [ms] | ±σ [ms] | Ratio (Gobln/Rust) | Delta vs Prior Gobln `O3+native`                                       |
| :---------------------------------------------------------- | ----------: | ----------: | ------: | -----------------: | :--------------------------------------------------------------------- |
| Original Gobln `O3+native` (`nbody_o3_vs_o2_20270103.md`)   |     2418.31 |     2417.82 |    7.59 |             1.300× | —                                                                      |
| Prior Gobln `O3+native` (`nbody_alloca_vecget_20270103.md`) |     2112.13 |     2111.17 |    2.56 |             1.134× | `-306.18 ms` (`-12.66%`) vs orig                                       |
| **New Gobln `O3+native` (`O3 + post-SLP`)**                 | **2093.62** | **2085.34** |   17.13 |         **1.123×** | **`-18.51 ms` (`-0.88%`) vs prior / `-324.69 ms` (`-13.43%`) vs orig** |
| Prior Rust `O3+native`                                      |     1862.58 |     1857.41 |   48.23 |             1.000× | —                                                                      |
| New Rust `O3+native`                                        |     1864.13 |     1863.47 |    5.05 |             1.000× | —                                                                      |

## Perf Counters (`nbody`, Median)

| Variant                                                     |                              Instructions |                   CPU Cycles | Branch Misses |
| :---------------------------------------------------------- | ----------------------------------------: | ---------------------------: | ------------: |
| Prior Gobln `O3+native` (`nbody_alloca_vecget_20270103.md`) |                            18,150,418,784 |                9,253,542,631 |         7,493 |
| **New Gobln `O3+native` (`O3 + post-SLP`)**                 | **16,150,418,742** (`-2.00B` / `-11.02%`) | **9,164,378,596** (`-89.2M`) |         7,496 |
| Prior Rust `O3+native`                                      |                            14,250,323,901 |                8,157,439,518 |         6,315 |
| New Rust `O3+native`                                        |                            14,250,323,440 |                8,166,415,392 |         6,278 |

## Compile-Time Comparison (`bench/nbody/gob.gob`, `O3 + native`)

| Build                               |     Real |     User |      Sys |
| :---------------------------------- | -------: | -------: | -------: |
| Prior `O3` (`default<O3>`)          | `0.291s` | `0.178s` | `0.090s` |
| New `O3 + post-SLP`                 | `0.285s` | `0.187s` | `0.082s` |
| New `O3 + post-SLP` (`--emit-llvm`) | `0.287s` | `0.187s` | `0.084s` |

## Hot-Loop Disassembly Breakdown (50M-step loop)

| Metric                                  | Prior (`gob_alloca_bin`) |                New (`gob_slp_bin`) |  Rust (`rust_bin`) |
| :-------------------------------------- | -----------------------: | ---------------------------------: | -----------------: |
| Total instructions                      |                      480 |                    **427** (`-53`) |                364 |
| Loop bytes / start align                |       `2,172 B` / `0x30` |  **`1,940 B`** (`-232 B`) / `0x30` | `1,652 B` / `0x20` |
| `[rsp+...]` spills (load / store / RMW) |         128 (`45/47/36`) |        **112** (`36/39/37`, `-16`) |    90 (`33/31/26`) |
| Shuffles / lane ops                     |                       75 |                                 75 |                 63 |
| `ymm` / `xmm` / `*sd` arith             |           `20 / 78 / 77` | **`20 / 102 / 29`** (`-48` `*sd`!) |     `25 / 106 / 5` |
| `vsqrt*` (`ymm` / `xmm` / `sd`)         |              `1 / 3 / 0` |                        `1 / 3 / 0` |        `0 / 5 / 0` |
| `vdiv*` (`ymm` / `xmm` / `sd`)          |              `1 / 3 / 0` |                        `1 / 3 / 0` |        `0 / 5 / 0` |

## `combined_soa/gob-full.gob` Smoke Check (`O3 + native`, `--warmup 2 --runs 5`)

| Variant             | Median [ms] |  Min [ms] | ±σ [ms] | Output Parity                                      |
| :------------------ | ----------: | --------: | ------: | :------------------------------------------------- |
| Prior `O3`          |       94.13 |     94.00 |    1.38 | `0.5 4.99237060546875 9.996085166931152 8466306.0` |
| New `O3 + post-SLP` |       96.06 | **91.97** |    2.71 | Exact match                                        |
