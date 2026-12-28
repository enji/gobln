# `sieve` (`N = 10_000_000`) Comparison (`957eb6c`)

- **Commit:** `957eb6c` (`bench/gob/sieve.gob`)
- **Host:** AMD Ryzen 5 5600G with Radeon Graphics (12T), `Linux 7.3.9-arch1-1 x86_64`
- **Toolchains:** `target/release/gob` (`gob 0.1.0`, built at `957eb6c`) (verified telemetry-free), `rustc 1.102.0-nightly (8eb778d04 2026-11-12)`, `ocamlopt 5.5.2 (flambda: false)`, `wasmtime 52.0.1 (f2806c6e8 2026-12-22)`
- **Protocol:** 1 unrecorded warm-up → 5 interleaved serial rounds with rotated start order; byte-exact stdout verified on every run (`'664579\n'`).

## Results (`N = 10_000_000`)

| Variant               | Source / Style                                        | Runs (ms)                           |   Min |    Median |   Max | vs Rust O2 | vs Rust O3 | vs OCaml mut | Peak RSS (KB) |                         Artifact | Stdout |
| :-------------------- | :---------------------------------------------------- | :---------------------------------- | ----: | --------: | ----: | ---------: | ---------: | -----------: | ------------: | -------------------------------: | :----: |
| **Gobln Native (O2)** | `bench/gob/sieve.gob`, immutable `Vec` + Perceus FBIP | `14.61, 16.87, 18.02, 14.95, 18.93` | 14.61 | **16.87** | 18.93 |      0.91x |      0.95x |        0.45x |        13,760 |                    `5,762,272 B` |   OK   |
| **Gobln `.cwasm`**    | `bench/gob/sieve.gob`, immutable `Vec` + Perceus FBIP | `31.16, 26.98, 27.97, 28.10, 29.53` | 26.98 | **28.10** | 31.16 |      1.51x |      1.58x |        0.75x |        24,864 | `97,160 B` (`.wasm`: `27,008 B`) |   OK   |
| **Rust (O2)**         | `bench/rust/src/bin/sieve.rs`, safe mutable           | `18.46, 17.86, 18.55, 21.30, 20.02` | 17.86 | **18.55** | 21.30 |      1.00x |      1.04x |        0.50x |        13,760 |                    `4,609,904 B` |   OK   |
| **Rust (O3) _(ref)_** | `bench/rust/src/bin/sieve.rs`, safe mutable (ref)     | `16.62, 18.38, 16.16, 22.28, 17.76` | 16.16 | **17.76** | 22.28 |      0.96x |      1.00x |        0.47x |        13,760 |                    `4,609,904 B` |   OK   |
| **OCaml `mut`**       | `bench/ocaml/sieve_mut.ml`, idiomatic mutable         | `36.48, 37.04, 37.40, 40.16, 41.91` | 36.48 | **37.40** | 41.91 |      2.02x |      2.11x |        1.00x |        14,988 |                    `1,221,240 B` |   OK   |

## Methodology Notes

- Gobln uses immutable `Vec[u8]` (packed `elem_size = 1`, `1 B`/flag) updated functionally via `.set(j, 0u8)` and `step_by(p)` inside `fold`/`foldb` (Perceus FBIP).
- Rust uses safe mutable `Vec<u8>` (`1 B`/flag) with `black_box(N)`; OCaml uses mutable `Bytes.t` (`1 B`/flag) with `Sys.opaque_identity`.
- No persistent-array `ocaml_imm` variant is included because copying a 10M-element array per composite mark would be `O(N^2)`.
- **Peak RSS (`os.wait4`):** After `fork()`+`execve()` on Linux, `ru_maxrss` inherits the Python parent high-water mark (`~155,100 KB` in this session); values at or near that floor are upper bounds.
