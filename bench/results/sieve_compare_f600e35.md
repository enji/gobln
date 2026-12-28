# `sieve` (`N = 10_000_000`) Comparison (`f600e35`)

- **Commit:** `f600e35` (`bench/gob/sieve.gob`)
- **Host:** AMD Ryzen 5 5600G with Radeon Graphics (12T), `Linux 7.3.9-arch1-1 x86_64`
- **Toolchains:** `target/release/gob` (`gob 0.1.0`, built at `f600e35`) (verified telemetry-free), `rustc 1.102.0-nightly (8eb778d04 2026-11-12)`, `ocamlopt 5.5.2 (flambda: false)`, `wasmtime 52.0.1 (f2806c6e8 2026-12-22)`
- **Protocol:** 1 unrecorded warm-up → 5 interleaved serial rounds with rotated start order; byte-exact stdout verified on every run (`'664579\n'`).

## Results (`N = 10_000_000`)

| Variant               | Source / Style                                        | Runs (ms)                           |   Min |    Median |   Max | vs Rust O2 | vs Rust O3 | vs OCaml mut | Peak RSS (KB) |                         Artifact | Stdout |
| :-------------------- | :---------------------------------------------------- | :---------------------------------- | ----: | --------: | ----: | ---------: | ---------: | -----------: | ------------: | -------------------------------: | :----: |
| **Gobln Native (O2)** | `bench/gob/sieve.gob`, immutable `Vec` + Perceus FBIP | `69.27, 66.72, 68.09, 67.78, 67.45` | 66.72 | **67.78** | 69.27 |      3.29x |      3.17x |        1.75x |        13,888 |                    `5,762,200 B` |   OK   |
| **Gobln `.cwasm`**    | `bench/gob/sieve.gob`, immutable `Vec` + Perceus FBIP | `94.02, 93.97, 92.88, 92.41, 92.02` | 92.02 | **92.88** | 94.02 |      4.51x |      4.35x |        2.40x |        24,004 | `97,096 B` (`.wasm`: `26,694 B`) |   OK   |
| **Rust (O2)**         | `bench/rust/src/bin/sieve.rs`, safe mutable           | `20.60, 20.04, 20.27, 20.96, 21.74` | 20.04 | **20.60** | 21.74 |      1.00x |      0.96x |        0.53x |        13,888 |                    `4,609,904 B` |   OK   |
| **Rust (O3) _(ref)_** | `bench/rust/src/bin/sieve.rs`, safe mutable (ref)     | `21.96, 21.36, 21.90, 20.23, 20.05` | 20.05 | **21.36** | 21.96 |      1.04x |      1.00x |        0.55x |        13,888 |                    `4,609,904 B` |   OK   |
| **OCaml `mut`**       | `bench/ocaml/sieve_mut.ml`, idiomatic mutable         | `39.83, 38.00, 40.20, 38.01, 38.78` | 38.00 | **38.78** | 40.20 |      1.88x |      1.82x |        1.00x |        13,888 |                    `1,221,240 B` |   OK   |

## Methodology Notes

- Gobln uses immutable `Vec[u8]` (`elem_size = 1`, packed `1 B`/flag) updated functionally via `.set(j, 0u8)` and `step_by(p)` inside `fold`/`foldb` (Perceus FBIP).
- Rust uses safe mutable `Vec<u8>` (`1 B`/flag) with `black_box(N)`; OCaml uses mutable `Bytes.t` (`1 B`/flag) with `Sys.opaque_identity`.
- No persistent-array `ocaml_imm` variant is included because copying a 10M-element array per composite mark would be `O(N^2)`.
- **Peak RSS (`os.wait4`):** After `fork()`+`execve()` on Linux, `ru_maxrss` inherits the Python parent high-water mark (`~157,600 KB` in this session); values at or near that floor are upper bounds.
