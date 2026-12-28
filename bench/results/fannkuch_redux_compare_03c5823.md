# `fannkuch_redux` (`N = 10`) Comparison (`03c5823`)

- **Commit:** `03c5823` (`bench/gob/fannkuch_redux.gob`)
- **Host:** AMD Ryzen 5 5600G with Radeon Graphics (12T), `Linux 7.3.9-arch1-1 x86_64`
- **Toolchains:** `target/release/gob` (`gob 0.1.0`, built at `03c5823`) (verified telemetry-free), `rustc 1.102.0-nightly (8eb778d04 2026-11-12)`, `ocamlopt 5.5.2 (flambda: false)`, `wasmtime 52.0.1 (f2806c6e8 2026-12-22)`
- **Protocol:** 1 unrecorded warm-up → 5 interleaved serial rounds with rotated start order; byte-exact stdout verified on every run (`'73196\nPfannkuchen(10) = 38\n'`).

## Results (`N = 10`)

| Variant               | Source / Style                                                 | Runs (ms)                                |    Min |     Median |    Max | vs Rust O2 | vs Rust O3 | vs OCaml mut | Peak RSS (KB) |                          Artifact | Stdout |
| :-------------------- | :------------------------------------------------------------- | :--------------------------------------- | -----: | ---------: | -----: | ---------: | ---------: | -----------: | ------------: | --------------------------------: | :----: |
| **Gobln Native (O2)** | `bench/gob/fannkuch_redux.gob`, immutable `Vec` + Perceus FBIP | `229.72, 226.07, 230.88, 225.61, 224.68` | 224.68 | **226.07** | 230.88 |      1.45x |      1.46x |        1.17x |        13,888 |                     `5,766,464 B` |   OK   |
| **Gobln `.cwasm`**    | `bench/gob/fannkuch_redux.gob`, immutable `Vec` + Perceus FBIP | `409.70, 423.81, 423.46, 414.02, 410.71` | 409.70 | **414.02** | 423.81 |      2.65x |      2.67x |        2.15x |        15,348 | `105,824 B` (`.wasm`: `32,249 B`) |   OK   |
| **Rust (O2)**         | `bench/rust/src/bin/fannkuch_redux.rs`, safe mutable           | `154.96, 156.02, 159.74, 157.04, 155.25` | 154.96 | **156.02** | 159.74 |      1.00x |      1.01x |        0.81x |        13,888 |                     `4,611,632 B` |   OK   |
| **Rust (O3) _(ref)_** | `bench/rust/src/bin/fannkuch_redux.rs`, safe mutable (ref)     | `155.61, 154.71, 155.63, 155.08, 154.64` | 154.64 | **155.08** | 155.63 |      0.99x |      1.00x |        0.81x |        13,888 |                     `4,611,712 B` |   OK   |
| **OCaml `mut`**       | `bench/ocaml/fannkuch_redux_mut.ml`, idiomatic mutable         | `192.72, 192.43, 192.61, 190.66, 191.79` | 190.66 | **192.43** | 192.72 |      1.23x |      1.24x |        1.00x |        13,888 |                     `1,222,328 B` |   OK   |

## Methodology Notes

- Standard CLBG `fannkuch-redux` permutation flip kernel (`N!` iterations) printing checksum and `Pfannkuchen(N)` max flips.
- Gobln uses immutable `Vec[i32]` updated functionally via `.set(...)` inside `fold`/`foldb` (Perceus FBIP); `perm1` is borrowed in `count_flips` and updated in `next_perm`.
- Rust uses safe mutable `Vec<i32>` with `black_box(N)`; OCaml uses mutable `int array` with `Sys.opaque_identity`.
- **Peak RSS (`os.wait4`):** After `fork()`+`execve()` on Linux, `ru_maxrss` inherits the Python parent high-water mark (`~67,792 KB` in this session); values at or near that floor are upper bounds.
