# Performance and Benchmarks

Gobln compiles the same Typed IR to native code through LLVM and to Core Wasm through the `wasi` backend. This chapter compares recorded benchmark results against Rust and OCaml and explains the mechanisms behind the numbers. See [Memory and Performance](../04-language/08-memory-and-perf.md) for the underlying language model.

## Measurement environment

All figures below are copied from the tracked result files under `bench/results/` (for example `bench/results/sieve_compare_957eb6c.md`). They were recorded on the benchmark host at the commits named in the tables, not re-measured while writing this guide.

- **Host:** AMD Ryzen 5 5600G with Radeon Graphics (12T), `Linux 7.3.9-arch1-1 x86_64`.
- **Gobln:** `target/release/gob` (`gob 0.1.0`, built at the commit named in each result file), native default `OptLevel::O2`, telemetry-free `target/release/libgobln_runtime.a`.
- **Wasm:** `gob build --target wasi` followed by `wasmtime compile` and `wasmtime run --allow-precompiled` (`.cwasm`), `wasmtime 52.0.1 (f2806c6e8 2026-12-22)`.
- **Rust:** `rustc 1.102.0-nightly (8eb778d04 2026-11-12)`, `-C opt-level=2` (matched to Gobln's O2) and `-C opt-level=3` (reference row, matching `cargo build --release`), `--edition=2024`.
- **OCaml:** `ocamlopt 5.5.2 (flambda: false)`, `-O2`, idiomatic mutable variants (`*_mut.ml`).
- **Koka (binary_trees only):** Koka 3.2.9, `-O2`.
- **Protocol:** `sieve`, `spectral_norm`, `fannkuch_redux`, and `nbody` use one unrecorded warm-up followed by 5 interleaved serial rounds with rotated start order; `binary_trees` uses `hyperfine 2.0.0 --warmup 1 --runs 5`. Every run verifies byte-exact stdout against the other implementations.

## Cross-language comparison

Median wall-clock time in milliseconds. Ratios are versus the matching Rust `-O2` row unless noted.

| Benchmark (input)          | Result commit | Gobln Native (O2) | Gobln `.cwasm` |  Rust (O2) |  Rust (O3) | OCaml (mut, `-O2`) | Gobln vs Rust O2 |
| :------------------------- | :------------ | ----------------: | -------------: | ---------: | ---------: | -----------------: | ---------------: |
| `sieve` (N = 10,000,000)   | `957eb6c`     |      **16.87 ms** |       28.10 ms |   18.55 ms |   17.76 ms |           37.40 ms |        **0.91x** |
| `spectral_norm` (N = 2000) | `1b0eaf9`     |     **231.58 ms** |      363.41 ms |  171.24 ms |  170.76 ms |          471.09 ms |        **1.35x** |
| `fannkuch_redux` (N = 10)  | `9ca11b6`     |     **173.90 ms** |      244.80 ms |  156.48 ms |  155.31 ms |          191.29 ms |        **1.11x** |
| `nbody` (N = 50,000,000)   | `867cb47`     |    **2554.43 ms** |     3202.25 ms | 2637.84 ms | 2057.89 ms |         2735.57 ms |        **0.97x** |
| `binary_trees` (4..18)     | `9dd90f5`     |     **748.55 ms** |      659.23 ms | 1799.66 ms | 1792.93 ms |          407.30 ms |        **0.42x** |

Reading notes:

- `sieve` uses immutable `Vec[u8]` updated functionally via `xs.set(j, 0u8)` and `step_by(p)` inside `fold`/`foldb`; Rust uses a safe mutable `Vec<u8>` and OCaml uses `Bytes.t`. Gobln Native is slightly faster than both Rust rows and about 2.2x faster than OCaml `mut`.
- `spectral_norm` uses immutable `Vec[f64]` updated via `xs.set(i, s)` inside `fold` (Perceus FBIP). It is the clearest remaining LLVM gap: 1.35x Rust O2 and 1.36x Rust O3, though still 0.49x (about 2x faster than) OCaml `mut`.
- `fannkuch_redux` updates immutable `Vec[i32]` functionally via `xs.set(...)` inside `fold`/`foldb`. It is within 11% of Rust O2 and faster than OCaml `mut` (0.91x).
- `nbody` uses immutable `Vec[Body]` with FBIP and is faster than Rust O2 (0.97x) and OCaml `mut` (1.07x); Rust O3 is 0.81x of Gobln Native (1.24x in the other direction). The same result file decomposes the OCaml gap: `mut` 2735.57 ms, `hybrid` 7038.40 ms, `imm_lit` 16083.45 ms, `imm_init_loop` 39833.26 ms, and `imm_orig` 45052.26 ms (17.64x Gobln Native) as allocation and closure costs accumulate.
- `binary_trees` benchmarks a recursive algebraic `enum Tree { Leaf, Node(Tree, Tree) }`. Gobln Native is 0.42x of Rust `Box` (2.4x faster) because nullary variants of mixed enums (`Tree::Leaf`) are unboxed as static immortal sentinels (`rc = -1`, no heap allocation), while `bench/rust/src/bin/binary_trees.rs` still heap-allocates `Box::new(Tree::Leaf)`. OCaml's tracing GC (`-O2`, 407.30 ms) and Koka (`-O2`, 255.75 ms) remain ahead of Gobln on this workload, and `LD_PRELOAD=tcmalloc_minimal` rows in the result file (Gobln 493.17 ms, Rust 844.46 ms) show allocator sensitivity.

### `binary_trees_arena` (separate workload)

The per-tree `Arena[T]` variant (`bench/results/binary_trees_arena_compare_0c880e5.md`, commit `0c880e5`) measures `Arena[Node]` + `Id[Node]` graphs rather than recursive `enum` values:

| Target                    | Median (ms) | vs Rust Gen-Arena (O2) | vs Rust Plain Vec-Index (O2) |
| :------------------------ | ----------: | ---------------------: | ---------------------------: |
| Gobln Arena Native (O2)   |     1788.97 |                  4.02x |                        5.59x |
| Gobln Arena `.cwasm`      |     2428.06 |                  5.45x |                        7.58x |
| Rust Gen-Arena (O2)       |      445.19 |                  1.00x |                        1.39x |
| Rust Plain Vec-Index (O2) |      320.17 |                  0.72x |                        1.00x |

The result file records a `PARTIALLY_BOXED` layout verdict for `Arena[T]`: the backing store is a direct `VecPtr` and `Id[T]` is an `I64`, but `Branch` nodes are heap-allocated `EnumPtr` values, `make_tree` returns a tuple that allocates per call, and `RcInc`/`RcDec` is emitted on `VecGetRaw` results.

## Why Gobln performs this way

- **Perceus / FBIP reference counting.** Last-use analysis inserts `RcInc`/`RcDec`; when a uniquely owned value (`rc == 1`) is passed into a transformation such as `xs.set(...)`, `xs.push(...)`, `xs.reverse()`, or `s.append(...)`, the compiler updates the same buffer in place. The benchmark sources are written with immutable values and rely on this pass, which is why `sieve`, `fannkuch_redux`, and `nbody` stay near or ahead of Rust's mutable loops.
- **Loop fusion and short-circuit traversal.** Chained stages (`filter` → `map` → `sum`/`collect`) lower to a single fused loop with no intermediate `Vec`. `foldb`/`eachb`/`scanb` with `Step` (`Continue`/`Stop`) and consumers such as `find_map` terminate early, which matters for unbounded sources like `(0..)` and for `sieve`'s inner marking loops.
- **Unboxed nullary enum variants.** Since `9dd90f5`, nullary variants of mixed enums (`Tree::Leaf`) are static immortal sentinels (`rc = -1`) with zero heap allocation, which explains the gap versus `Box`-allocating Rust in `binary_trees`.
- **Current gaps.** `spectral_norm` shows a 1.35x gap to Rust O2 from immutable `Vec[f64]` update-in-`fold` code; `nbody` is 1.24x behind Rust O3 (though ahead of Rust O2); `binary_trees` trails OCaml and Koka; and the `Arena[T]` layout is only partially unboxed. These are the main areas where further codegen work is expected to close the distance to `-O3` Rust or OCaml.

## Reproducing

The benchmark sources live in `bench/gob/`, `bench/rust/src/bin/`, and `bench/ocaml/`; the drivers are `bench/run_suite_compare.py` (`sieve`, `spectral_norm`, `fannkuch_redux`), `bench/run_binary_trees.py`, `bench/run_binary_trees_arena.py`, and `bench/run_p1_bench.py`. Build the compiler and runtime in release mode, then run the driver for the workload you want to compare:

```sh
cargo build --release --offline -p gobln-cli --bin gob
cargo build --release --offline -p gobln-runtime
python3 bench/run_suite_compare.py sieve
```

The scripts record the current `gob` commit, host, toolchain versions, per-run timings, peak RSS, and artifact sizes into `bench/results/`.
