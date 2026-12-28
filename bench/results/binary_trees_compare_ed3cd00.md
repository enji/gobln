# `binary_trees` (Recursive `enum`, `MIN_DEPTH=4`, `MAX_DEPTH=18`) Comparison (`ed3cd00`)

- **Commit:** `ed3cd00`
- **Host:** `AMD Ryzen 5 5600G with Radeon Graphics` (12T), `Linux 7.3.9-arch1-1 x86_64`
- **Toolchains:** `gob` release (telemetry-free `libgobln_runtime.a`), `rustc 1.102.0-nightly (8eb778d04 2026-11-12)`, `ocamlopt 5.5.2` (`flambda: false`), `Koka 3.2.9, 05:27:08 Sep 18 2026 (ghc release version)`, `wasmtime 52.0.1 (f2806c6e8 2026-12-22)`, `hyperfine 2.0.0`
- **Protocol:** byte-identical stdout verified across all targets → `hyperfine --warmup 1 --runs 5`

## Timing Table

| Target                | Median (ms) | Mean ± Stddev (ms) |    Min..Max (ms) | Peak RSS (MiB) | vs Rust O2 | vs Rust O3 | vs Gobln Native |       Artifact | Notes                                         |
| :-------------------- | ----------: | -----------------: | ---------------: | -------------: | ---------: | ---------: | --------------: | -------------: | :-------------------------------------------- |
| **Gobln Native (O2)** | **1543.30** |     1544.40 ± 8.85 | 1531.45..1553.26 |           59.0 |      0.85x |      0.84x |           1.00x |  `5,746,400 B` | recursive `enum Tree`, Perceus RC             |
| **Gobln `.cwasm`**    | **1231.45** |    1245.00 ± 40.85 | 1212.90..1314.45 |           34.4 |      0.68x |      0.67x |           0.80x |     `95,960 B` | WASI + `wasmtime compile` (`.wasm`: 25223 B)  |
| **Rust `Box` (O2)**   | **1821.12** |    1833.95 ± 37.89 | 1793.51..1886.70 |           34.1 |      1.00x |      0.99x |           1.18x |  `4,611,808 B` | `-C opt-level=2`, `black_box(MAX_DEPTH)`      |
| **Rust `Box` (O3)**   | **1832.70** |    1835.10 ± 27.08 | 1802.90..1866.38 |           34.1 |      1.01x |      1.00x |           1.19x |  `4,611,808 B` | `-C opt-level=3`, `black_box(MAX_DEPTH)`      |
| **OCaml (`-O2`)**     |  **391.88** |      391.83 ± 4.39 |   387.16..398.58 |           25.0 |      0.22x |      0.21x |           0.25x |  `1,223,256 B` | `flambda: false`, tracing GC minor/major heap |
| **Koka (`-O2`)**      |  **243.97** |      244.88 ± 3.66 |   240.35..249.48 |           17.2 |      0.13x |      0.13x |           0.16x | `12,069,096 B` | Perceus RC + `kklib`/`mimalloc`               |

## Methodology & Fairness Notes

- Every implementation uses a **pure recursive algebraic tree** (`enum Tree { Leaf, Node(Tree, Tree) }`, `check(make(d)) == 2^(d+1) - 1`). No `Arena[T]`, `Vec`-index pool, or custom bump allocator is used.
- Gobln Native uses `OptLevel::O2` with system `malloc`/`free` (no arena, no tracing GC, Perceus RC). Koka bundles `mimalloc` + Perceus RC. OCaml uses a tracing generational minor heap (`flambda: false`). Rust uses `Box<Tree>` (system allocator, deterministic `Drop`).
- Stdout uses exact CLBG tab-separated lines and was verified byte-for-byte identical across all targets.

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
