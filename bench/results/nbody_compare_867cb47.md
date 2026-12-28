# `nbody` (`N=50_000_000`) Comparison & OCaml Gap Decomposition (`867cb47`)

- **Commit:** `867cb47` (`bench/gob/nbody.gob`)
- **Host:** AMD Ryzen 5 5600G (6C/12T), `Linux 7.3.9-arch1-1 x86_64`
- **Toolchains:** `gob` release (`867cb47`, telemetry-free `target/release/libgobln_runtime.a`), `rustc 1.102.0-nightly (8eb778d04 2026-11-12)`, `ocamlopt 5.5.2` (`flambda: false`), `wasmtime 52.0.1`
- **Protocol:** `N=1000` smoke gate (`b'-0.169075164\n-0.169087605\n'`) → 1 unrecorded warm-up → 5 interleaved serial rounds with rotated start order; every run verified byte-exact `b'-0.169075164\n-0.169059907\n'`.

## Full Comparison Table (`N=50_000_000`)

| Variant                   | Flags / Style                                     | Runs (ms)                                          |               Min |                                             Median |      Max |   vs Rust O2 | vs Rust O3 | vs Gobln Native |                         Artifact | Stdout |
| :------------------------ | :------------------------------------------------ | :------------------------------------------------- | ----------------: | -------------------------------------------------: | -------: | -----------: | ---------: | --------------: | -------------------------------: | :----: |
| **Gobln Native (O2)**     | `OptLevel::O2`, imm `Vec[Body]` + FBIP            | `2604.23, 2565.77, 2553.90, 2554.43, 2552.92`      |           2552.92 |                                        **2554.43** |  2604.23 |    **0.97x** |  **1.24x** |           1.00x |                    `5,746,320 B` |   OK   |
| **Gobln `.cwasm`**        | WASI + `wasmtime compile`, imm `Vec[Body]` + FBIP | `3218.61, 3202.25, 3192.24, 3222.51, 3193.83`      |           3192.24 |                                        **3202.25** |  3222.51 |    **1.21x** |  **1.56x** |           1.25x | `95,776 B` (`.wasm`: `29,417 B`) |   OK   |
| **Rust (O2)**             | `-C opt-level=2`, `&mut [Body]`                   | `2642.90, 2634.29, 2648.98, 2637.84, 2631.61`      |           2631.61 |                                        **2637.84** |  2648.98 |        1.00x |      1.28x |           1.03x |                    `4,640,520 B` |   OK   |
| **Rust (O3)** _(ref)_     | `-C opt-level=3`, `&mut [Body]`                   | `2057.89, 2049.02, 2058.67, 2058.47, 2057.12`      |           2049.02 |                                        **2057.89** |  2058.67 |        0.78x |      1.00x |           0.81x |                    `4,643,368 B` |   OK   |
| **OCaml `mut`**           | `ocamlopt -O2`, `mutable` fields                  | `2746.95, 2745.14, 2735.57, 2734.49, 2730.74`      |           2730.74 |                                        **2735.57** |  2746.95 |        1.04x |      1.33x |           1.07x |                    `1,226,416 B` |   OK   |
| **OCaml `hybrid`**        | `bench/ocaml/nbody.ml`, imm rec + mut array       | `7038.40, 7110.46, 7075.33, 7006.89, 6999.76`      |           6999.76 |                                        **7038.40** |  7110.46 |        2.67x |  **3.42x** |           2.76x |                    `1,225,584 B` |   OK   |
| **OCaml `imm_lit`**       | imm rec + explicit `[                             | ...                                                | ]` copy, tail-rec | `16037.63, 16083.45, 16150.56, 16206.43, 16011.48` | 16011.48 | **16083.45** |   16206.43 |           6.10x |                        **7.82x** | 6.30x  | `1,233,712 B` | OK |
| **OCaml `imm_init_loop`** | imm rec + `Array.init`, tail-rec                  | `39481.23, 40399.90, 40519.27, 39833.26, 39265.76` |          39265.76 |                                       **39833.26** | 40519.27 |       15.10x | **19.36x** |          15.59x |                    `1,229,504 B` |   OK   |
| **OCaml `imm_orig`**      | imm rec + `Array.init` + `fold_range`             | `44501.99, 44884.43, 45212.33, 45456.58, 45052.26` |          44501.99 |                                       **45052.26** | 45456.58 |       17.08x | **21.89x** |          17.64x |                    `1,228,344 B` |   OK   |

