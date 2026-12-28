# `binary_trees` (Recursive `enum`, `MIN_DEPTH=4`, `MAX_DEPTH=18`) Comparison (`9dd90f5`)

- **Commit:** `9dd90f5`
- **Host:** `AMD Ryzen 5 5600G with Radeon Graphics` (12T), `Linux 7.3.9-arch1-1 x86_64`
- **Toolchains:** `gob` release (telemetry-free `libgobln_runtime.a`), `rustc 1.102.0-nightly (8eb778d04 2026-11-12)`, `ocamlopt 5.5.2` (`flambda: false`), `Koka 3.2.9, 05:27:08 Sep 18 2026 (ghc release version)`, `wasmtime 52.0.1 (f2806c6e8 2026-12-22)`, `hyperfine 2.0.0`, `tcmalloc_minimal: /usr/lib/libtcmalloc_minimal.so.4`
- **Protocol:** byte-identical stdout verified across all targets → `hyperfine --warmup 1 --runs 5` (`--shell=none` for direct targets; `env LD_PRELOAD=...` for `tcmalloc_min`)

## Timing Table

| Target                                    | Median (ms) | Mean ± Stddev (ms) |    Min..Max (ms) | Peak RSS (MiB) | vs Rust O2 | vs Rust O3 | vs Gobln Native |       Artifact | Allocator / Notes                                                     |
| :---------------------------------------- | ----------: | -----------------: | ---------------: | -------------: | ---------: | ---------: | --------------: | -------------: | :-------------------------------------------------------------------- |
| **Gobln Native (O2)**                     |  **748.55** |      747.36 ± 1.94 |   744.76..748.92 |           27.0 |      0.42x |      0.42x |           1.00x |  `5,750,576 B` | recursive `enum Tree`, Perceus RC, unboxed `Leaf` sentinel            |
| **Gobln Native (O2, `tcmalloc_min`)**     |  **493.17** |      493.87 ± 3.14 |   491.40..499.22 |           25.7 |      0.27x |      0.28x |           0.66x |  `5,750,576 B` | same binary as Gobln Native (O2), `LD_PRELOAD` `tcmalloc_min`         |
| **Gobln `.cwasm`**                        |  **659.23** |      661.26 ± 5.00 |   657.12..669.60 |           26.5 |      0.37x |      0.37x |           0.88x |     `95,960 B` | WASI + `wasmtime compile`, unboxed `Leaf` sentinel (`.wasm`: 25170 B) |
| **Rust `Box` (O2)**                       | **1799.66** |    1812.11 ± 34.21 | 1791.18..1872.56 |           34.0 |      1.00x |      1.00x |           2.40x |  `4,611,808 B` | `-C opt-level=2`, `black_box(MAX_DEPTH)`, boxed `Leaf`                |
| **Rust `Box` (O3)**                       | **1792.93** |     1793.41 ± 6.09 | 1787.85..1803.08 |           33.9 |      1.00x |      1.00x |           2.40x |  `4,611,808 B` | `-C opt-level=3`, `black_box(MAX_DEPTH)`, boxed `Leaf`                |
| **Rust `Box` (O2, `tcmalloc_min`) [ref]** |  **844.46** |      841.04 ± 6.82 |   831.59..847.42 |           25.2 |      0.47x |      0.47x |           1.13x |  `4,611,808 B` | same binary as Rust `Box` (O2), `LD_PRELOAD` `tcmalloc_min` (ref)     |
| **OCaml (`-O2`)**                         |  **407.30** |     407.96 ± 14.71 |   389.71..429.13 |           25.1 |      0.23x |      0.23x |           0.54x |  `1,223,256 B` | `flambda: false`, tracing GC minor/major heap                         |
| **Koka (`-O2`)**                          |  **255.75** |      257.20 ± 3.42 |   254.74..262.99 |           15.4 |      0.14x |      0.14x |           0.34x | `12,069,096 B` | Perceus RC + `kklib`/`mimalloc`, unboxed `Leaf`, TRMC                 |

## Delta vs `ed3cd00`

