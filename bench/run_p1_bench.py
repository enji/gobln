#!/usr/bin/env python3
"""Minimal, reproducible P1 baseline benchmark harness for Gobln vs Rust (naive AoS).

Compares:
  1. Gobln Core Wasm (precompiled `.cwasm` via `wasmtime run --allow-precompiled`)
  2. Gobln Native LLVM (`gob build --target native --opt-level O3`, release `libgobln_runtime.a`)
  3. Rust naive AoS (`cargo build --release`, Cargo defaults: `opt-level=3`, `lto=false`, `codegen-units=16`)

Collects:
  - Phase A: stdout/checksum parity + Wasm `__gob_live_allocs == 0` + Native `gob_get_live_allocs()` delta == 0
  - Post-optimization IR metrics from `gob build --emit-ir` (`StructNew`, `EnumNew`, `CallIndirect`, `RcInc`, `RcDec`)
  - Binary sizes (unstripped and stripped where applicable)
  - Phase B: `hyperfine` timing (mean, stddev, min, max, ratio vs Rust)
  - Writes JSON and Markdown reports under `bench/results/p1_baseline_<YYYYMMDD>.{json,md}`
"""

from __future__ import annotations

import argparse
import datetime as dt
import json
import os
import platform
import re
import shutil
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
BENCH_DIR = ROOT / "bench"
BUILD_DIR = BENCH_DIR / "build"
RESULTS_DIR = BENCH_DIR / "results"

GOB_BIN = ROOT / "target" / "release" / "gob"
RUNTIME_LIB = ROOT / "target" / "release" / "libgobln_runtime.a"
RUNTIME_TELEMETRY_TARGET = ROOT / "target" / "rt-telemetry"
RUNTIME_TELEMETRY_LIB = RUNTIME_TELEMETRY_TARGET / "release" / "libgobln_runtime.a"

WORKLOADS = [
    {
        "name": "nbody",
        "params": "STEPS=50000000",
        "warmup": 1,
        "runs": 3,
        "kind": "nbody",
        "expected": (-0.169075164, -0.169059907),
    },
]

LIVE_CHECK_WAT = """\
(module
  (import "bench" "main" (func $run))
  (import "bench" "__gob_live_allocs" (func $live (result i32)))
  (func (export "check") (result i32)
    call $run
    call $live
  )
)
"""

IR_METRIC_NAMES = ("StructNew", "EnumNew", "CallIndirect", "RcInc", "RcDec")
IR_METRIC_RE = re.compile(r"^\s*(StructNew|EnumNew|CallIndirect|RcInc|RcDec)\b")
FLOAT_RE = re.compile(r"-?\d+\.\d+")


def run(
    cmd: list[str], *, env: dict[str, str] | None = None, capture: bool = False
) -> subprocess.CompletedProcess[str]:
    merged = os.environ.copy()
    if env:
        merged.update(env)
    return subprocess.run(
        cmd,
        cwd=ROOT,
        env=merged,
        text=True,
        capture_output=capture,
        check=True,
    )


def first_line(cmd: list[str]) -> str:
    try:
        return (
            subprocess.check_output(cmd, text=True, stderr=subprocess.STDOUT)
            .strip()
            .splitlines()[0]
        )
    except Exception:
        return "unknown"


def cpu_model() -> str:
    try:
        for line in Path("/proc/cpuinfo").read_text().splitlines():
            if line.startswith("model name"):
                return line.split(":", 1)[1].strip()
    except OSError:
        pass
    return platform.processor() or "unknown"


def count_ir_metrics(ir_path: Path) -> dict[str, int]:
    counts = {k: 0 for k in IR_METRIC_NAMES}
    for line in ir_path.read_text().splitlines():
        m = IR_METRIC_RE.match(line)
        if m:
            counts[m.group(1)] += 1
    return counts


def parse_nbody_energies(text: str) -> tuple[float, float]:
    vals = [float(x) for x in FLOAT_RE.findall(text)]
    if len(vals) < 2:
        raise AssertionError(f"expected 2 energy floats, got {text!r}")
    return vals[0], vals[1]


