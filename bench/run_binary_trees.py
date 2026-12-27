#!/usr/bin/env python3
"""Cross-language recursive-enum `binary_trees` benchmark harness.

Compares pure recursive algebraic trees (NO Arena[T], NO Vec-index pool, NO bump allocator):
  1. Gobln Native LLVM (`OptLevel::O2`, release `libgobln_runtime.a`)
  2. Gobln Core Wasm (`.cwasm` via `wasmtime run --allow-precompiled`)
  3. Rust (`Box<Tree>`, `-C opt-level=2`)
  4. Rust (`Box<Tree>`, `-C opt-level=3`)
  5. OCaml (`ocamlopt -O2`, logs `flambda` status)
  6. Koka (`koka -O2`, stages `binary-trees.kk` for Koka's `_` -> `/` module rule)

Verifies byte-identical stdout across every available target, times with `hyperfine`,
and writes `bench/results/binary_trees_compare_<short_sha>.{json,md}`.
"""

from __future__ import annotations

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
BUILD_DIR = BENCH_DIR / "build" / "binary_trees"
RESULTS_DIR = BENCH_DIR / "results"

GOB_SRC = BENCH_DIR / "gob" / "binary_trees.gob"
RUST_SRC = BENCH_DIR / "rust" / "src" / "bin" / "binary_trees.rs"
OCAML_SRC = BENCH_DIR / "ocaml" / "binary_trees.ml"
KOKA_SRC = BENCH_DIR / "koka" / "binary_trees.kk"

GOB_BIN = ROOT / "target" / "release" / "gob"
RUNTIME_LIB = ROOT / "target" / "release" / "libgobln_runtime.a"

MIN_DEPTH = 4
MAX_DEPTH = 18
WARMUP = 1
RUNS = 5

ANSI_RE = re.compile(r"\x1b\[[0-9;?]*[A-Za-z]")


def run(cmd: list[str], *, env: dict[str, str] | None = None, capture: bool = False) -> subprocess.CompletedProcess[str]:
    merged = os.environ.copy()
    if env:
        merged.update(env)
    return subprocess.run(cmd, cwd=ROOT, env=merged, text=True, capture_output=capture, check=True)


def first_line(cmd: list[str]) -> str:
    try:
        out = subprocess.check_output(cmd, text=True, stderr=subprocess.STDOUT)
        out = ANSI_RE.sub("", out).strip()
        return out.splitlines()[0] if out else "unknown"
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


def ocaml_flambda_status() -> str:
    try:
        out = subprocess.check_output(["ocamlopt", "-config"], text=True, stderr=subprocess.STDOUT)
        for line in out.splitlines():
            if line.startswith("flambda:"):
                return line.split(":", 1)[1].strip()
    except Exception:
        pass
    return "unknown"


def expected_output_check(stdout: str, label: str) -> None:
    lines = stdout.splitlines()
    if len(lines) < 3:
        raise AssertionError(f"[{label}] unexpectedly short output:\n{stdout!r}")
    if not lines[0].startswith(f"stretch tree of depth {MAX_DEPTH + 1}\t check: "):
        raise AssertionError(f"[{label}] bad stretch line: {lines[0]!r}")
    if not lines[-1].startswith(f"long lived tree of depth {MAX_DEPTH}\t check: "):
        raise AssertionError(f"[{label}] bad long-lived line: {lines[-1]!r}")


