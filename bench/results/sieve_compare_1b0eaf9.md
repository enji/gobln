# `sieve` (`N = 10_000_000`) Comparison (`1b0eaf9`)

- **Commit:** `1b0eaf9` (`bench/gob/sieve.gob`)
- **Host:** AMD Ryzen 5 5600G with Radeon Graphics (12T), `Linux 7.3.9-arch1-1 x86_64`
- **Toolchains:** `target/release/gob` (`gob 0.1.0`, built at `1b0eaf9`) (verified telemetry-free), `rustc 1.102.0-nightly (8eb778d04 2026-11-12)`, `ocamlopt 5.5.2 (flambda: false)`, `wasmtime 52.0.1 (f2806c6e8 2026-12-22)`
- **Protocol:** 1 unrecorded warm-up → 5 interleaved serial rounds with rotated start order; byte-exact stdout verified on every run (`'664579\n'`).

## Results (`N = 10_000_000`)

| Variant               | Source / Style                                        | Runs (ms)                                     |     Min |      Median |     Max | vs Rust O2 | vs Rust O3 | vs OCaml mut | Peak RSS (KB) |                         Artifact | Stdout |
| :-------------------- | :---------------------------------------------------- | :-------------------------------------------- | ------: | ----------: | ------: | ---------: | ---------: | -----------: | ------------: | -------------------------------: | :----: |
| **Gobln Native (O2)** | `bench/gob/sieve.gob`, immutable `Vec` + Perceus FBIP | `1587.44, 1552.53, 1543.03, 1591.10, 1553.65` | 1543.03 | **1553.65** | 1591.10 |     88.58x |     89.34x |       43.37x |        41,480 |                    `5,769,800 B` |   OK   |
| **Gobln `.cwasm`**    | `bench/gob/sieve.gob`, immutable `Vec` + Perceus FBIP | `2436.35, 2378.12, 2374.74, 2408.13, 2388.80` | 2374.74 | **2388.80** | 2436.35 |    136.19x |    137.37x |       66.69x |        54,412 | `97,096 B` (`.wasm`: `26,701 B`) |   OK   |
| **Rust (O2)**         | `bench/rust/src/bin/sieve.rs`, safe mutable           | `17.39, 19.73, 16.51, 17.54, 18.72`           |   16.51 |   **17.54** |   19.73 |      1.00x |      1.01x |        0.49x |        13,888 |                    `4,609,904 B` |   OK   |
| **Rust (O3) _(ref)_** | `bench/rust/src/bin/sieve.rs`, safe mutable (ref)     | `17.39, 20.08, 16.10, 16.91, 18.42`           |   16.10 |   **17.39** |   20.08 |      0.99x |      1.00x |        0.49x |        13,888 |                    `4,609,904 B` |   OK   |
| **OCaml `mut`**       | `bench/ocaml/sieve_mut.ml`, idiomatic mutable         | `34.38, 36.98, 34.96, 38.94, 35.82`           |   34.38 |   **35.82** |   38.94 |      2.04x |      2.06x |        1.00x |        15,052 |                    `1,221,240 B` |   OK   |

## Methodology Notes

- Gobln uses immutable `Vec[u8]` (`elem_size = 4`, `u32` slots) updated functionally via `.set(j, 0u8)` and `step_by(p)` inside `fold`/`foldb` (Perceus FBIP).
- Rust uses safe mutable `Vec<u8>` (`1 B`/flag) with `black_box(N)`; OCaml uses mutable `Bytes.t` (`1 B`/flag) with `Sys.opaque_identity`.
- No persistent-array `ocaml_imm` variant is included because copying a 10M-element array per composite mark would be `O(N^2)`.
- **IR finding (explains 88.6x gap vs Rust O2):** Zero CoW clones or hot-loop RC ops occur (FBIP keeps `rc == 1` in-place), but Gobln's fused `step_by(p)` lowers `((p * p)..=limit).step_by(p)` as a stride-`1` loop with a countdown counter instead of striding by `+p` (~4.4B iterations instead of ~22M marks). In addition, `Vec[u8]` stores 4 B/slot (`~40 MB`) vs Rust/OCaml's `1 B`/flag (`~10 MB`).
- **Peak RSS (`os.wait4`):** After `fork()`+`execve()` on Linux, `ru_maxrss` inherits the Python parent high-water mark (`~157,244 KB` in this session); values at or near that floor are upper bounds.
