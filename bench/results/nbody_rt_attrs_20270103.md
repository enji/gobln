# `nbody` (`O3 + native`) After LLVM 23 Runtime Declaration Attributes

- **Date:** `2027-01-03` | **Host:** `AMD Ryzen 5 5600G with Radeon Graphics` (`znver3`), `LLVM 23.1.7`, `rustc 1.102.0-nightly`
- **Protocol:** `hyperfine --style none --shell=none --warmup 1 --runs 3`
- **Parity:** Exact match (`-0.169075164` / `-0.169059907`)

## Comparison Table (`O3 + native`)

| Variant                                                    | Median [ms] | Min [ms] | ±σ [ms] | Ratio (Gobln/Rust) | Delta vs Prior Gobln `O3+native` |
| :--------------------------------------------------------- | ----------: | -------: | ------: | -----------------: | :------------------------------- |
| Prior Gobln `O3+native` (`nbody_vec_len_prop_20270103.md`) |     2434.54 |  2429.78 |    3.28 |             1.301× | —                                |
| **New Gobln `O3+native` (LLVM 23 runtime attrs)**          | **2404.78** |  2401.74 |    2.05 |         **1.288×** | **`-29.76 ms` (`-1.22%`)**       |
| Prior Rust `O3+native`                                     |     1871.49 |  1864.23 |    5.01 |             1.000× | —                                |
| New Rust `O3+native`                                       |     1866.42 |  1864.96 |    1.01 |             1.000× | —                                |

## Perf Counters (Median)

| Variant                   |                             Instructions |                     CPU Cycles | Branch Misses |
| :------------------------ | ---------------------------------------: | -----------------------------: | ------------: |
| Prior Gobln `O3+native`   |                           26,500,420,522 |                 10,645,685,151 |        13,438 |
| **New Gobln `O3+native`** | **24,200,420,206** (`-2.30B` / `-8.68%`) | **10,524,210,725** (`-121.5M`) |        13,154 |
| Prior Rust `O3+native`    |                           14,250,323,503 |                  8,198,992,079 |         6,227 |
| New Rust `O3+native`      |                           14,250,323,203 |                  8,162,753,540 |         6,325 |

## IR & Disassembly Highlights (`gob_len.ll` vs `gob_attrs.ll`)

| Metric                                       | Prior (`gob_len.ll` / `gob_len_entry.s`) | New (`gob_attrs.ll` / `gob_attrs_entry.s`) |
| :------------------------------------------- | ---------------------------------------: | -----------------------------------------: |
| IR lines                                     |                                      981 |                                        903 |
| `llvm.trap` calls (module)                   |                                        6 |                                      **0** |
| `llvm.assume` calls (module)                 |                                       10 |                                          3 |
| `load ptr` / `load i64` inside 50M-step loop |                                    2 / 1 |                                  **0 / 0** |
| `llvm.sqrt` / `fdiv` calls (module)          |                                   9 / 10 |                                     9 / 10 |
| Hot-function assembly lines                  |                                      573 |                                        555 |
| `vsqrt` / `vdiv` / `ud2` (hot fn)            |                                3 / 5 / 1 |                              3 / 5 / **0** |
| Branches (`j*` / `jmp`, hot fn)              |                                       28 |                                     **24** |

## Findings

- **What improved immediately:**
  - `gob_alloc`, `gob_alloc_uninit`, `gob_free`, `gob_vec_new`, `gob_vec_data_ptr`, `gob_vec_get128`, `gob_vec_get_bytes`, `gob_vec_push_bytes`, `gob_vec_set_bytes`, and `gob_vec_ensure_unique` now carry sound LLVM 23 attributes (`memory(...)`, `captures(none)`, `readonly`/`writeonly`, `noalias`/`nonnull`, `allockind`, `allocsize(0)`, `"alloc-family"="gob_alloc"`).
  - `@__gob_fn_2_energy` narrowed to `ptr nonnull readonly captures(none) %p0`.
  - All **6 `llvm.trap()`** calls (and the `ud2` instruction) were eliminated, `%t885.us.i` (`vec->data`) was hoisted completely out of the 50M-step loop (`load ptr` 2 → 0, `load i64` 1 → 0), branch count dropped `28 → 24`, instructions dropped **`-2.30B` (`-8.68%`)**, and wall time improved **`-29.76 ms` (`-1.22%`, `1.301× → 1.288×`)**.
- **Exact remaining blocker for `n == 5` unrolling + SLP `vsqrtpd`/`vdivpd`:**
  - Inside `__gob_fn_2_energy`, the temporary `Body` copy for `gob_vec_get_bytes` is still heap-allocated via `gob_alloc_uninit(80)` + `gob_free(...)`. LLVM 23's `PostOrderFunctionAttrsPass` does not exclude writes to `allockind("alloc")` heap objects from the caller's `memory(...)` summary, so `energy()` still gets `memory(readwrite, target_mem: read)`, blocking `%t978.i` from folding across `energy()`.
  - Verified in a `/tmp` probe: replacing only that non-escaping `gob_alloc_uninit(80)`/`gob_free` temporary in `energy()` with a stack `alloca [80 x i8]` immediately turns `energy()` into `memory(read, argmem: readwrite, inaccessiblemem: readwrite)` and constant-folds `%t978.i == 5` completely across `energy()` + `ensure_unique` (zero `len` load before `bb8.preheader.i`).
