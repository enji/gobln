# Benchmarks (Gobln vs. Rust)

Benchmarks focus exclusively on **1-to-1 Gobln vs. Rust** comparisons; non-Rust comparison targets were removed to keep harnesses, CI checks, and maintenance scoped to the primary systems baseline.

## Compiler Flags

- **Gobln (`combined_soa`):** `gob build --target native --opt-level O3 --target-cpu native`
- **Rust (`combined_soa`):** `rustc -C opt-level=3 -C target-cpu=native`
- **Legacy suite (`run_suite_compare.py`):** Gobln uses `OptLevel::O2` by default; Rust runs both `-C opt-level=2` and `-C opt-level=3`.

## `bench/combined_soa/`

Exercises 4-column `SoaVec[f32]` Strymonas-style loop fusion (`.zip().zip().zip().map().write_col()`), single-rounding `fma`, branchless `select`, `rsqrt_approx()`, and `.sum_reassoc()` (`n = 100_000`, `4_000` steps).

Reference results on `AMD Ryzen 5 5600G with Radeon Graphics` (`znver3`), LLVM `23.1.7`, `rustc 1.102.0-nightly`, `hyperfine --warmup 3 --runs 10`:

- **`gob_strict_all` vs. `rs_strict`** (matching strict IEEE 754 `1.0 / sqrt(x)` and strict `.sum()`): `109.2 ms` vs. `108.5 ms` (`0.0` relative error across all 4 outputs, zero `NaN`/`inf`).
- **`gob_full` vs. `rs_strict`** (opt-in `rsqrt_approx()` via `fdiv arcp afn` → `vrsqrtps` + NR1 on `x86_64`, `.sum_reassoc()` via `fadd reassoc`, and direct IEEE ordered `fcmp o*` inside fused loops): `88.2 ms` vs. `108.6 ms` (`1.231x` faster, `-18.8%`; `sum` relative delta `3.543e-07`, `vx[0]`/`vx[50000]`/`vx[99999]` bit-exact, zero `NaN`/`inf`).
- Note: float ordering comparisons (`<`, `<=`, `>`, `>=`) use IEEE 754 ordered semantics inside fused loops (`NaN` comparisons return `false`) while preserving total-order semantics (`-Inf < finite < +Inf < NaN`) outside fused loops.

## Reproduce Locally

```sh
# Combined SoA fusion benchmark (outputs written to /tmp/combined_soa_out)
mkdir -p /tmp/combined_soa_out
./target/release/gob build --target native --opt-level O3 --target-cpu native \
  -o /tmp/combined_soa_out/gob_full bench/combined_soa/gob_full.gob
./target/release/gob build --target native --opt-level O3 --target-cpu native \
  -o /tmp/combined_soa_out/gob_strict_sqrt bench/combined_soa/gob_strict_sqrt.gob
./target/release/gob build --target native --opt-level O3 --target-cpu native \
  -o /tmp/combined_soa_out/gob_strict_all bench/combined_soa/gob_strict_all.gob
rustc -C opt-level=3 -C target-cpu=native \
  -o /tmp/combined_soa_out/rs_strict bench/combined_soa/rs_strict.rs

hyperfine --warmup 3 --runs 10 \
  /tmp/combined_soa_out/gob_full \
  /tmp/combined_soa_out/gob_strict_sqrt \
  /tmp/combined_soa_out/gob_strict_all \
  /tmp/combined_soa_out/rs_strict

# Or via the unified harness:
python3 bench/run_suite_compare.py --only combined_soa
```