| Target                | `ed3cd00` Median (ms) | `9dd90f5` Median (ms) | Delta (ms) | Delta (%) | Speedup | `ed3cd00` RSS (MiB) | `9dd90f5` RSS (MiB) |          RSS Delta |
| :-------------------- | --------------------: | --------------------: | ---------: | --------: | ------: | ------------------: | ------------------: | -----------------: |
| **Gobln Native (O2)** |               1543.30 |                748.55 |    -794.75 |    -51.5% |   2.06x |                59.0 |                27.0 | -32.0 MiB (-54.3%) |
| **Gobln `.cwasm`**    |               1231.45 |                659.23 |    -572.21 |    -46.5% |   1.87x |                34.4 |                26.5 |  -7.9 MiB (-23.0%) |
| **Rust `Box` (O2)**   |               1821.12 |               1799.66 |     -21.46 |     -1.2% |   1.01x |                34.1 |                34.0 |   -0.0 MiB (-0.1%) |
| **Rust `Box` (O3)**   |               1832.70 |               1792.93 |     -39.78 |     -2.2% |   1.02x |                34.1 |                33.9 |   -0.2 MiB (-0.5%) |
| **OCaml (`-O2`)**     |                391.88 |                407.30 |     +15.42 |     +3.9% |   0.96x |                25.0 |                25.1 |   +0.1 MiB (+0.5%) |
| **Koka (`-O2`)**      |                243.97 |                255.75 |     +11.78 |     +4.8% |   0.95x |                17.2 |                15.4 |  -1.8 MiB (-10.7%) |

## Methodology & Fairness Notes

- Every implementation uses a pure recursive algebraic tree (`enum Tree { Leaf, Node(Tree, Tree) }`, `check(make(d)) == 2^(d+1) - 1`). No `Arena[T]`, `Vec`-index pool, or custom bump allocator is used.
- Mixed-`enum` `Leaf` unboxing asymmetry: since `9dd90f5`, Gobln unboxes nullary variants of mixed `enum`s (`Tree::Leaf`) via static immortal sentinels (`rc = -1`; `.rodata` `16 B` `align 16` on Native LLVM, `8 B` `static_data` on Core Wasm; 0 B heap allocation per `Leaf`). `bench/rust/src/bin/binary_trees.rs` (kept unchanged from `ed3cd00` for historical comparability) still heap-allocates `Box::new(Tree::Leaf)` (`size_of::<Tree>() = 16 B`, `32 B` glibc chunk per `Leaf`). Koka uses unboxed `kk_datatype_from_tag(1)` (0 B heap) with bundled `kklib`/`mimalloc` and TRMC/destructive reuse.
- OCaml uses `ocamlopt 5.5.2` with `flambda: false` and its generational tracing minor/major heap.
- Allocator note: glibc's `brk`/page churn disproportionately penalized Rust's `16 B` `Box` chunks (`ed3cd00` audit context), so both `glibc` and `LD_PRELOAD` `tcmalloc_min` rows are recorded.
- Gobln optimization commits since `ed3cd00`: `49d80ad` (`gob_alloc_uninit` for `EnumNew` + drop redundant Unix64 `16 B` `META_HDR`), `adc32ab` (borrowed-child RC elision in `rc.rs` + `f(x_borrowed, x_owned)` aliasing fix), and `9dd90f5` (static immortal sentinel unboxing for nullary variants of mixed `enum`s).
- Stdout uses exact CLBG tab-separated lines and was verified byte-for-byte identical across all targets (including `LD_PRELOAD` runs).

## Verified Stdout

```text
stretch tree of depth 19	 check: 1048575
262144	 trees of depth 4	 check: 8126464
65536	 trees of depth 6	 check: 8323072
16384	 trees of depth 8	 check: 8372224
4096	 trees of depth 10	 check: 8384512
1024	 trees of depth 12	 check: 8387584
256	 trees of depth 14	 check: 8388352
64	 trees of depth 16	 check: 8388544
16	 trees of depth 18	 check: 8388592
long lived tree of depth 18	 check: 524287
```
