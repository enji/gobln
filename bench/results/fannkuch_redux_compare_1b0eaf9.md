# `fannkuch_redux` (`N = 10`) Comparison (`1b0eaf9`)

- **Commit:** `1b0eaf9` (`bench/gob/fannkuch_redux.gob`)
- **Host:** AMD Ryzen 5 5600G with Radeon Graphics (12T), `Linux 7.3.9-arch1-1 x86_64`
- **Toolchains:** `target/release/gob` (`gob 0.1.0`, built at `1b0eaf9`) (verified telemetry-free), `rustc 1.102.0-nightly (8eb778d04 2026-11-12)`, `ocamlopt 5.5.2 (flambda: false)`, `wasmtime 52.0.1 (f2806c6e8 2026-12-22)`
- **Protocol:** 1 unrecorded warm-up → 5 interleaved serial rounds with rotated start order; byte-exact stdout verified on every run (`'73196\nPfannkuchen(10) = 38\n'`).

## Results (`N = 10`)

| Variant               | Source / Style                                                 | Runs (ms)                                     |     Min |      Median |     Max | vs Rust O2 | vs Rust O3 | vs OCaml mut | Peak RSS (KB) |                          Artifact | Stdout |
| :-------------------- | :------------------------------------------------------------- | :-------------------------------------------- | ------: | ----------: | ------: | ---------: | ---------: | -----------: | ------------: | --------------------------------: | :----: |
| **Gobln Native (O2)** | `bench/gob/fannkuch_redux.gob`, immutable `Vec` + Perceus FBIP | `349.28, 351.67, 347.08, 498.82, 348.63`      |  347.08 |  **349.28** |  498.82 |      2.24x |      2.25x |        1.84x |        13,896 |                     `5,769,896 B` |   OK   |
| **Gobln `.cwasm`**    | `bench/gob/fannkuch_redux.gob`, immutable `Vec` + Perceus FBIP | `1338.72, 1337.85, 1337.98, 1437.70, 1326.85` | 1326.85 | **1337.98** | 1437.70 |      8.58x |      8.63x |        7.05x |        15,632 | `101,728 B` (`.wasm`: `30,706 B`) |   OK   |
| **Rust (O2)**         | `bench/rust/src/bin/fannkuch_redux.rs`, safe mutable           | `156.28, 155.88, 154.68, 154.63, 157.46`      |  154.63 |  **155.88** |  157.46 |      1.00x |      1.01x |        0.82x |        13,896 |                     `4,611,632 B` |   OK   |
| **Rust (O3) _(ref)_** | `bench/rust/src/bin/fannkuch_redux.rs`, safe mutable (ref)     | `153.65, 154.68, 156.25, 155.98, 155.05`      |  153.65 |  **155.05** |  156.25 |      0.99x |      1.00x |        0.82x |        13,896 |                     `4,611,712 B` |   OK   |
| **OCaml `mut`**       | `bench/ocaml/fannkuch_redux_mut.ml`, idiomatic mutable         | `189.80, 189.82, 189.86, 218.83, 189.22`      |  189.22 |  **189.82** |  218.83 |      1.22x |      1.22x |        1.00x |        13,896 |                     `1,222,328 B` |   OK   |

## Methodology Notes

- Standard CLBG `fannkuch-redux` permutation flip kernel (`N!` iterations) printing checksum and `Pfannkuchen(N)` max flips.
- Gobln uses immutable `Vec[i32]` updated functionally via `.set(...)` inside `fold`/`foldb` (Perceus FBIP); `perm1` is borrowed in `count_flips` and updated in `next_perm`.
- Rust uses safe mutable `Vec<i32>` with `black_box(N)`; OCaml uses mutable `int array` with `Sys.opaque_identity`.
- **Peak RSS (`os.wait4`):** After `fork()`+`execve()` on Linux, `ru_maxrss` inherits the Python parent high-water mark (`~157,244 KB` in this session); values at or near that floor are upper bounds.
