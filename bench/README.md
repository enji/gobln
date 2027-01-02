# Benchmarks (Gobln vs. Rust)

Benchmarks live in one directory per benchmark containing only Gobln and Rust sources (`gob.gob` / `rust.rs` for single-variant benchmarks, or kebab-case variants such as `gob-full.gob` / `rust-strict.rs`). Non-Rust comparison targets were removed to keep harnesses, CI checks, and maintenance scoped to the primary systems baseline.

## Layout

- `binary_trees/` (`gob.gob`, `rust.rs`)
- `binary_trees_arena/` (`gob.gob`, `rust.rs`)
- `combined_soa/` (`gob-full.gob`, `gob-strict-all.gob`, `gob-strict-sqrt.gob`, `rust-strict.rs`)
- `fannkuch_redux/` (`gob.gob`, `rust.rs`)
- `nbody/` (`gob.gob`, `rust.rs`)
- `nqueen/` (`gob.gob`, `rust.rs`)
- `p12_scan/` (`gob.gob`, `rust.rs`)
- `p12_unfold/` (`gob.gob`, `rust.rs`)
- `rc_stress/` (`gob.gob`, `rust.rs`)
- `sieve/` (`gob.gob`, `rust.rs`)
- `spectral_norm/` (`gob.gob`, `rust.rs`)

## Compiler Flags

- **Gobln (`combined_soa`):** `gob build --target native --opt-level O3 --target-cpu native`
- **Rust (`combined_soa`):** `rustc -C opt-level=3 -C target-cpu=native`
- **Suite (`run_suite_compare.py`):** Gobln uses `OptLevel::O2` by default; Rust runs both `-C opt-level=2` and `-C opt-level=3`.

## `bench/combined_soa/`

Exercises 4-column `SoaVec[f32]` Strymonas-style loop fusion (`.zip().zip().zip().map().write_col()`), single-rounding `fma`, branchless `select`, `rsqrt_approx()`, and `.sum_reassoc()` (`n = 100_000`, `4_000` steps).

Reference results on `AMD Ryzen 5 5600G with Radeon Graphics` (`znver3`), LLVM `23.1.7`, `rustc 1.102.0-nightly`, `hyperfine --warmup 3 --runs 10`:

- **`gob-strict-all` vs. `rust-strict`** (matching strict IEEE 754 `1.0 / sqrt(x)` and strict `.sum()`): `109.2 ms` vs. `108.5 ms` (`0.0` relative error across all 4 outputs, zero `NaN`/`inf`).
- **`gob-full` vs. `rust-strict`** (opt-in `rsqrt_approx()` via `fdiv arcp afn` → `vrsqrtps` + NR1 on `x86_64`, `.sum_reassoc()` via `fadd reassoc`, and direct IEEE ordered `fcmp o*` inside fused loops): `88.2 ms` vs. `108.6 ms` (`1.231x` faster, `-18.8%`; `sum` relative delta `3.543e-07`, `vx[0]`/`vx[50000]`/`vx[99999]` bit-exact, zero `NaN`/`inf`).
- Note: float ordering comparisons (`<`, `<=`, `>`, `>=`) use IEEE 754 ordered semantics inside fused loops (`NaN` comparisons return `false`) while preserving total-order semantics (`-Inf < finite < +Inf < NaN`) outside fused loops.

## Reproduce Locally

```sh
# Combined SoA fusion benchmark (outputs written to /tmp/combined_soa_out)
mkdir -p /tmp/combined_soa_out
./target/release/gob build --target native --opt-level O3 --target-cpu native \
  -o /tmp/combined_soa_out/gob-full bench/combined_soa/gob-full.gob
./target/release/gob build --target native --opt-level O3 --target-cpu native \
  -o /tmp/combined_soa_out/gob-strict-sqrt bench/combined_soa/gob-strict-sqrt.gob
./target/release/gob build --target native --opt-level O3 --target-cpu native \
  -o /tmp/combined_soa_out/gob-strict-all bench/combined_soa/gob-strict-all.gob
rustc -C opt-level=3 -C target-cpu=native \
  -o /tmp/combined_soa_out/rust-strict bench/combined_soa/rust-strict.rs

hyperfine --warmup 3 --runs 10 \
  /tmp/combined_soa_out/gob-full \
  /tmp/combined_soa_out/gob-strict-sqrt \
  /tmp/combined_soa_out/gob-strict-all \
  /tmp/combined_soa_out/rust-strict

# Or via the unified harness:
python3 bench/run_suite_compare.py --only combined_soa
```
