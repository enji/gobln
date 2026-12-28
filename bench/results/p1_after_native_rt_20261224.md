# Gobln P1 Baseline Benchmark Results (2026-12-24)

## Environment & Compiler Flags

- **Git HEAD:** `1806337`
- **CPU:** `AMD Ryzen 5 5600G with Radeon Graphics` (12 threads)
- **OS:** `Linux 7.3.9-arch1-1 x86_64`
- **rustc:** `rustc 1.102.0-nightly (8eb778d04 2026-11-12)`
- **wasmtime:** `wasmtime 52.0.0 (78604e5c0 2026-12-21)`
- **LLVM / opt:** `LLVM version 23.1.7 Host CPU: znver3`
- **hyperfine:** `hyperfine 2.0.0`
- **Gobln Wasm:** `gob build --target wasi + wasmtime compile (.cwasm)`
- **Gobln Native:** `gob build --target native (OptLevel::O2, default non-telemetry release libgobln_runtime.a; Phase A links --features alloc-telemetry)`
- **Rust:** `cargo build --release (Cargo defaults: opt-level=3, lto=false, codegen-units=16)`
- **`.cwasm` runner:** `wasmtime run --allow-precompiled <file>.cwasm (includes subprocess + engine startup)`

## Baseline Summary Table

| Workload     | Params                  | Target         | Mean ms ± Stddev |        Min..Max ms | vs Rust | StructNew | EnumNew | CallIndirect | RcInc / RcDec |              Size (KB) | live_allocs |
| :----------- | :---------------------- | :------------- | ---------------: | -----------------: | ------: | --------: | ------: | -----------: | ------------: | ---------------------: | :---------: |
| `p12_scan`   | `REPEAT=10, TARGET=500` | Gobln `.cwasm` |    885.58 ± 1.93 |     882.77..888.05 |   1.17x |         0 |       0 |            0 |         0 / 5 |   76.5 (`.wasm`: 17.9) |      0      |
| `p12_scan`   | `REPEAT=10, TARGET=500` | Gobln Native   |    878.75 ± 0.86 |     877.34..879.58 |   1.16x |         0 |       0 |            0 |         0 / 5 | 5598.0 (strip: 1153.3) |  0 (delta)  |
| `p12_scan`   | `REPEAT=10, TARGET=500` | Rust AoS       |    757.74 ± 0.93 |     756.18..758.53 |   1.00x |         - |       - |            - |             - |   436.4 (strip: 330.1) | N/A (Drop)  |
| `p12_unfold` | `REPEAT=10, TARGET=500` | Gobln `.cwasm` |    906.03 ± 4.91 |     901.83..912.09 |   1.19x |         0 |       0 |            0 |         0 / 5 |   76.6 (`.wasm`: 18.0) |      0      |
| `p12_unfold` | `REPEAT=10, TARGET=500` | Gobln Native   |    880.77 ± 1.31 |     878.75..882.03 |   1.16x |         0 |       0 |            0 |         0 / 5 | 5598.1 (strip: 1153.3) |  0 (delta)  |
| `p12_unfold` | `REPEAT=10, TARGET=500` | Rust AoS       |    761.83 ± 4.06 |     756.28..765.69 |   1.00x |         - |       - |            - |             - |   436.5 (strip: 330.1) | N/A (Drop)  |
| `nbody`      | `STEPS=50000000`        | Gobln `.cwasm` | 28933.68 ± 18.23 | 28913.67..28949.36 |  14.04x |         9 |       0 |            0 |        7 / 16 |   84.9 (`.wasm`: 25.3) |      0      |
| `nbody`      | `STEPS=50000000`        | Gobln Native   | 13600.10 ± 68.66 | 13544.93..13677.00 |   6.60x |         9 |       0 |            0 |        7 / 16 | 5602.2 (strip: 1157.3) |  0 (delta)  |
| `nbody`      | `STEPS=50000000`        | Rust AoS       |   2061.18 ± 5.43 |   2056.13..2066.93 |   1.00x |         - |       - |            - |             - |   469.1 (strip: 359.9) | N/A (Drop)  |
| `rc_stress`  | `ROUNDS=2000`           | Gobln `.cwasm` |     50.48 ± 2.58 |       49.13..57.63 |   1.33x |        10 |       8 |            0 |      26 / 219 |  109.8 (`.wasm`: 33.7) |      0      |
| `rc_stress`  | `ROUNDS=2000`           | Gobln Native   |     50.60 ± 0.53 |       50.10..51.87 |   1.33x |        10 |       8 |            0 |      26 / 219 | 5614.3 (strip: 1169.3) |  0 (delta)  |
| `rc_stress`  | `ROUNDS=2000`           | Rust AoS       |     37.95 ± 0.52 |       37.36..38.90 |   1.00x |         - |       - |            - |             - |   531.2 (strip: 406.4) | N/A (Drop)  |

## Checksums Verified

- `p12_scan` (REPEAT=10, TARGET=500): `76576500 765765000`
- `p12_unfold` (REPEAT=10, TARGET=500): `76576500 765765000`
- `nbody` (STEPS=50000000): `-0.169075164 / -0.169059907`
- `rc_stress` (ROUNDS=2000): `6556340`

## Notes

- Plain `wasmtime run --allow-precompiled` works directly because unused `gobln_host` imports are pruned for pure + `Console` workloads.
- `.cwasm` timings include subprocess and Wasmtime engine startup overhead (~1–5 ms per run); workload parameters (`REPEAT=10`, `ROUNDS=2000`, `STEPS=50000000`) keep steady-state execution well above startup noise.
- `live_allocs` checks run in Phase A (untimed): Core Wasm invokes exported `main` + `__gob_live_allocs` via `wasmtime --preload`; Native LLVM wraps `bench_entry()` with `gob_get_live_allocs()`. `nbody` leak gate uses `STEPS=1000` (identical loop structure); full `STEPS=50000000` energy checksums are verified separately.
- `Gobln Native` links release `libgobln_runtime.a` explicitly via `GOBLN_RUNTIME_LIB` (avoiding `target/debug/libgobln_runtime.a` precedence in `crates/gobln-cli/src/native.rs`).
- `Gobln` Wasm `Console.println` writes without a trailing newline in piped output; stdout comparisons strip whitespace cleanly.
- No hand-tuned SoA, SIMD, or `unsafe` is used in either Gobln or Rust.