def main() -> int:
    BUILD_DIR.mkdir(parents=True, exist_ok=True)
    RESULTS_DIR.mkdir(parents=True, exist_ok=True)
    short_sha = first_line(["git", "rev-parse", "--short", "HEAD"])
    flambda = ocaml_flambda_status()

    print("==> Building release gob and telemetry-free gobln-runtime...")
    run(["cargo", "build", "--offline", "--release", "-p", "gobln-runtime", "--quiet"])
    run(["cargo", "build", "--offline", "--release", "-p", "gobln-cli", "--bin", "gob", "--quiet"])

    targets: list[tuple[str, str, list[str], Path, str]] = []
    skipped: list[tuple[str, str]] = []

    # 1. Gobln Native (O2)
    gob_nat = BUILD_DIR / "bt_gob_native"
    run(
        [str(GOB_BIN), "build", "--target", "native", str(GOB_SRC), "-o", str(gob_nat)],
        env={"GOBLN_RUNTIME_LIB": str(RUNTIME_LIB)},
    )
    targets.append(("gobln_native", "Gobln Native (O2)", [str(gob_nat)], gob_nat, "recursive `enum Tree`, Perceus RC"))

    # 2. Gobln Core Wasm (.cwasm)
    if shutil.which("wasmtime"):
        gob_wasm = BUILD_DIR / "bt_gob.wasm"
        gob_cwasm = BUILD_DIR / "bt_gob.cwasm"
        run([str(GOB_BIN), "build", "--target", "wasi", str(GOB_SRC), "-o", str(gob_wasm)])
        run(["wasmtime", "compile", str(gob_wasm), "-o", str(gob_cwasm)])
        targets.append((
            "gobln_cwasm",
            "Gobln `.cwasm`",
            ["wasmtime", "run", "--allow-precompiled", str(gob_cwasm)],
            gob_cwasm,
            f"WASI + `wasmtime compile` (`.wasm`: {gob_wasm.stat().st_size} B)",
        ))
    else:
        skipped.append(("gobln_cwasm", "wasmtime not installed"))

    # 3 & 4. Rust (Box<Tree>) at O2 and O3
    if shutil.which("rustc"):
        rust_o2 = BUILD_DIR / "bt_rust_o2"
        rust_o3 = BUILD_DIR / "bt_rust_o3"
        run(["rustc", "--edition=2024", "-C", "opt-level=2", str(RUST_SRC), "-o", str(rust_o2)])
        run(["rustc", "--edition=2024", "-C", "opt-level=3", str(RUST_SRC), "-o", str(rust_o3)])
        targets.append(("rust_o2", "Rust `Box` (O2)", [str(rust_o2)], rust_o2, "`-C opt-level=2`, `black_box(MAX_DEPTH)`"))
        targets.append(("rust_o3", "Rust `Box` (O3)", [str(rust_o3)], rust_o3, "`-C opt-level=3`, `black_box(MAX_DEPTH)`"))
    else:
        skipped.append(("rust", "rustc not installed"))

    # 5. OCaml
    if shutil.which("ocamlopt"):
        ocaml_bin = BUILD_DIR / "bt_ocaml"
        run(["ocamlopt", "-O2", "-o", str(ocaml_bin), str(OCAML_SRC)])
        targets.append((
            "ocaml",
            "OCaml (`-O2`)",
            [str(ocaml_bin)],
            ocaml_bin,
            f"`flambda: {flambda}`, tracing GC minor/major heap",
        ))
    else:
        skipped.append(("ocaml", "ocamlopt not installed"))

    # 6. Koka
    if shutil.which("koka"):
        koka_stage = BUILD_DIR / "koka-src"
        koka_build = BUILD_DIR / "koka-build"
        koka_stage.mkdir(parents=True, exist_ok=True)
        koka_build.mkdir(parents=True, exist_ok=True)
        staged = koka_stage / "binary-trees.kk"
        shutil.copy2(KOKA_SRC, staged)
        koka_bin = BUILD_DIR / "bt_koka"
        run(["koka", "-O2", f"-i{koka_stage}", f"--builddir={koka_build}", "-o", str(koka_bin), str(staged)])
        targets.append(("koka", "Koka (`-O2`)", [str(koka_bin)], koka_bin, "Perceus RC + `kklib`/`mimalloc`"))
    else:
        skipped.append(("koka", "koka not installed"))

    print("==> Verifying byte-identical stdout across all targets...")
    ref_out: str | None = None
    ref_label = ""
    for key, label, cmd, _, _ in targets:
        proc = run(cmd, capture=True)
        expected_output_check(proc.stdout, label)
        if ref_out is None:
            ref_out = proc.stdout
            ref_label = label
        elif proc.stdout != ref_out:
            raise AssertionError(
                f"stdout mismatch between {label} and {ref_label}:\n--- {ref_label} ---\n{ref_out!r}\n--- {label} ---\n{proc.stdout!r}"
            )
    assert ref_out is not None
    print(ref_out.rstrip())

    if not shutil.which("hyperfine"):
        print("NOTE: hyperfine not installed; stdout parity verified, skipping timing run.")
        return 0

    print(f"==> Timing {len(targets)} targets with hyperfine (warmup={WARMUP}, runs={RUNS})...")
    timings: dict[str, dict[str, object]] = {}
    for key, label, cmd, artifact, note in targets:
        hf_json = BUILD_DIR / f"hf_{key}.json"
        cmd_str = " ".join(cmd)
        run([
            "hyperfine",
            "--warmup", str(WARMUP),
            "--runs", str(RUNS),
            "--export-json", str(hf_json),
            cmd_str,
        ])
        res = json.loads(hf_json.read_text())["results"][0]
        if "summary" in res and "time_wall_clock" in res["summary"]:
            tw = res["summary"]["time_wall_clock"]
            mem = res["summary"].get("memory_peak_resident")
            runs_ms = [m["time_wall_clock"]["value"] * 1000.0 for m in res["measurements"]]
            peak_rss_mib = (mem["median"] / (1024.0 * 1024.0)) if mem else None
            mean_ms = tw["mean"] * 1000.0
            stddev_ms = (tw["stddev"] or 0.0) * 1000.0
            median_ms = tw["median"] * 1000.0
            min_ms = tw["min"] * 1000.0
            max_ms = tw["max"] * 1000.0
        else:
            mean_ms = res["mean"] * 1000.0
            stddev_ms = (res["stddev"] or 0.0) * 1000.0
            median_ms = res["median"] * 1000.0
            min_ms = res["min"] * 1000.0
            max_ms = res["max"] * 1000.0
            runs_ms = [t * 1000.0 for t in res["times"]]
            peak_rss_mib = None
        timings[key] = {
            "label": label,
            "mean_ms": mean_ms,
            "stddev_ms": stddev_ms,
            "median_ms": median_ms,
            "min_ms": min_ms,
            "max_ms": max_ms,
            "runs_ms": runs_ms,
            "peak_rss_mib": peak_rss_mib,
            "artifact_bytes": artifact.stat().st_size,
            "note": note,
        }

    rust_o2_med = timings["rust_o2"]["median_ms"] if "rust_o2" in timings else None
    rust_o3_med = timings["rust_o3"]["median_ms"] if "rust_o3" in timings else None
    gob_nat_med = timings["gobln_native"]["median_ms"]

    env_meta = {
        "date": dt.date.today().isoformat(),
        "git_head": short_sha,
        "cpu": cpu_model(),
        "nproc": os.cpu_count(),
        "os": first_line(["uname", "-srm"]),
        "rustc": first_line(["rustc", "--version"]),
        "ocamlopt": first_line(["ocamlopt", "-version"]),
        "ocaml_flambda": flambda,
        "koka": first_line(["koka", "--version"]),
        "wasmtime": first_line(["wasmtime", "--version"]),
        "hyperfine": first_line(["hyperfine", "--version"]),
        "min_depth": MIN_DEPTH,
        "max_depth": MAX_DEPTH,
        "warmup": WARMUP,
        "runs": RUNS,
    }

    summary = {
        "env": env_meta,
        "stdout": ref_out,
        "timings": timings,
        "skipped": skipped,
    }
    json_out = RESULTS_DIR / f"binary_trees_compare_{short_sha}.json"
    md_out = RESULTS_DIR / f"binary_trees_compare_{short_sha}.md"
    json_out.write_text(json.dumps(summary, indent=2) + "\n")

    lines = [
        f"# `binary_trees` (Recursive `enum`, `MIN_DEPTH={MIN_DEPTH}`, `MAX_DEPTH={MAX_DEPTH}`) Comparison (`{short_sha}`)",
        "",
        f"- **Commit:** `{short_sha}`",
        f"- **Host:** `{env_meta['cpu']}` ({env_meta['nproc']}T), `{env_meta['os']}`",
        f"- **Toolchains:** `gob` release (telemetry-free `libgobln_runtime.a`), `{env_meta['rustc']}`, `ocamlopt {env_meta['ocamlopt']}` (`flambda: {flambda}`), `{env_meta['koka']}`, `{env_meta['wasmtime']}`, `{env_meta['hyperfine']}`",
        f"- **Protocol:** byte-identical stdout verified across all targets → `hyperfine --warmup {WARMUP} --runs {RUNS}`",
        "",
        "## Timing Table",
        "",
        "| Target | Median (ms) | Mean ± Stddev (ms) | Min..Max (ms) | Peak RSS (MiB) | vs Rust O2 | vs Rust O3 | vs Gobln Native | Artifact | Notes |",
        "| :--- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | :--- |",
    ]
    for key, _, _, _, _ in targets:
        t = timings[key]
        med = float(t["median_ms"])
        rss = f"{float(t['peak_rss_mib']):.1f}" if t.get("peak_rss_mib") is not None else "-"
        r2 = f"{med / float(rust_o2_med):.2f}x" if rust_o2_med else "-"
        r3 = f"{med / float(rust_o3_med):.2f}x" if rust_o3_med else "-"
        rg = f"{med / float(gob_nat_med):.2f}x"
        lines.append(
            f"| **{t['label']}** | **{med:.2f}** | {float(t['mean_ms']):.2f} ± {float(t['stddev_ms']):.2f} | "
            f"{float(t['min_ms']):.2f}..{float(t['max_ms']):.2f} | {rss} | {r2} | {r3} | {rg} | "
            f"`{int(t['artifact_bytes']):,} B` | {t['note']} |"
        )
    if skipped:
        lines += ["", "## Skipped Targets", ""]
        for k, reason in skipped:
            lines.append(f"- `{k}`: {reason}")
    lines += [
        "",
        "## Methodology & Fairness Notes",
        "",
        "- Every implementation uses a **pure recursive algebraic tree** (`enum Tree { Leaf, Node(Tree, Tree) }`, `check(make(d)) == 2^(d+1) - 1`). No `Arena[T]`, `Vec`-index pool, or custom bump allocator is used.",
        "- Gobln Native uses `OptLevel::O2` with system `malloc`/`free` (no arena, no tracing GC, Perceus RC). Koka bundles `mimalloc` + Perceus RC. OCaml uses a tracing generational minor heap (`flambda: false`). Rust uses `Box<Tree>` (system allocator, deterministic `Drop`).",
        "- Stdout uses exact CLBG tab-separated lines and was verified byte-for-byte identical across all targets.",
        "",
        "## Verified Stdout",
        "",
        "```text",
        ref_out.rstrip(),
        "```",
    ]
    md_out.write_text("\n".join(lines) + "\n")
    print(f"==> Wrote {json_out.relative_to(ROOT)} and {md_out.relative_to(ROOT)}")
    print("\n" + "\n".join(lines))
    return 0


if __name__ == "__main__":
    sys.exit(main())
