# `nqueen` (`N = 13`) Comparison (`798045b`)

- **Commit:** `798045b` (`bench/gob/nqueen.gob`)
- **Host:** AMD Ryzen 5 5600G with Radeon Graphics (12T), `Linux 7.3.11-arch1-2 x86_64`
- **Toolchains:** `target/release/gob` (`gob 0.1.3`, built at `798045b`) (verified telemetry-free), `rustc 1.102.0-nightly (8eb778d04 2026-11-12)`, `ocamlopt 5.5.2 (flambda: false)`, `wasmtime 52.0.1 (f2806c6e8 2026-12-22)`
- **Protocol:** 1 unrecorded warm-up → 5 interleaved serial rounds with rotated start order; byte-exact stdout verified on every run (`'73712\n'`).

## Results (`N = 13`)

| Variant               | Source / Style                                         | Runs (ms)                           |   Min |    Median |   Max | vs Rust O2 | vs Rust O3 | vs OCaml mut | Peak RSS (KB) |                         Artifact | Stdout |
| :-------------------- | :----------------------------------------------------- | :---------------------------------- | ----: | --------: | ----: | ---------: | ---------: | -----------: | ------------: | -------------------------------: | :----: |
| **Gobln Native (O2)** | `bench/gob/nqueen.gob`, immutable `Vec` + Perceus FBIP | `33.61, 33.60, 33.62, 33.52, 33.55` | 33.52 | **33.60** | 33.62 |      1.13x |      1.12x |        1.11x |        13,796 |                    `5,864,976 B` |   OK   |
| **Gobln `.cwasm`**    | `bench/gob/nqueen.gob`, immutable `Vec` + Perceus FBIP | `39.66, 40.01, 39.07, 38.37, 39.50` | 38.37 | **39.50** | 40.01 |      1.33x |      1.32x |        1.31x |        15,280 | `97,408 B` (`.wasm`: `26,266 B`) |   OK   |
| **Rust (O2)**         | `bench/rust/src/bin/nqueen.rs`, safe mutable           | `29.80, 29.31, 29.81, 30.46, 29.60` | 29.31 | **29.80** | 30.46 |      1.00x |      0.99x |        0.99x |        13,796 |                    `4,609,952 B` |   OK   |
| **Rust (O3) _(ref)_** | `bench/rust/src/bin/nqueen.rs`, safe mutable (ref)     | `30.03, 29.45, 29.62, 31.74, 29.95` | 29.45 | **29.95** | 31.74 |      1.01x |      1.00x |        0.99x |        13,796 |                    `4,609,952 B` |   OK   |
| **OCaml `mut`**       | `bench/ocaml/nqueen_mut.ml`, idiomatic mutable         | `31.38, 30.41, 29.90, 30.14, 29.68` | 29.68 | **30.14** | 31.38 |      1.01x |      1.01x |        1.00x |        13,780 |                    `1,217,384 B` |   OK   |

## Methodology Notes

- Pure bitmask backtracking N-Queens kernel (zero heap allocation, no array indexing, no symmetry halving).
- Gobln uses `u64` bitmasks with `~avail + 1u64`, logical `>>`, and bounded `(0..remaining).foldb(...)` (100% total, no `with(Diverge)`).
- Rust uses `u64` bitmasks with `avail.wrapping_neg()` and `black_box(N)`; OCaml uses native `int` with `land`/`lor`/`lnot`/`lsl`/`lsr`, mutable `ref` loop, and `Sys.opaque_identity`.
- **Peak RSS (`os.wait4`):** After `fork()`+`execve()` on Linux, `ru_maxrss` inherits the Python parent high-water mark (`~71,324 KB` in this session); values at or near that floor are upper bounds.