## OCaml `Gc.quick_stat ()` Diagnostics (`N=5_000_000`, separate non-timed pass)

| Variant                                        | `minor_words` | Words / Step | `promoted_words` | `major_words` | Minor Col | Major Col | Compactions |
| :--------------------------------------------- | ------------: | -----------: | ---------------: | ------------: | --------: | --------: | ----------: |
| `ocaml_mut`                                    |             0 |     **0.00** |                0 |             0 |         0 |         0 |           0 |
| `ocaml_hybrid` (`bench/ocaml/nbody.ml`)        |   999,817,210 |   **199.96** |          165,078 |       165,144 |     3,815 |         2 |           0 |
| `ocaml_imm_lit` (no `Array.init`, tail-rec)    | 1,839,951,352 |   **367.99** |          410,308 |       410,308 |     7,022 |         6 |           0 |
| `ocaml_imm_init_loop` (`Array.init`, tail-rec) | 2,589,946,747 |   **517.99** |          711,949 |       711,929 |     9,885 |        10 |           0 |
| `ocaml_imm_orig` (`Array.init` + `fold_range`) | 2,704,882,227 |   **540.98** |          642,261 |       642,247 |    10,323 |         9 |           0 |

## Why `~3.45x` Became `~21.89x` (vs `Rust O3` = `2057.89 ms`)

| Step                                     |        Median Delta |           Ratio Delta vs Rust O3 | Minor Words/Step Delta | Root Cause                                                                                                                              |
| :--------------------------------------- | ------------------: | -------------------------------: | ---------------------: | :-------------------------------------------------------------------------------------------------------------------------------------- |
| `ocaml_mut` → `ocaml_hybrid`             |      `+4,302.83 ms` |       `+2.09x` (`1.33x → 3.42x`) |              `+199.96` | 25 immutable 7-float records/step (8 words each) + array write barrier (`bench/ocaml/nbody.ml`; reproduces earlier `3.45x` result)      |
| `ocaml_hybrid` → `ocaml_imm_lit`         |      `+9,045.05 ms` |       `+4.40x` (`3.42x → 7.82x`) |              `+168.03` | 25 functional 5-element array literal copies/step (pure CoW without FBIP reuse)                                                         |
| `ocaml_imm_lit` → `ocaml_imm_init_loop`  | **`+23,749.81 ms`** | **`+11.54x`** (`7.82x → 19.36x`) |          **`+150.00`** | `camlStdlib__Array.init` allocates 25 closures/step (6 words each) + 125 indirect calls/step (**62.5%** of the `hybrid → imm_orig` gap) |
| `ocaml_imm_init_loop` → `ocaml_imm_orig` |      `+5,219.00 ms` |     `+2.54x` (`19.36x → 21.89x`) |               `+22.99` | Nested higher-order `fold_range` closures (not eliminated with `flambda: false`)                                                        |

## Methodology Caveats

- **`ocamlopt 5.5.2` has `flambda: false`**, so `-O2` does not perform aggressive closure elimination across `Array.init` / `fold_range`.
- **`DT` handling:** Gobln uses `const DT: f64 = 0.01`, Rust uses `black_box(DT)`, and all OCaml variants use `Sys.opaque_identity dt_default`.
- **`OptLevel`:** Gobln Native defaults to `OptLevel::O2` (beats Rust `O2` at `0.97x` and OCaml `mut` at `1.07x`); `Rust O3` is a reference row matching `cargo build --release`.
- **Peak RSS (`os.wait4`):** After `fork()`+`execve()` on Linux, `ru_maxrss` inherits the Python parent's ~9.7 MB high-water mark (`9,732–9,748 KB` for all native binaries); only `gob_cwasm` (`15,200 KB`, including `wasmtime`) strictly exceeded it.
