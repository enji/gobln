# `sieve` (`N = 10_000_000`) Comparison (`5e470a5`)

- **Commit:** `5e470a5` (`bench/gob/sieve.gob`)
- **Host:** AMD Ryzen 5 5600G with Radeon Graphics (12T), `Linux 7.3.9-arch1-1 x86_64`
- **Toolchains:** `target/release/gob` (`gob 0.1.0`, built at `5e470a5`) (verified telemetry-free), `rustc 1.102.0-nightly (8eb778d04 2026-11-12)`, `ocamlopt 5.5.2 (flambda: false)`, `wasmtime 52.0.1 (f2806c6e8 2026-12-22)`
- **Protocol:** 1 unrecorded warm-up → 5 interleaved serial rounds with rotated start order; byte-exact stdout verified on every run (`'664579\n'`).

## Results (`N = 10_000_000`)

| Variant               | Source / Style                                        | Runs (ms)                                |    Min |     Median |    Max | vs Rust O2 | vs Rust O3 | vs OCaml mut | Peak RSS (KB) |                         Artifact | Stdout |
| :-------------------- | :---------------------------------------------------- | :--------------------------------------- | -----: | ---------: | -----: | ---------: | ---------: | -----------: | ------------: | -------------------------------: | :----: |
| **Gobln Native (O2)** | `bench/gob/sieve.gob`, immutable `Vec` + Perceus FBIP | `127.48, 128.83, 130.40, 127.49, 129.22` | 127.48 | **128.83** | 130.40 |      7.51x |      7.42x |        3.58x |        41,528 |                    `5,769,800 B` |   OK   |
| **Gobln `.cwasm`**    | `bench/gob/sieve.gob`, immutable `Vec` + Perceus FBIP | `245.92, 244.47, 244.70, 241.45, 243.92` | 241.45 | **244.47** | 245.92 |     14.25x |     14.08x |        6.80x |        54,020 | `97,096 B` (`.wasm`: `26,567 B`) |   OK   |
| **Rust (O2)**         | `bench/rust/src/bin/sieve.rs`, safe mutable           | `17.15, 19.12, 16.41, 16.15, 18.61`      |  16.15 |  **17.15** |  19.12 |      1.00x |      0.99x |        0.48x |        13,796 |                    `4,609,904 B` |   OK   |
| **Rust (O3) _(ref)_** | `bench/rust/src/bin/sieve.rs`, safe mutable (ref)     | `17.36, 19.14, 16.98, 18.46, 15.77`      |  15.77 |  **17.36** |  19.14 |      1.01x |      1.00x |        0.48x |        13,796 |                    `4,609,904 B` |   OK   |
| **OCaml `mut`**       | `bench/ocaml/sieve_mut.ml`, idiomatic mutable         | `35.97, 36.40, 37.04, 34.67, 35.84`      |  34.67 |  **35.97** |  37.04 |      2.10x |      2.07x |        1.00x |        15,084 |                    `1,221,240 B` |   OK   |

## Methodology Notes

- Gobln uses immutable `Vec[u8]` (`elem_size = 4`, `u32` slots) updated functionally via `.set(j, 0u8)` and `step_by(p)` inside `fold`/`foldb` (Perceus FBIP).
- Rust uses safe mutable `Vec<u8>` (`1 B`/flag) with `black_box(N)`; OCaml uses mutable `Bytes.t` (`1 B`/flag) with `Sys.opaque_identity`.
- No persistent-array `ocaml_imm` variant is included because copying a 10M-element array per composite mark would be `O(N^2)`.
- **Peak RSS (`os.wait4`):** After `fork()`+`execve()` on Linux, `ru_maxrss` inherits the Python parent high-water mark (`~156,456 KB` in this session); values at or near that floor are upper bounds.
