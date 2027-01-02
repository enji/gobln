# `nbody` (`O3 + native`) After `gob_vec_ensure_unique` `len`-Invariance (`@llvm.assume`)

- **Date:** `2027-01-03` | **Host:** `AMD Ryzen 5 5600G with Radeon Graphics` (`znver3`), `LLVM 23.1.7`, `rustc 1.102.0-nightly`
- **Protocol:** `hyperfine --style none --shell=none --warmup 1 --runs 3`
- **Parity:** Exact match (`-0.169075164` / `-0.169059907`)

## Comparison Table (`O3 + native`)

| Variant                                                    | Median [ms] | Min [ms] | ±σ [ms] | Ratio (Gobln/Rust) | Delta vs Prior Gobln `O3+native` |
| :--------------------------------------------------------- | ----------: | -------: | ------: | -----------------: | :------------------------------- |
| Prior Gobln `O3+native` (`nbody_o3_vs_o2_20270103.md`)     |     2418.31 |  2417.82 |    7.59 |             1.300× | —                                |
| **New Gobln `O3+native` (`ensure_unique` `@llvm.assume`)** | **2431.00** |  2427.67 |   13.39 |         **1.304×** | `+12.69 ms` (`+0.52%`)           |
| Prior Rust `O3+native`                                     |     1860.77 |  1857.80 |    4.39 |             1.000× | —                                |
| New Rust `O3+native`                                       |     1864.88 |  1856.79 |    5.43 |             1.000× | —                                |

## IR Finding

- `@llvm.assume(new_len == old_len)` eliminates the redundant post-`gob_vec_ensure_unique` `len` load and lets LLVM deduce `nonnull` (`call void @llvm.assume(i1 true) [ "nonnull"(ptr %t253.i.i) ]`).
- `nbody` still does **not** constant-fold `n == 5`, unroll, or SLP-vectorize (`vsqrtsd`/`vdivsd` remain scalar) because `old_len` itself originates from 5 opaque `gob_vec_push_bytes(...)` calls after `gob_vec_new(56, 5)` (LLVM only sees `old_len >= 5`).
- Propagating `len = 0` on `gob_vec_new` and `new_len == old_len + 1` on `gob_vec_push*` (combined with this `ensure_unique` invariance) is the remaining piece needed to unlock `n == 5` unrolling and SLP `vsqrtpd`/`vdivpd`.
