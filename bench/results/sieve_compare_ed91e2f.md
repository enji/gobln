# `sieve` (`N = 10_000_000`) Comparison (`ed91e2f`)

- **Commit:** `ed91e2f` (`bench/gob/sieve.gob`)
- **Host:** AMD Ryzen 5 5600G with Radeon Graphics (12T), `Linux 7.3.9-arch1-1 x86_64`
- **Toolchains:** `target/release/gob` (`gob 0.1.0`, built at `ed91e2f`) (verified telemetry-free), `rustc 1.102.0-nightly (8eb778d04 2026-11-12)`, `ocamlopt 5.5.2 (flambda: false)`, `wasmtime 52.0.1 (f2806c6e8 2026-12-22)`
- **Protocol:** 1 unrecorded warm-up → 5 interleaved serial rounds with rotated start order; byte-exact stdout verified on every run (`'664579\n'`).

## Results (`N = 10_000_000`)

| Variant               | Source / Style                                        | Runs (ms)                                |    Min |     Median |    Max | vs Rust O2 | vs Rust O3 | vs OCaml mut | Peak RSS (KB) |                         Artifact | Stdout |
| :-------------------- | :---------------------------------------------------- | :--------------------------------------- | -----: | ---------: | -----: | ---------: | ---------: | -----------: | ------------: | -------------------------------: | :----: |
| **Gobln Native (O2)** | `bench/gob/sieve.gob`, immutable `Vec` + Perceus FBIP | `134.20, 133.85, 133.30, 135.03, 133.92` | 133.30 | **133.92** | 135.03 |      6.91x |      6.94x |        3.53x |        41,644 |                    `5,765,704 B` |   OK   |
| **Gobln `.cwasm`**    | `bench/gob/sieve.gob`, immutable `Vec` + Perceus FBIP | `159.06, 160.93, 161.00, 158.80, 158.81` | 158.80 | **159.06** | 161.00 |      8.20x |      8.24x |        4.19x |        53,604 | `97,096 B` (`.wasm`: `26,657 B`) |   OK   |
| **Rust (O2)**         | `bench/rust/src/bin/sieve.rs`, safe mutable           | `21.05, 19.07, 21.64, 19.39, 19.18`      |  19.07 |  **19.39** |  21.64 |      1.00x |      1.00x |        0.51x |        13,788 |                    `4,609,904 B` |   OK   |
| **Rust (O3) _(ref)_** | `bench/rust/src/bin/sieve.rs`, safe mutable (ref)     | `21.71, 18.49, 19.54, 19.30, 18.79`      |  18.49 |  **19.30** |  21.71 |      1.00x |      1.00x |        0.51x |        13,828 |                    `4,609,904 B` |   OK   |
| **OCaml `mut`**       | `bench/ocaml/sieve_mut.ml`, idiomatic mutable         | `37.93, 40.89, 40.06, 36.95, 37.12`      |  36.95 |  **37.93** |  40.89 |      1.96x |      1.97x |        1.00x |        15,140 |                    `1,221,240 B` |   OK   |

## Methodology Notes

- Gobln uses immutable `Vec[u8]` (`elem_size = 4`, `u32` slots) updated functionally via `.set(j, 0u8)` and `step_by(p)` inside `fold`/`foldb` (Perceus FBIP).
- Rust uses safe mutable `Vec<u8>` (`1 B`/flag) with `black_box(N)`; OCaml uses mutable `Bytes.t` (`1 B`/flag) with `Sys.opaque_identity`.
- No persistent-array `ocaml_imm` variant is included because copying a 10M-element array per composite mark would be `O(N^2)`.
- **Peak RSS (`os.wait4`):** After `fork()`+`execve()` on Linux, `ru_maxrss` inherits the Python parent high-water mark (`~157,128 KB` in this session); values at or near that floor are upper bounds.