def check_wasm_live_allocs_exact(
    wasm_path: Path, wat_path: Path, expected_stdout: str
) -> int:
    proc = subprocess.run(
        [
            "wasmtime",
            "run",
            "--preload",
            f"bench={wasm_path}",
            "--invoke",
            "check",
            str(wat_path),
        ],
        cwd=ROOT,
        text=True,
        capture_output=True,
        check=True,
    )
    out = proc.stdout.strip()
    if out.endswith("\n0"):
        guest = out[:-2].strip()
        live = 0
    elif expected_stdout and out.startswith(expected_stdout):
        tail = out[len(expected_stdout) :].strip()
        guest = expected_stdout
        live = int(tail)
    elif out == "0":
        guest = ""
        live = 0
    else:
        raise AssertionError(
            f"unexpected live_allocs output for {wasm_path.name}: stdout={out!r}, expected_prefix={expected_stdout!r}"
        )
    if expected_stdout and guest != expected_stdout:
        raise AssertionError(
            f"guest stdout mismatch for {wasm_path.name}: {guest!r} != {expected_stdout!r}"
        )
    return live


def build_native_leak_gate(src_gob: Path, out_bin: Path, tmp_gob: Path) -> None:
    text = src_gob.read_text()
    marker = "fn main() with(Console) {"
    if marker not in text:
        raise ValueError(f"missing `{marker}` in {src_gob}")
    use_lines: list[str] = []
    rest_lines: list[str] = []
    for line in text.splitlines():
        if not rest_lines and (line.startswith("use ") or line.strip() == ""):
            use_lines.append(line)
        else:
            rest_lines.append(line)
    body = "\n".join(rest_lines).replace(marker, "fn bench_entry() with(Console) {", 1)
    wrapped = (
        "\n".join(use_lines)
        + '\nextern "C" {\n  fn gob_alloc_telemetry_enabled() -> i32;\n  fn gob_get_live_allocs() -> i64;\n}\n\n'
        + body
        + """
fn main() with(Console, Ffi) {
  let en = gob_alloc_telemetry_enabled();
  let before = gob_get_live_allocs();
  bench_entry();
  let after = gob_get_live_allocs();
  Console::println("\\nTELEMETRY={en} LIVE_DELTA={after - before}");
}
"""
    )
    tmp_gob.write_text(wrapped)
    run(
        [str(GOB_BIN), "build", "--target", "native", str(tmp_gob), "-o", str(out_bin)],
        env={"GOBLN_RUNTIME_LIB": str(RUNTIME_TELEMETRY_LIB)},
    )


def stripped_size(path: Path, scratch_copy: Path) -> int | None:
    if not shutil.which("strip"):
        return None
    shutil.copy2(path, scratch_copy)
    run(["strip", str(scratch_copy)])
    return scratch_copy.stat().st_size


