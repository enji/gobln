# `nbody` (`O3 + native`) After `gob_vec_new` & `gob_vec_push*` `len` Propagation (`@llvm.assume`)

- **Date:** `2027-01-03` | **Host:** `AMD Ryzen 5 5600G with Radeon Graphics` (`znver3`), `LLVM 23.1.7`, `rustc 1.102.0-nightly`
- **Protocol:** `hyperfine --style none --shell=none --warmup 1 --runs 3`
- **Parity:** Exact match (`-0.169075164` / `-0.169059907`)

## Comparison Table (`O3 + native`)

| Variant                                                            | Median [ms] | Min [ms] | ±σ [ms] | Ratio (Gobln/Rust) | Delta vs Prior Gobln `O3+native` |
| :----------------------------------------------------------------- | ----------: | -------: | ------: | -----------------: | :------------------------------- |
| Prior Gobln `O3+native` (`nbody_ensure_unique_len_20270103.md`)    |     2431.00 |  2427.67 |   13.39 |             1.304× | —                                |
| **New Gobln `O3+native` (`vec_new` + `vec_push*` `@llvm.assume`)** | **2434.54** |  2429.78 |    3.28 |         **1.301×** | `+3.54 ms` (`+0.15%`)            |
| Prior Rust `O3+native`                                             |     1864.88 |  1856.79 |    5.43 |             1.000× | —                                |
| New Rust `O3+native`                                               |     1871.49 |  1864.23 |    5.01 |             1.000× | —                                |

## Perf Counters (Median)

| Variant                 |   Instructions |     CPU Cycles | Branch Misses |
| :---------------------- | -------------: | -------------: | ------------: |
| Prior Gobln `O3+native` | 26,500,420,357 | 10,650,318,166 |        13,427 |
| New Gobln `O3+native`   | 26,500,420,522 | 10,645,685,151 |        13,438 |
| Prior Rust `O3+native`  | 14,250,323,348 |  8,162,198,178 |         6,291 |
| New Rust `O3+native`    | 14,250,323,503 |  8,198,992,079 |         6,227 |

## IR & Disassembly Highlights (`gob_after.ll` vs `gob_len.ll`)

| Metric                              | Prior (`gob_after.ll` / `gob_after_main.s`) | New (`gob_len.ll` / `gob_len_entry.s`) |
| :---------------------------------- | ------------------------------------------: | -------------------------------------: |
| IR lines                            |                                         990 |                                    981 |
| `llvm.trap` calls (module)          |                                           7 |                                      6 |
| `llvm.assume` calls (module)        |                                           6 |                                     10 |
| `llvm.sqrt` / `fdiv` calls (module) |                                      9 / 10 |                                 9 / 10 |
| Hot-function assembly lines         |                                         576 |                                    573 |
| `vsqrt` / `vdiv` / `ud2` (hot fn)   |                                   3 / 5 / 1 |                              3 / 5 / 1 |
| Branches (`j*` / `jmp`, hot fn)     |                                          29 |                                     28 |

## Findings

- **What did fold:** In a straight-line chain (`VecNew` + 3× `VecPush` + `VecEnsureUnique` + `VecLen`), LLVM `O3` now constant-folds the length directly to `ret i64 3` (verified by `vec_new_and_push_constant_fold_len_under_o3`). In `nbody`, the bounds check `icmp ult %t113.i.i, 5` and its `llvm.trap()` block inside `offset_momentum` were eliminated (`llvm.trap` 7 → 6, branches 29 → 28), and `nonnull` was deduced on each `gob_vec_push_bytes` return value.
- **Why `advance` (50M-step hot loop) still did not fold `n == 5`:**
  1. In `offset_momentum` (`t975.i`), LLVM still did not retain `len == 5` across the 5 `gob_vec_push_bytes` + `gob_rc_dec` calls and `t306.i.i = @gob_vec_ensure_unique(...)` (`call void @llvm.assume(i1 true) [ "nonnull"(ptr %t138.i.i) ]`).
  2. Immediately before the 50M-step loop, `%t541.i = tail call fastcc double @__gob_fn_2_energy(ptr nonnull %t315.i.i)` runs, and `%t978.i = load i64, ptr %t977.i` loads `len` **after** `energy()`. Because `__gob_fn_2_energy` calls opaque `@gob_alloc_uninit` and `@gob_vec_get_bytes` (without `argmemonly`/`captures(none)`), LLVM cannot prove `%t315.i.i->len` is unmodified across `energy()`.
  3. Consequently, the hot loop stays rolled with scalar `vsqrtsd` / `vdivsd`, identical instruction count (~~26.5B), and unchanged wall-clock ratio (~~`1.301×`).
- **Next lever:** Hoisting/preserving the `len` value across read-only calls (`energy`) or adding `captures(none)` / `noalias` / pure runtime annotations for `gob_vec_new`, `gob_vec_push*`, `gob_vec_get_bytes`, and `gob_rc_dec` is required before LLVM can see `n == 5` at the start of the 50M-step loop (and unroll `bb8.i` / `bb14.i` with SLP `vsqrtpd`/`vdivpd`).
