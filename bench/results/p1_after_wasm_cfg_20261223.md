# Gobln P1 Baseline Benchmark Results (2026-12-23)

## Environment & Compiler Flags

- **Git HEAD:** `ee5866e`
- **CPU:** `AMD Ryzen 5 5600G with Radeon Graphics` (12 threads)
- **OS:** `Linux 7.3.9-arch1-1 x86_64`
- **rustc:** `rustc 1.102.0-nightly (8eb778d04 2026-11-12)`
- **wasmtime:** `wasmtime 52.0.0 (78604e5c0 2026-12-21)`
- **LLVM / opt:** `LLVM version 23.1.7 Host CPU: znver3`
- **hyperfine:** `hyperfine 2.0.0`
- **Gobln Wasm:** `gob build --target wasi + wasmtime compile (.cwasm)`
- **Gobln Native:** `gob build --target native (OptLevel::O2, release libgobln_runtime.a)`
- **Rust:** `cargo build --release (Cargo defaults: opt-level=3, lto=false, codegen-units=16)`
- **`.cwasm` runner:** `wasmtime run --allow-precompiled <file>.cwasm (includes subprocess + engine startup)`

## Baseline Summary Table

| Workload     | Params                  | Target         |  Mean ms ± Stddev |        Min..Max ms | vs Rust | StructNew | EnumNew | CallIndirect | RcInc / RcDec |              Size (KB) | live_allocs |
| :----------- | :---------------------- | :------------- | ----------------: | -----------------: | ------: | --------: | ------: | -----------: | ------------: | ---------------------: | :---------: |
| `p12_scan`   | `REPEAT=10, TARGET=500` | Gobln `.cwasm` |     888.69 ± 2.84 |     885.84..891.83 |   1.16x |         0 |       0 |            0 |         0 / 5 |   76.5 (`.wasm`: 17.9) |      0      |
| `p12_scan`   | `REPEAT=10, TARGET=500` | Gobln Native   |     881.39 ± 1.23 |     880.42..883.55 |   1.15x |         0 |       0 |            0 |         0 / 5 | 5598.3 (strip: 1153.3) |  0 (delta)  |
| `p12_scan`   | `REPEAT=10, TARGET=500` | Rust AoS       |     765.94 ± 3.20 |     762.76..769.97 |   1.00x |         - |       - |            - |             - |   436.4 (strip: 330.1) | N/A (Drop)  |
| `p12_unfold` | `REPEAT=10, TARGET=500` | Gobln `.cwasm` |    899.86 ± 10.10 |     887.58..912.71 |   1.17x |         0 |       0 |            0 |         0 / 5 |   76.6 (`.wasm`: 18.0) |      0      |
| `p12_unfold` | `REPEAT=10, TARGET=500` | Gobln Native   |     880.76 ± 2.10 |     878.32..884.03 |   1.15x |         0 |       0 |            0 |         0 / 5 | 5598.3 (strip: 1153.3) |  0 (delta)  |
| `p12_unfold` | `REPEAT=10, TARGET=500` | Rust AoS       |     767.94 ± 8.10 |     761.26..780.10 |   1.00x |         - |       - |            - |             - |   436.5 (strip: 330.1) | N/A (Drop)  |
| `nbody`      | `STEPS=50000000`        | Gobln `.cwasm` | 29693.41 ± 756.94 | 29087.40..30541.87 |  14.44x |         9 |       0 |            0 |        7 / 16 |   84.9 (`.wasm`: 25.3) |      0      |
| `nbody`      | `STEPS=50000000`        | Gobln Native   |  27769.47 ± 70.62 | 27693.68..27833.42 |  13.50x |         9 |       0 |            0 |        7 / 16 | 5602.5 (strip: 1157.3) |  0 (delta)  |
| `nbody`      | `STEPS=50000000`        | Rust AoS       |    2056.64 ± 1.21 |   2055.59..2057.97 |   1.00x |         - |       - |            - |             - |   469.1 (strip: 359.9) | N/A (Drop)  |
| `rc_stress`  | `ROUNDS=2000`           | Gobln `.cwasm` |      49.21 ± 0.57 |       48.53..50.63 |   1.31x |        10 |       8 |            0 |      26 / 219 |  109.8 (`.wasm`: 33.7) |      0      |
| `rc_stress`  | `ROUNDS=2000`           | Gobln Native   |      57.89 ± 0.49 |       56.88..58.33 |   1.54x |        10 |       8 |            0 |      26 / 219 | 5610.6 (strip: 1165.3) |  0 (delta)  |
| `rc_stress`  | `ROUNDS=2000`           | Rust AoS       |      37.50 ± 0.58 |       36.71..38.34 |   1.00x |         - |       - |            - |             - |   531.2 (strip: 406.4) | N/A (Drop)  |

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
