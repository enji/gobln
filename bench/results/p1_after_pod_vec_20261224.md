# Gobln P1 Baseline Benchmark Results (2026-12-24)

## Environment & Compiler Flags

- **Git HEAD:** `4746147`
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

| Workload     | Params                  | Target         | Mean ms ± Stddev |      Min..Max ms | vs Rust | StructNew | EnumNew | CallIndirect | RcInc / RcDec |              Size (KB) | live_allocs |
| :----------- | :---------------------- | :------------- | ---------------: | ---------------: | ------: | --------: | ------: | -----------: | ------------: | ---------------------: | :---------: |
| `p12_scan`   | `REPEAT=10, TARGET=500` | Gobln `.cwasm` |    891.28 ± 2.49 |   888.48..895.17 |   1.17x |         0 |       0 |            0 |         0 / 5 |   76.9 (`.wasm`: 18.9) |      0      |
| `p12_scan`   | `REPEAT=10, TARGET=500` | Gobln Native   |    878.75 ± 1.96 |   877.03..881.89 |   1.15x |         0 |       0 |            0 |         0 / 5 | 5598.3 (strip: 1153.3) |  0 (delta)  |
| `p12_scan`   | `REPEAT=10, TARGET=500` | Rust AoS       |    761.79 ± 2.19 |   759.05..764.76 |   1.00x |         - |       - |            - |             - |   436.4 (strip: 330.1) | N/A (Drop)  |
| `p12_unfold` | `REPEAT=10, TARGET=500` | Gobln `.cwasm` |    895.08 ± 5.29 |   889.92..902.97 |   1.17x |         0 |       0 |            0 |         0 / 5 |   77.0 (`.wasm`: 19.1) |      0      |
| `p12_unfold` | `REPEAT=10, TARGET=500` | Gobln Native   |    882.27 ± 1.18 |   881.12..884.17 |   1.15x |         0 |       0 |            0 |         0 / 5 | 5598.3 (strip: 1153.3) |  0 (delta)  |
| `p12_unfold` | `REPEAT=10, TARGET=500` | Rust AoS       |    767.30 ± 2.22 |   765.45..770.16 |   1.00x |         - |       - |            - |             - |   436.5 (strip: 330.1) | N/A (Drop)  |
| `nbody`      | `STEPS=50000000`        | Gobln `.cwasm` |  6743.48 ± 78.35 | 6690.28..6833.45 |   3.27x |         5 |       0 |            0 |        0 / 10 |   85.3 (`.wasm`: 26.8) |      0      |
| `nbody`      | `STEPS=50000000`        | Gobln Native   |   4195.42 ± 3.27 | 4191.68..4197.77 |   2.04x |         5 |       0 |            0 |        0 / 10 | 5602.5 (strip: 1157.3) |  0 (delta)  |
| `nbody`      | `STEPS=50000000`        | Rust AoS       |   2061.09 ± 1.04 | 2059.88..2061.70 |   1.00x |         - |       - |            - |             - |   469.1 (strip: 359.9) | N/A (Drop)  |
| `rc_stress`  | `ROUNDS=2000`           | Gobln `.cwasm` |     50.14 ± 0.59 |     49.42..51.16 |   1.30x |        10 |       8 |            0 |      26 / 219 |  110.2 (`.wasm`: 34.8) |      0      |
| `rc_stress`  | `ROUNDS=2000`           | Gobln Native   |     51.65 ± 0.92 |     50.33..52.89 |   1.34x |        10 |       8 |            0 |      26 / 219 | 5614.6 (strip: 1169.3) |  0 (delta)  |
| `rc_stress`  | `ROUNDS=2000`           | Rust AoS       |     38.47 ± 0.99 |     37.02..39.99 |   1.00x |         - |       - |            - |             - |   531.2 (strip: 406.4) | N/A (Drop)  |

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
