# `combined_soa/gob-full.gob` (`O3 + native`) After `SoaVec` LLVM 23 Attrs, `len` Invariance & `VecBuf` `align 16`

- **Date:** `2027-01-03` | **Host:** `AMD Ryzen 5 5600G with Radeon Graphics` (`znver3`), `LLVM 23.1.7`
- **Protocol:** `hyperfine --style none --shell=none --warmup 2 --runs 5`
- **Parity:** Exact match (`0.5 4.99237060546875 9.996085166931152 8466306.0`)

## Comparison Table (`bench/combined_soa/gob-full.gob`, `O3 + native`)

| Variant                                                        | Median [ms] |  Min [ms] |  ±σ [ms] | Delta vs Prior            |
| :------------------------------------------------------------- | ----------: | --------: | -------: | :------------------------ |
| Prior `O3 + post-SLP` (`nbody_post_o3_slp_20270103.md`)        |       96.06 |     91.97 |     2.71 | —                         |
| **New `O3 + post-SLP` + `SoaVec` attrs + `VecBuf` `align 16`** |   **94.31** | **93.28** | **1.91** | **`-1.75 ms` (`-1.82%`)** |

## Perf Counters (`gob_full_bin`, Median)

| Metric        |         Value |
| :------------ | ------------: |
| Instructions  | 1,122,021,032 |
| CPU Cycles    |   397,100,302 |
| Branch Misses |        10,284 |

## Key IR Observations (`gob_full.ll`)

- Updated declarations emitted verbatim:
  - `declare nonnull ptr @gob_soa_ensure_unique(ptr) local_unnamed_addr #1`
  - `declare i64 @gob_soa_len(ptr readonly captures(none)) local_unnamed_addr #2`
  - `declare ptr @gob_soa_col_ptr(ptr readonly captures(none), i64) local_unnamed_addr #3`
- Inside the 4000-step loop, `%t104.i = call ptr @gob_soa_ensure_unique(ptr %l60.018.i)` propagates `nonnull` to all 5 downstream calls (`gob_soa_len` + 4× `gob_soa_col_ptr`), and `call void @llvm.assume(i1 %t106.i)` preserves `new_len == old_len` across `gob_soa_ensure_unique` (the loop header runs `%t28611.i.i = icmp sgt i64 %t103.i, 0` on the pre-call length).
- Call counts in `gob_full.ll`: `gob_soa_ensure_unique: 1`, `gob_soa_len: 3`, `gob_soa_col_ptr: 6`, `llvm.assume: 1`.
  - `@gob_soa_col_ptr(ptr nonnull %t104.i, i64 3)` (unused `s.vy` read) stays live because `memory(argmem: read, inaccessiblemem: readwrite)` conservatively preserves `gob_contract_trap` side effects.
- Fused kernel vectorization remains intact:
  - `step_bodies` runs 8-wide AVX2 `<8 x float>` with `@llvm.fma.v8f32`, `@llvm.sqrt.v8f32`, `fdiv arcp afn <8 x float>`, `!alias.scope`, and `!noalias`.
  - `checksum` (`.sum_reassoc()`) runs 4×8 unrolled `<8 x float>` reduction (`vec.phi`..`vec.phi14`).
- `bench/combined_soa/gob-full.gob` contains no `VecBuf` fused kernel; `align 16` on `VecBuf` params is verified by unit test `soa_attrs_len_assume_and_vecbuf_align16_under_o3`.