def main() -> int:
    parser = argparse.ArgumentParser(description="Gobln P1 benchmark harness")
    parser.add_argument(
        "--output-prefix",
        default="p1_baseline",
        help="Filename prefix under bench/results/ (default: p1_baseline)",
    )
    args = parser.parse_args()
    BUILD_DIR.mkdir(parents=True, exist_ok=True)
    RESULTS_DIR.mkdir(parents=True, exist_ok=True)
    wat_path = BUILD_DIR / "live_check.wat"
    wat_path.write_text(LIVE_CHECK_WAT)

    print(
        "==> Building release gob, gobln-runtime (default + alloc-telemetry), and Rust baseline..."
    )
    run(["cargo", "build", "--offline", "--release", "-p", "gobln-runtime", "--quiet"])
    run(
        [
            "cargo",
            "build",
            "--offline",
            "--release",
            "-p",
            "gobln-runtime",
            "--features",
            "alloc-telemetry",
            "--target-dir",
            str(RUNTIME_TELEMETRY_TARGET),
            "--quiet",
        ]
    )
    run(
        [
            "cargo",
            "build",
            "--offline",
            "--release",
            "-p",
            "gobln-cli",
            "--bin",
            "gob",
            "--quiet",
        ]
    )
    BUILD_DIR.mkdir(parents=True, exist_ok=True)
    for w in WORKLOADS:
        name = w["name"]
        run(
            [
                "rustc",
                "--edition=2024",
                "-C",
                "opt-level=3",
                str(BENCH_DIR / name / "rust.rs"),
                "-o",
                str(BUILD_DIR / f"{name}_rust"),
            ]
        )

    env_meta = {
        "date": dt.date.today().isoformat(),
        "git_head": first_line(["git", "rev-parse", "--short", "HEAD"]),
        "cpu": cpu_model(),
        "nproc": os.cpu_count(),
        "os": first_line(["uname", "-srm"]),
        "rustc": first_line(["rustc", "--version"]),
        "wasmtime": first_line(["wasmtime", "--version"]),
        "llvm_opt": " ".join(
            line.strip()
            for line in subprocess.check_output(
                ["opt", "--version"], text=True
            ).splitlines()
            if "LLVM version" in line or "Host CPU" in line
        ),
        "hyperfine": first_line(["hyperfine", "--version"]),
        "gob_native_flags": "gob build --target native --opt-level O3 (default non-telemetry release libgobln_runtime.a; Phase A links --features alloc-telemetry)",
        "gob_wasm_flags": "gob build --target wasi + wasmtime compile (.cwasm)",
        "rust_flags": "rustc --edition=2024 -C opt-level=3",
        "cwasm_runner": "wasmtime run --allow-precompiled <file>.cwasm (includes subprocess + engine startup)",
    }

    print(
        "==> Building Gobln workloads (.wasm, .cwasm, native) + collecting post-opt IR..."
    )
    ir_metrics: dict[str, dict[str, int]] = {}
    sizes: dict[str, dict[str, int | None]] = {}
    for w in WORKLOADS:
        name = w["name"]
        src = BENCH_DIR / name / "gob.gob"
        wasm_p = BUILD_DIR / f"{name}.wasm"
        cwasm_p = BUILD_DIR / f"{name}.cwasm"
        ir_p = BUILD_DIR / f"{name}.ir"
        nat_p = BUILD_DIR / f"{name}_native"
        rust_p = BUILD_DIR / f"{name}_rust"

        ir_proc = run(
            [
                str(GOB_BIN),
                "build",
                "--target",
                "wasi",
                "--emit-ir",
                str(src),
                "-o",
                str(wasm_p),
            ],
            capture=True,
        )
        ir_p.write_text(ir_proc.stdout)
        ir_metrics[name] = count_ir_metrics(ir_p)

        run(["wasmtime", "compile", str(wasm_p), "-o", str(cwasm_p)])
        run(
            [
                str(GOB_BIN),
                "build",
                "--target",
                "native",
                "--opt-level",
                "O3",
                str(src),
                "-o",
                str(nat_p),
            ],
            env={"GOBLN_RUNTIME_LIB": str(RUNTIME_LIB)},
        )

        sizes[name] = {
            "wasm_bytes": wasm_p.stat().st_size,
            "cwasm_bytes": cwasm_p.stat().st_size,
            "native_bytes": nat_p.stat().st_size,
            "native_stripped_bytes": stripped_size(
                nat_p, BUILD_DIR / f"{name}_native.stripped"
            ),
            "rust_bytes": rust_p.stat().st_size,
            "rust_stripped_bytes": stripped_size(
                rust_p, BUILD_DIR / f"{name}_rust.stripped"
            ),
        }

    # Build nbody N=1000 smoke artifacts for fast pre-timing leak check.
    nbody_smoke_gob = BUILD_DIR / "nbody_smoke.gob"
    nbody_smoke_gob.write_text(
        (BENCH_DIR / "nbody" / "gob.gob")
        .read_text()
        .replace("const STEPS: i64 = 50000000i64;", "const STEPS: i64 = 1000i64;")
    )
    nbody_smoke_wasm = BUILD_DIR / "nbody_smoke.wasm"
    nbody_smoke_cwasm = BUILD_DIR / "nbody_smoke.cwasm"
    nbody_smoke_nat = BUILD_DIR / "nbody_smoke_native"
    run(
        [
            str(GOB_BIN),
            "build",
            "--target",
            "wasi",
            str(nbody_smoke_gob),
            "-o",
            str(nbody_smoke_wasm),
        ]
    )
    run(["wasmtime", "compile", str(nbody_smoke_wasm), "-o", str(nbody_smoke_cwasm)])
    run(
        [
            str(GOB_BIN),
            "build",
            "--target",
            "native",
            "--opt-level",
            "O3",
            str(nbody_smoke_gob),
            "-o",
            str(nbody_smoke_nat),
        ],
        env={"GOBLN_RUNTIME_LIB": str(RUNTIME_LIB)},
    )

    print("==> Phase A: Correctness & live_allocs == 0 gate...")
    leak_results: dict[str, dict[str, str | int]] = {}
    for w in WORKLOADS:
        name = w["name"]
        if w["kind"] == "nbody":
            gate_src = nbody_smoke_gob
            gate_wasm = nbody_smoke_wasm
            gate_cwasm = nbody_smoke_cwasm
            gate_nat = nbody_smoke_nat
            rust_cmd = [str(BUILD_DIR / "nbody_rust"), "1000"]
        else:
            gate_src = BENCH_DIR / name / "gob.gob"
            gate_wasm = BUILD_DIR / f"{name}.wasm"
            gate_cwasm = BUILD_DIR / f"{name}.cwasm"
            gate_nat = BUILD_DIR / f"{name}_native"
            rust_cmd = [str(BUILD_DIR / f"{name}_rust")]

        out_wasm = run(
            ["wasmtime", "run", "--allow-precompiled", str(gate_cwasm)], capture=True
        ).stdout.strip()
        out_nat = run([str(gate_nat)], capture=True).stdout.strip()
        out_rust = run(rust_cmd, capture=True).stdout.strip()

        if w["kind"] == "nbody":
            ew0, ew1 = parse_nbody_energies(out_wasm)
            en0, en1 = parse_nbody_energies(out_nat)
            er0, er1 = parse_nbody_energies(out_rust)
            for label, a, b in [
                ("wasm vs rust e0", ew0, er0),
                ("wasm vs rust e1", ew1, er1),
                ("native vs rust e0", en0, er0),
                ("native vs rust e1", en1, er1),
            ]:
                if abs(a - b) > 1e-9:
                    raise AssertionError(f"nbody smoke mismatch ({label}): {a} vs {b}")
        else:
            if not (out_wasm == out_nat == out_rust):
                raise AssertionError(
                    f"{name} stdout mismatch: wasm={out_wasm!r}, native={out_nat!r}, rust={out_rust!r}"
                )

        wasm_live = check_wasm_live_allocs_exact(gate_wasm, wat_path, out_wasm)

        nat_gate_bin = BUILD_DIR / f"{name}_native_gate"
        nat_gate_gob = BUILD_DIR / f"{name}_gate.gob"
        build_native_leak_gate(gate_src, nat_gate_bin, nat_gate_gob)
        nat_gate_out = run([str(nat_gate_bin)], capture=True).stdout
        m = re.search(r"TELEMETRY=(\d+)\s+LIVE_DELTA=(-?\d+)", nat_gate_out)
        if not m:
            raise AssertionError(
                f"missing TELEMETRY/LIVE_DELTA for {name}: {nat_gate_out!r}"
            )
        if int(m.group(1)) != 1:
            raise AssertionError(
                f"Phase A native gate ran WITHOUT alloc-telemetry for {name}: {nat_gate_out!r}"
            )
        nat_live = int(m.group(2))

        if wasm_live != 0 or nat_live != 0:
            raise AssertionError(
                f"LEAK DETECTED in {name}: wasm_live={wasm_live}, native_live={nat_live}"
            )

        leak_results[name] = {
            "checksum": out_rust.replace("\n", " / "),
            "wasm_live_allocs": wasm_live,
            "native_live_allocs_delta": nat_live,
            "rust_live_allocs": "N/A (Drop)",
        }
        print(
            f"    {name:12s} OK  checksum={leak_results[name]['checksum']}  wasm_live={wasm_live}  native_delta={nat_live}"
        )

    print("==> Phase B: hyperfine timing...")
    timings: dict[str, dict[str, dict[str, float]]] = {}
    full_checksums: dict[str, str] = {}
    for w in WORKLOADS:
        name = w["name"]
        cwasm_p = BUILD_DIR / f"{name}.cwasm"
        nat_p = BUILD_DIR / f"{name}_native"
        rust_p = BUILD_DIR / f"{name}_rust"
        hf_json = BUILD_DIR / f"hf_{name}.json"

        # Verify full nbody (N=50M) checksum once before/during reporting.
        if w["kind"] == "nbody":
            exp0, exp1 = w["expected"]
            for tname, cmd in [
                ("wasm", ["wasmtime", "run", "--allow-precompiled", str(cwasm_p)]),
                ("native", [str(nat_p)]),
                ("rust", [str(rust_p)]),
            ]:
                out = run(cmd, capture=True).stdout.strip()
                e0, e1 = parse_nbody_energies(out)
                if abs(e0 - exp0) > 1e-9 or abs(e1 - exp1) > 1e-9:
                    raise AssertionError(
                        f"nbody full mismatch ({tname}): got ({e0}, {e1}), expected ({exp0}, {exp1})"
                    )
            full_checksums[name] = f"{exp0:.9f} / {exp1:.9f}"
        else:
            full_checksums[name] = str(leak_results[name]["checksum"])

        cmd_cwasm = f"wasmtime run --allow-precompiled {cwasm_p}"
        cmd_nat = str(nat_p)
        cmd_rust = str(rust_p)

        print(
            f"    hyperfine {name} ({w['params']}, warmup={w['warmup']}, runs={w['runs']})..."
        )
        run(
            [
                "hyperfine",
                "--style",
                "basic",
                "--warmup",
                str(w["warmup"]),
                "--runs",
                str(w["runs"]),
                "--export-json",
                str(hf_json),
                "--command-name",
                "gobln_cwasm",
                cmd_cwasm,
                "--command-name",
                "gobln_native",
                cmd_nat,
                "--command-name",
                "rust_aos",
                cmd_rust,
            ]
        )
        data = json.loads(hf_json.read_text())
        by_target: dict[str, dict[str, float]] = {}
        for res in data["results"]:
            if data.get("schema_version") == 2 and "summary" in res:
                key = res["name"]
                tw = res["summary"]["time_wall_clock"]
                entry = {
                    "mean_ms": tw["mean"] * 1000.0,
                    "stddev_ms": (tw.get("stddev") or 0.0) * 1000.0,
                    "min_ms": tw["min"] * 1000.0,
                    "max_ms": tw["max"] * 1000.0,
                }
                rss = res["summary"].get("memory_peak_resident")
                if rss:
                    entry["peak_rss_mib"] = rss["mean"] / (1024.0 * 1024.0)
                by_target[key] = entry
            else:
                key = res["command"]
                by_target[key] = {
                    "mean_ms": res["mean"] * 1000.0,
                    "stddev_ms": (res.get("stddev") or 0.0) * 1000.0,
                    "min_ms": res["min"] * 1000.0,
                    "max_ms": res["max"] * 1000.0,
                }
        rust_mean = by_target["rust_aos"]["mean_ms"]
        for stats in by_target.values():
            stats["ratio_vs_rust"] = (
                stats["mean_ms"] / rust_mean if rust_mean > 0 else 0.0
            )
        timings[name] = by_target

    stamp = dt.date.today().strftime("%Y%m%d")
    summary = {
        "env": env_meta,
        "workloads": {
            w["name"]: {
                "params": w["params"],
                "warmup": w["warmup"],
                "runs": w["runs"],
                "checksum": full_checksums[w["name"]],
            }
            for w in WORKLOADS
        },
        "ir_metrics": ir_metrics,
        "sizes": sizes,
        "leak_gate": leak_results,
        "timings": timings,
    }
    json_out = RESULTS_DIR / f"{args.output_prefix}_{stamp}.json"
    md_out = RESULTS_DIR / f"{args.output_prefix}_{stamp}.md"
    json_out.write_text(json.dumps(summary, indent=2) + "\n")

    lines = [
        f"# Gobln P1 Baseline Benchmark Results ({env_meta['date']})",
        "",
        "## Environment & Compiler Flags",
        "",
        f"- **Git HEAD:** `{env_meta['git_head']}`",
        f"- **CPU:** `{env_meta['cpu']}` ({env_meta['nproc']} threads)",
        f"- **OS:** `{env_meta['os']}`",
        f"- **rustc:** `{env_meta['rustc']}`",
        f"- **wasmtime:** `{env_meta['wasmtime']}`",
        f"- **LLVM / opt:** `{env_meta['llvm_opt']}`",
        f"- **hyperfine:** `{env_meta['hyperfine']}`",
        f"- **Gobln Wasm:** `{env_meta['gob_wasm_flags']}`",
        f"- **Gobln Native:** `{env_meta['gob_native_flags']}`",
        f"- **Rust:** `{env_meta['rust_flags']}`",
        f"- **`.cwasm` runner:** `{env_meta['cwasm_runner']}`",
        "",
        "## Baseline Summary Table",
        "",
        "| Workload | Params | Target | Mean ms ± Stddev | Min..Max ms | vs Rust | StructNew | EnumNew | CallIndirect | RcInc / RcDec | Size (KB) | live_allocs |",
        "| :--- | :--- | :--- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | :---: |",
    ]
    for w in WORKLOADS:
        name = w["name"]
        irm = ir_metrics[name]
        sz = sizes[name]
        lk = leak_results[name]
        for tkey, tlabel in [
            ("gobln_cwasm", "Gobln `.cwasm`"),
            ("gobln_native", "Gobln Native"),
            ("rust_aos", "Rust AoS"),
        ]:
            st = timings[name][tkey]
            if tkey == "gobln_cwasm":
                sz_str = f"{sz['cwasm_bytes'] / 1024:.1f} (`.wasm`: {sz['wasm_bytes'] / 1024:.1f})"
                live_str = str(lk["wasm_live_allocs"])
                ir_cols = f"{irm['StructNew']} | {irm['EnumNew']} | {irm['CallIndirect']} | {irm['RcInc']} / {irm['RcDec']}"
            elif tkey == "gobln_native":
                ns = sz["native_stripped_bytes"]
                sz_str = f"{sz['native_bytes'] / 1024:.1f}" + (
                    f" (strip: {ns / 1024:.1f})" if ns is not None else ""
                )
                live_str = f"{lk['native_live_allocs_delta']} (delta)"
                ir_cols = f"{irm['StructNew']} | {irm['EnumNew']} | {irm['CallIndirect']} | {irm['RcInc']} / {irm['RcDec']}"
            else:
                rs = sz["rust_stripped_bytes"]
                sz_str = f"{sz['rust_bytes'] / 1024:.1f}" + (
                    f" (strip: {rs / 1024:.1f})" if rs is not None else ""
                )
                live_str = "N/A (Drop)"
                ir_cols = "- | - | - | -"
            lines.append(
                f"| `{name}` | `{w['params']}` | {tlabel} | {st['mean_ms']:.2f} ± {st['stddev_ms']:.2f} | "
                f"{st['min_ms']:.2f}..{st['max_ms']:.2f} | {st['ratio_vs_rust']:.2f}x | "
                f"{ir_cols} | {sz_str} | {live_str} |"
            )

    lines += [
        "",
        "## Checksums Verified",
        "",
    ]
    for w in WORKLOADS:
        name = w["name"]
        lines.append(f"- `{name}` ({w['params']}): `{full_checksums[name]}`")

    lines += [
        "",
        "## Notes",
        "",
        "- Plain `wasmtime run --allow-precompiled` works directly because unused `gobln_host` imports are pruned for pure + `Console` workloads.",
        "- `.cwasm` timings include subprocess and Wasmtime engine startup overhead (~1–5 ms per run); workload parameters (`REPEAT=10`, `ROUNDS=2000`, `STEPS=50000000`) keep steady-state execution well above startup noise.",
        "- `live_allocs` checks run in Phase A (untimed): Core Wasm invokes exported `main` + `__gob_live_allocs` via `wasmtime --preload`; Native LLVM wraps `bench_entry()` with `gob_get_live_allocs()`. `nbody` leak gate uses `STEPS=1000` (identical loop structure); full `STEPS=50000000` energy checksums are verified separately.",
        "- `Gobln Native` links release `libgobln_runtime.a` explicitly via `GOBLN_RUNTIME_LIB` (avoiding `target/debug/libgobln_runtime.a` precedence in `crates/gobln-cli/src/native.rs`).",
        "- `Gobln` Wasm `Console.println` writes without a trailing newline in piped output; stdout comparisons strip whitespace cleanly.",
        "- No hand-tuned SoA, SIMD, or `unsafe` is used in either Gobln or Rust.",
    ]
    md_out.write_text("\n".join(lines) + "\n")
    print(f"==> Wrote {json_out.relative_to(ROOT)} and {md_out.relative_to(ROOT)}")
    print("\n" + "\n".join(lines))
    return 0


if __name__ == "__main__":
    sys.exit(main())
