# P1 Cross-Language Benchmark Results (2026-12-23)

Extends baseline `1e1c7d2` (`bench/results/p1_baseline_20261223.json`, Gobln commit `fd76242`) with **Koka**, **OCaml**, and **GHC (Haskell)**.

## Environment & Compiler Flags

| Component | Version / Detail |
| :--- | :--- |
| **CPU** | `AMD Ryzen 5 5600G with Radeon Graphics` (12 threads) |
| **OS** | `Linux 7.3.9-arch1-1 x86_64` |
| **Host vs `1e1c7d2`** | `MATCH` |
| **Koka** | `Koka 3.2.9, 05:27:08 Sep 18 2026 (ghc release version)` (`koka -O2 -i<staged> --builddir=<dir> -o <out> <src> (uses gcc release backend; `_` filenames staged with `-` for Koka module rule)`) |
| **OCaml** | `ocamlopt 5.5.2` (`flambda: false`; `ocamlopt -O2`) |
| **GHC** | `The Glorious Glasgow Haskell Compilation System, version 9.6.7` (`ghc -dynamic -O2`, Arch dynamic base libs) |
| **rustc (`1e1c7d2`)** | `rustc 1.102.0-nightly (8eb778d04 2026-11-12)` (`cargo build --release`) |
| **wasmtime (`1e1c7d2`)** | `wasmtime 52.0.0 (78604e5c0 2026-12-21)` (`run --allow-precompiled`) |
| **LLVM (`1e1c7d2`)** | `LLVM version 23.1.7 Host CPU: znver3` (`gob build --target native`, `OptLevel::O2`) |
| **hyperfine** | `hyperfine 2.0.0` |

## Main Comparison Table

| Workload | Target | Mean ms ± Stddev | Min..Max | vs Rust | vs Gobln Native | Size (KB, unstripped / stripped) | Notes |
| :--- | :--- | ---: | ---: | ---: | ---: | ---: | :--- |
| `p12_scan` | Gobln `.cwasm` | 1967.39 ± 15.46 | 1945.78..1983.54 | 2.56x | 2.23x | 76.5 / N/A (`.wasm`: 18.0) | Reused `1e1c7d2`; flat `$bb` `br_table` |
| `p12_scan` | Gobln Native | 883.41 ± 1.76 | 881.26..886.14 | 1.15x | 1.00x | 5598.3 / 1153.3 | Reused `1e1c7d2`; `OptLevel::O2` |
| `p12_scan` | Rust AoS | 767.68 ± 0.67 | 766.96..768.51 | 1.00x | 0.87x | 436.4 / 330.1 | Reused `1e1c7d2`; `opt-level=3` |
| `p12_scan` | Koka (`-O2`) | 1126.06 ± 1.52 | 1124.27..1128.30 | 1.47x | 1.27x | 11808.3 / 867.0 | int64, strict scan/unfold |
| `p12_scan` | OCaml (`-O2`) | 886.69 ± 1.19 | 885.11..888.25 | 1.16x | 1.00x | 1193.8 / 977.8 | 63-bit `int`, `Seq` |
| `p12_scan` | GHC (`-dynamic -O2`) | 895.61 ± 0.20 | 895.36..895.90 | 1.17x | 1.01x | 17.7 / 10.6 (dyn) | 64-bit `Int`, `scanl1`/`unfoldr`, `IORef` anti-hoist |
| `p12_unfold` | Gobln `.cwasm` | 3869.53 ± 20.96 | 3839.41..3887.51 | 4.96x | 4.36x | 76.6 / N/A (`.wasm`: 18.1) | Reused `1e1c7d2`; flat `$bb` `br_table` |
| `p12_unfold` | Gobln Native | 886.91 ± 0.92 | 886.33..888.53 | 1.14x | 1.00x | 5598.3 / 1153.3 | Reused `1e1c7d2`; `OptLevel::O2` |
| `p12_unfold` | Rust AoS | 780.19 ± 1.53 | 778.15..781.60 | 1.00x | 0.88x | 436.5 / 330.1 | Reused `1e1c7d2`; `opt-level=3` |
| `p12_unfold` | Koka (`-O2`) | 1008.40 ± 2.61 | 1005.10..1011.11 | 1.29x | 1.14x | 11823.6 / 867.0 | int64, strict scan/unfold |
| `p12_unfold` | OCaml (`-O2`) | 891.73 ± 1.76 | 890.15..894.43 | 1.14x | 1.01x | 1194.0 / 977.8 | 63-bit `int`, `Seq` |
| `p12_unfold` | GHC (`-dynamic -O2`) | 887.35 ± 4.84 | 884.97..896.00 | 1.14x | 1.00x | 17.3 / 10.5 (dyn) | 64-bit `Int`, `scanl1`/`unfoldr`, `IORef` anti-hoist |
| `nbody` | Gobln `.cwasm` | 32348.80 ± 229.92 | 32157.54..32603.90 | 15.71x | 1.14x | 92.9 / N/A (`.wasm`: 26.1) | Reused `1e1c7d2`; flat `$bb` `br_table` |
| `nbody` | Gobln Native | 28493.34 ± 441.67 | 28116.08..28979.17 | 13.84x | 1.00x | 5602.5 / 1157.3 | Reused `1e1c7d2`; `OptLevel::O2` |
| `nbody` | Rust AoS | 2058.48 ± 6.01 | 2051.78..2063.40 | 1.00x | 0.07x | 469.1 / 359.9 | Reused `1e1c7d2`; `opt-level=3` |
| `nbody` | Koka (`-O2`) | 75280.45 ± 1026.12 | 74156.71..76167.62 | 36.57x | 2.64x | 17376.5 / 1191.2 | boxed `struct body` + `vector`, `kk_reuse_null` |
| `nbody` | OCaml (`-O2`) | 7095.57 ± 26.63 | 7077.34..7126.13 | 3.45x | 0.25x | 1196.9 / 978.8 | all-`float` record (unboxed in OCaml), `array` |
| `nbody` | GHC (`-dynamic -O2`) | **Excluded** | - | - | - | - | Excluded by user request (lazy AoS overhead / host load risk) |

