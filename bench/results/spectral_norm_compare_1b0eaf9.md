# `spectral_norm` (`N = 2000`) Comparison (`1b0eaf9`)

- **Commit:** `1b0eaf9` (`bench/gob/spectral_norm.gob`)
- **Host:** AMD Ryzen 5 5600G with Radeon Graphics (12T), `Linux 7.3.9-arch1-1 x86_64`
- **Toolchains:** `target/release/gob` (`gob 0.1.0`, built at `1b0eaf9`) (verified telemetry-free), `rustc 1.102.0-nightly (8eb778d04 2026-11-12)`, `ocamlopt 5.5.2 (flambda: false)`, `wasmtime 52.0.1 (f2806c6e8 2026-12-22)`
- **Protocol:** 1 unrecorded warm-up → 5 interleaved serial rounds with rotated start order; byte-exact stdout verified on every run (`'1.274224152\n'`).

## Results (`N = 2000`)

| Variant               | Source / Style                                                | Runs (ms)                                |    Min |     Median |    Max | vs Rust O2 | vs Rust O3 | vs OCaml mut | Peak RSS (KB) |                         Artifact | Stdout |
| :-------------------- | :------------------------------------------------------------ | :--------------------------------------- | -----: | ---------: | -----: | ---------: | ---------: | -----------: | ------------: | -------------------------------: | :----: |
| **Gobln Native (O2)** | `bench/gob/spectral_norm.gob`, immutable `Vec` + Perceus FBIP | `231.21, 231.58, 236.98, 234.24, 230.81` | 230.81 | **231.58** | 236.98 |      1.35x |      1.36x |        0.49x |        13,896 |                    `5,769,904 B` |   OK   |
| **Gobln `.cwasm`**    | `bench/gob/spectral_norm.gob`, immutable `Vec` + Perceus FBIP | `363.44, 363.41, 359.60, 360.98, 364.25` | 359.60 | **363.41** | 364.25 |      2.12x |      2.13x |        0.77x |        15,156 | `97,304 B` (`.wasm`: `29,218 B`) |   OK   |
| **Rust (O2)**         | `bench/rust/src/bin/spectral_norm.rs`, safe mutable           | `172.49, 170.85, 171.24, 170.62, 172.87` | 170.62 | **171.24** | 172.87 |      1.00x |      1.00x |        0.36x |        13,896 |                    `4,637,592 B` |   OK   |
| **Rust (O3) _(ref)_** | `bench/rust/src/bin/spectral_norm.rs`, safe mutable (ref)     | `169.52, 169.32, 171.19, 172.37, 170.76` | 169.32 | **170.76** | 172.37 |      1.00x |      1.00x |        0.36x |        13,896 |                    `4,637,760 B` |   OK   |
| **OCaml `mut`**       | `bench/ocaml/spectral_norm_mut.ml`, idiomatic mutable         | `472.81, 469.22, 470.25, 471.09, 471.88` | 469.22 | **471.09** | 472.81 |      2.75x |      2.76x |        1.00x |        13,896 |                    `1,223,152 B` |   OK   |

## Methodology Notes

- Standard CLBG `spectral-norm` kernel (`10` pairs of `AtA` multiplies) printing 9 fractional digits (`float::format_fixed` / `{:.9}` / `%.9f`).
- Gobln uses immutable `Vec[f64]` updated via `.set(i, s)` inside `fold` (Perceus FBIP) and `const N: usize = 2000`.
- Rust uses safe mutable `Vec<f64>` with `black_box(N)`; OCaml uses mutable `float array` with `Sys.opaque_identity`.
- **Peak RSS (`os.wait4`):** After `fork()`+`execve()` on Linux, `ru_maxrss` inherits the Python parent high-water mark (`~157,244 KB` in this session); values at or near that floor are upper bounds.
