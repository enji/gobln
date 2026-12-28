# `fannkuch_redux` (`N = 10`) Comparison (`ed91e2f`)

- **Commit:** `ed91e2f` (`bench/gob/fannkuch_redux.gob`)
- **Host:** AMD Ryzen 5 5600G with Radeon Graphics (12T), `Linux 7.3.9-arch1-1 x86_64`
- **Toolchains:** `target/release/gob` (`gob 0.1.0`, built at `ed91e2f`) (verified telemetry-free), `rustc 1.102.0-nightly (8eb778d04 2026-11-12)`, `ocamlopt 5.5.2 (flambda: false)`, `wasmtime 52.0.1 (f2806c6e8 2026-12-22)`
- **Protocol:** 1 unrecorded warm-up → 5 interleaved serial rounds with rotated start order; byte-exact stdout verified on every run (`'73196\nPfannkuchen(10) = 38\n'`).

## Results (`N = 10`)

| Variant               | Source / Style                                                 | Runs (ms)                                |    Min |     Median |    Max | vs Rust O2 | vs Rust O3 | vs OCaml mut | Peak RSS (KB) |                          Artifact | Stdout |
| :-------------------- | :------------------------------------------------------------- | :--------------------------------------- | -----: | ---------: | -----: | ---------: | ---------: | -----------: | ------------: | --------------------------------: | :----: |
| **Gobln Native (O2)** | `bench/gob/fannkuch_redux.gob`, immutable `Vec` + Perceus FBIP | `255.71, 254.24, 253.61, 252.51, 253.58` | 252.51 | **253.61** | 255.71 |      1.63x |      1.62x |        1.33x |        13,800 |                     `5,769,896 B` |   OK   |
| **Gobln `.cwasm`**    | `bench/gob/fannkuch_redux.gob`, immutable `Vec` + Perceus FBIP | `459.90, 463.34, 454.74, 450.08, 452.01` | 450.08 | **454.74** | 463.34 |      2.93x |      2.90x |        2.38x |        14,480 | `105,824 B` (`.wasm`: `30,949 B`) |   OK   |
| **Rust (O2)**         | `bench/rust/src/bin/fannkuch_redux.rs`, safe mutable           | `158.05, 155.77, 155.32, 155.34, 155.45` | 155.32 | **155.45** | 158.05 |      1.00x |      0.99x |        0.81x |        13,800 |                     `4,611,632 B` |   OK   |
| **Rust (O3) _(ref)_** | `bench/rust/src/bin/fannkuch_redux.rs`, safe mutable (ref)     | `155.16, 156.91, 156.54, 156.50, 157.78` | 155.16 | **156.54** | 157.78 |      1.01x |      1.00x |        0.82x |        13,800 |                     `4,611,712 B` |   OK   |
| **OCaml `mut`**       | `bench/ocaml/fannkuch_redux_mut.ml`, idiomatic mutable         | `192.57, 190.00, 198.20, 191.00, 190.13` | 190.00 | **191.00** | 198.20 |      1.23x |      1.22x |        1.00x |        13,784 |                     `1,222,328 B` |   OK   |

## Methodology Notes

- Standard CLBG `fannkuch-redux` permutation flip kernel (`N!` iterations) printing checksum and `Pfannkuchen(N)` max flips.
- Gobln uses immutable `Vec[i32]` updated functionally via `.set(...)` inside `fold`/`foldb` (Perceus FBIP); `perm1` is borrowed in `count_flips` and updated in `next_perm`.
- Rust uses safe mutable `Vec<i32>` with `black_box(N)`; OCaml uses mutable `int array` with `Sys.opaque_identity`.
- **Peak RSS (`os.wait4`):** After `fork()`+`execve()` on Linux, `ru_maxrss` inherits the Python parent high-water mark (`~157,128 KB` in this session); values at or near that floor are upper bounds.
