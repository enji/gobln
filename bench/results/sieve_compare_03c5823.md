# `sieve` (`N = 10_000_000`) Comparison (`03c5823`)

- **Commit:** `03c5823` (`bench/gob/sieve.gob`)
- **Host:** AMD Ryzen 5 5600G with Radeon Graphics (12T), `Linux 7.3.9-arch1-1 x86_64`
- **Toolchains:** `target/release/gob` (`gob 0.1.0`, built at `03c5823`) (verified telemetry-free), `rustc 1.102.0-nightly (8eb778d04 2026-11-12)`, `ocamlopt 5.5.2 (flambda: false)`, `wasmtime 52.0.1 (f2806c6e8 2026-12-22)`
- **Protocol:** 1 unrecorded warm-up → 5 interleaved serial rounds with rotated start order; byte-exact stdout verified on every run (`'664579\n'`).

## Results (`N = 10_000_000`)

| Variant               | Source / Style                                        | Runs (ms)                           |   Min |    Median |   Max | vs Rust O2 | vs Rust O3 | vs OCaml mut | Peak RSS (KB) |                         Artifact | Stdout |
| :-------------------- | :---------------------------------------------------- | :---------------------------------- | ----: | --------: | ----: | ---------: | ---------: | -----------: | ------------: | -------------------------------: | :----: |
| **Gobln Native (O2)** | `bench/gob/sieve.gob`, immutable `Vec` + Perceus FBIP | `58.49, 53.79, 55.84, 54.34, 55.37` | 53.79 | **55.37** | 58.49 |      2.86x |      2.75x |        1.46x |        13,784 |                    `5,762,200 B` |   OK   |
| **Gobln `.cwasm`**    | `bench/gob/sieve.gob`, immutable `Vec` + Perceus FBIP | `75.26, 77.32, 75.22, 76.23, 76.02` | 75.22 | **76.02** | 77.32 |      3.92x |      3.77x |        2.01x |        24,392 | `97,096 B` (`.wasm`: `27,056 B`) |   OK   |
| **Rust (O2)**         | `bench/rust/src/bin/sieve.rs`, safe mutable           | `15.91, 16.71, 19.55, 21.09, 19.37` | 15.91 | **19.37** | 21.09 |      1.00x |      0.96x |        0.51x |        13,784 |                    `4,609,904 B` |   OK   |
| **Rust (O3) _(ref)_** | `bench/rust/src/bin/sieve.rs`, safe mutable (ref)     | `21.42, 15.55, 20.16, 20.53, 20.11` | 15.55 | **20.16** | 21.42 |      1.04x |      1.00x |        0.53x |        13,760 |                    `4,609,904 B` |   OK   |
| **OCaml `mut`**       | `bench/ocaml/sieve_mut.ml`, idiomatic mutable         | `41.82, 37.11, 37.81, 36.43, 38.56` | 36.43 | **37.81** | 41.82 |      1.95x |      1.88x |        1.00x |        15,200 |                    `1,221,240 B` |   OK   |

## Methodology Notes

- Gobln uses immutable `Vec[u8]` (`elem_size = 1`, packed `1 B`/flag) updated functionally via `.set(j, 0u8)` and `step_by(p)` inside `fold`/`foldb` (Perceus FBIP).
- Rust uses safe mutable `Vec<u8>` (`1 B`/flag) with `black_box(N)`; OCaml uses mutable `Bytes.t` (`1 B`/flag) with `Sys.opaque_identity`.
- No persistent-array `ocaml_imm` variant is included because copying a 10M-element array per composite mark would be `O(N^2)`.
- **Peak RSS (`os.wait4`):** After `fork()`+`execve()` on Linux, `ru_maxrss` inherits the Python parent high-water mark (`~67,852 KB` in this session); values at or near that floor are upper bounds.
