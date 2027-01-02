# Pre-SIMD Baseline (Gobln vs. Rust)

- **Date:** `2027-01-03` | **Commit:** `be70696`
- **Host:** `AMD Ryzen 5 5600G with Radeon Graphics` (12T), `Linux 7.3.11-arch1-2 x86_64`
- **Toolchains:** `gob 0.1.3` (telemetry-free `libgobln_runtime.a`), `rustc 1.102.0-nightly (8eb778d04 2026-11-12)`, `LLVM version 23.1.7`, `hyperfine 2.0.0`

| Benchmark            | Variant           |   Gobln Median (min / ±σ) [ms] | Rust Median [ms] | Ratio (Gobln/Rust) | Flags (Gobln / Rust)          |
| :------------------- | :---------------- | -----------------------------: | ---------------: | -----------------: | :---------------------------- |
| `combined_soa`       | `gob-full`        |      **88.64** (87.49 / ±1.01) |           108.26 |         **0.819x** | `O3 + native` / `O3 + native` |
| `combined_soa`       | `gob-strict-sqrt` |    **108.43** (106.86 / ±1.00) |           108.26 |         **1.002x** | `O3 + native` / `O3 + native` |
| `combined_soa`       | `gob-strict-all`  |    **108.88** (107.00 / ±0.87) |           108.26 |         **1.006x** | `O3 + native` / `O3 + native` |
| `nbody`              | `gob`             |  **2597.76** (2589.78 / ±4.94) |          2062.70 |         **1.259x** | `O2` / `O3`                   |
| `spectral_norm`      | `gob`             |    **169.86** (169.39 / ±1.03) |           170.40 |         **0.997x** | `O2` / `O3`                   |
| `sieve`              | `gob`             |      **14.74** (14.23 / ±0.46) |            17.42 |         **0.846x** | `O2` / `O3`                   |
| `fannkuch_redux`     | `gob`             |    **170.37** (168.65 / ±3.87) |           153.28 |         **1.111x** | `O2` / `O3`                   |
| `nqueen`             | `gob`             |      **30.19** (29.85 / ±0.45) |            29.96 |         **1.008x** | `O2` / `O3`                   |
| `binary_trees`       | `gob`             |    **766.75** (755.31 / ±7.20) |          1793.26 |         **0.428x** | `O2` / `O3`                   |
| `binary_trees_arena` | `gob`             | **1337.02** (1322.45 / ±13.18) |           386.79 |         **3.457x** | `O2` / `O3`                   |