## Gobln IR & Leak Gate Reference (Preserved from `1e1c7d2`)

| Workload | StructNew | EnumNew | CallIndirect | RcInc / RcDec | Wasm `live_allocs` | Native `live_allocs` delta | Checksum |
| :--- | ---: | ---: | ---: | ---: | :---: | :---: | :--- |
| `p12_scan` | 0 | 0 | 0 | 0 / 5 | 0 | 0 | `76576500 765765000` |
| `p12_unfold` | 0 | 0 | 0 | 0 / 5 | 0 | 0 | `76576500 765765000` |
| `nbody` | 9 | 0 | 0 | 7 / 16 | 0 | 0 | `-0.169075164 / -0.169059907` |
| `rc_stress` | 10 | 8 | 0 | 26 / 219 | 0 | 0 | `6556340` |

## `rc_stress` Reference Note (Gobln / Rust Only, `ROUNDS=2000`, `1e1c7d2`)

- Skipped for Koka, OCaml, and GHC. Baseline checksum: `6556340`.
- Gobln `.cwasm`: `51.76 ± 0.61 ms` (`1.35x` vs Rust).
- Gobln Native: `59.61 ± 0.66 ms` (`1.55x` vs Rust).
- Rust AoS: `38.34 ± 0.92 ms` (`1.00x`).

## `nbody` 1M-Step Pre-Flight Probes

- **Koka**: `STEPS=1_000` checksum `-0.169075164 / -0.169087605`; `STEPS=1_000_000` = `1495.7 ms` (`50M` extrap: `74.8 s`).
- **OCaml**: `STEPS=1_000` checksum `-0.169075164 / -0.169087605`; `STEPS=1_000_000` = `145.0 ms` (`50M` extrap: `7.3 s`).

## Representation & Fairness Notes

- **Koka (`p12_scan`, `p12_unfold`):** Uses fixed-width `int64` (`std/num/int64`) to avoid arbitrary-precision `int` overhead. Because Koka is strict and has no infinite lazy list, `scan-find` and `unfold-find` use tail-recursive callback loops matching Gobln/Rust semantics. Koka 3.2.9 maps `_` in filenames to `/` in module names, so the runner stages hyphenated copies (`p12-scan.kk`, `p12-unfold.kk`) under `bench/build/cross/koka-src/`.
- **Koka (`nbody`):** Uses heap-allocated immutable `struct body` (7 `float64` fields) inside `var bodies : vector<body>` updated via `bodies[i] := bi(...)` (`kk_ref_vector_assign_borrow`) and `for(...)` loops. Generated C inspection (`bench/build/cross/koka-build/v3.2.9/gcc-drelease-606009/nbody.c`): **13 / 13** `kk_nbody__new_Body` call sites pass `kk_reuse_null` (no Perceus struct reuse fired across `vector` read/update/assign, matching Gobln's current lack of reuse tokens). Uses `koka`'s default `gcc` release backend (`drelease`).
- **OCaml (`p12_scan`, `p12_unfold`):** Uses native 63-bit unboxed `int` on `amd64` (no overflow for `p12`, avoids boxed `Int64.t` heap churn) with `Seq.ints 1 |> Seq.scan (+) 0 |> Seq.drop 1` and `Seq.unfold`, plus `Sys.opaque_identity target` to prevent hoisting. `ocamlopt -config` reports `flambda: false`.
- **OCaml (`nbody`):** Uses naive AoS immutable `type body` record (all-`float` fields) inside `body array` updated via `{ bi with ... }`. OCaml natively uses an unboxed representation for all-`float` records and allocates short-lived updated records on the generational minor heap (bump pointer, no `calloc`/`free`/atomics), which is a real runtime advantage vs boxed heap `StructPtr` in Gobln and Koka.
- **GHC (`p12_scan`, `p12_unfold`):** Uses 64-bit unboxed `Int` with `scanl1 (+) [1..]` and `Data.List.unfoldr` + `Data.List.find`. Reads `target` from an `IORef` inside the `IO` loop so GHC does not float the `NOINLINE` pure `solveOnce target` call out of the `REPEAT=10` loop (initial probe without `IORef` ran in ~95 ms = 1× instead of 10×). Built with `-dynamic` because Arch Linux GHC 9.6.7 provides dynamic `base` libraries only; stripped binary size (~14–18 KB) reflects dynamic linking against `libHSbase`/`libHSrts`.
- **GHC (`nbody`):** Explicitly excluded by user request (lazy AoS overhead / host load risk).
- **Binary sizes:** Koka statically bundles `kklib` + `mimalloc` (~12 MB unstripped). `p12` warmup=2/runs=5 and `nbody` warmup=1/runs=3 match `1e1c7d2`.
