# Benchmarks (Gobln vs. Rust)

Benchmarks live in one directory per benchmark containing only Gobln and Rust sources (`gob.gob` / `rust.rs`, or kebab-case variants such as `gob-full.gob` / `rust-strict.rs`). Non-Rust comparison targets and legacy P12 micro-benchmarks (`p12_scan`, `p12_unfold`, `rc_stress`) have been pruned.

## Retained Benchmarks

| Directory             | Files                                                                         | Focus                                                                          |
| :-------------------- | :---------------------------------------------------------------------------- | :----------------------------------------------------------------------------- |
| `combined_soa/`       | `gob-full.gob`, `gob-strict-all.gob`, `gob-strict-sqrt.gob`, `rust-strict.rs` | 4-col `SoaVec[f32]` fusion + `fma` + `select` + `rsqrt_approx` + `sum_reassoc` |
| `nbody/`              | `gob.gob`, `rust.rs`                                                          | 5-body gravitational N-body simulation (`STEPS = 50_000_000`)                  |
| `spectral_norm/`      | `gob.gob`, `rust.rs`                                                          | CLBG `spectral-norm` (`N = 2000`, `f64` `Vec` math)                            |
| `sieve/`              | `gob.gob`, `rust.rs`                                                          | Sieve of Eratosthenes (`N = 10_000_000`, packed `Vec[u8]`)                     |
| `fannkuch_redux/`     | `gob.gob`, `rust.rs`                                                          | CLBG `fannkuch-redux` (`N = 10`, permutation flips)                            |
| `nqueen/`             | `gob.gob`, `rust.rs`                                                          | Bitmask backtracking N-Queens (`N = 13`, zero heap allocation)                 |
| `binary_trees/`       | `gob.gob`, `rust.rs`                                                          | Recursive algebraic `enum Tree` (`MAX_DEPTH = 18`)                             |
| `binary_trees_arena/` | `gob.gob`, `rust.rs`                                                          | Per-tree arena `binary_trees` (`MAX_DEPTH = 18`)                               |

## Baseline Results

- **Pre-SIMD Baseline (`2027-01-03`):** [`bench/results/baseline_pre_simd_20270103.md`](results/baseline_pre_simd_20270103.md) ([JSON](results/baseline_pre_simd_20270103.json)).
- Note: float ordering comparisons (`<`, `<=`, `>`, `>=`) use IEEE 754 ordered semantics inside fused loops (`NaN` comparisons return `false`) while preserving total-order semantics (`-Inf < finite < +Inf < NaN`) outside fused loops.

## Reproduce Locally

```sh
python3 bench/run_suite_compare.py # sieve, spectral_norm, fannkuch_redux, nqueen, combined_soa
python3 bench/run_suite_compare.py --only combined_soa
python3 bench/run_p1_bench.py           # nbody (with Wasm/Native leak gate + energy checksum)
python3 bench/run_binary_trees.py       # recursive enum binary_trees
python3 bench/run_binary_trees_arena.py # per-tree arena binary_trees
```
