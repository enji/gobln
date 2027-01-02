#!/usr/bin/env python3
"""Gobln vs. Rust benchmark harness for `sieve`, `spectral_norm`, `fannkuch_redux`, `nqueen`, and `combined_soa`.

Compares available toolchains for each benchmark:
  - Gobln Native LLVM (`OptLevel::O2` default; `O3` + `native` for `combined_soa`, telemetry-free `libgobln_runtime.a`)
  - Gobln Core Wasm (`.cwasm` via `wasmtime run --allow-precompiled`, plus standalone `.wasm` size)
  - Rust (`-C opt-level=2` matching Gobln O2, and `-C opt-level=3` reference; `-C opt-level=3 -C target-cpu=native` for `combined_soa`)

Verifies stdout parity across all variants before timing, runs 1 unrecorded
warm-up + 5 interleaved serial rounds with rotated start order, and writes
`bench/results/<bench>_compare_<short_sha>.{json,md}`.
"""

from __future__ import annotations

import argparse
import contextlib
import datetime as dt
import json
import os
import platform
import re
import resource
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
from dataclasses import dataclass
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
BENCH_DIR = ROOT / "bench"
RESULTS_DIR = BENCH_DIR / "results"
GOB_BIN = ROOT / "target" / "release" / "gob"
RUNTIME_LIB = ROOT / "target" / "release" / "libgobln_runtime.a"

ANSI_RE = re.compile(r"\x1b\[[0-9;?]*[A-Za-z]")


@dataclass(frozen=True)
class BenchSpec:
    name: str
    n_desc: str
    n_value: int
    gob_rel: str
    rust_rel: str
    notes: list[str]


SPECS: dict[str, BenchSpec] = {
    "sieve": BenchSpec(
        name="sieve",
        n_desc="N = 10_000_000",
        n_value=10_000_000,
        gob_rel="bench/sieve/gob.gob",
        rust_rel="bench/sieve/rust.rs",
        notes=[
            "Gobln uses immutable `Vec[u8]` (packed `elem_size = 1`, `1 B`/flag) updated functionally via `.set(j, 0u8)` and `step_by(p)` inside `fold`/`foldb` (Perceus FBIP).",
            "Rust uses safe mutable `Vec<u8>` (`1 B`/flag) with `black_box(N)`.",
        ],
    ),
    "spectral_norm": BenchSpec(
        name="spectral_norm",
        n_desc="N = 2000",
        n_value=2000,
        gob_rel="bench/spectral_norm/gob.gob",
        rust_rel="bench/spectral_norm/rust.rs",
        notes=[
            "Standard CLBG `spectral-norm` kernel (`10` pairs of `AtA` multiplies) printing 9 fractional digits (`float::format_fixed` / `{:.9}`).",
            "Gobln uses immutable `Vec[f64]` updated via `.set(i, s)` inside `fold` (Perceus FBIP) and `const N: usize = 2000`.",
            "Rust uses safe mutable `Vec<f64>` with `black_box(N)`.",
        ],
    ),
    "fannkuch_redux": BenchSpec(
        name="fannkuch_redux",
        n_desc="N = 10",
        n_value=10,
        gob_rel="bench/fannkuch_redux/gob.gob",
        rust_rel="bench/fannkuch_redux/rust.rs",
        notes=[
            "Standard CLBG `fannkuch-redux` permutation flip kernel (`N!` iterations) printing checksum and `Pfannkuchen(N)` max flips.",
            "Gobln uses immutable `Vec[i32]` updated functionally via `.set(...)` inside `fold`/`foldb` (Perceus FBIP); `perm1` is borrowed in `count_flips` and updated in `next_perm`.",
            "Rust uses safe mutable `Vec<i32>` with `black_box(N)`.",
        ],
    ),
    "nqueen": BenchSpec(
        name="nqueen",
        n_desc="N = 13",
        n_value=13,
        gob_rel="bench/nqueen/gob.gob",
        rust_rel="bench/nqueen/rust.rs",
        notes=[
            "Pure bitmask backtracking N-Queens kernel (zero heap allocation, no array indexing, no symmetry halving).",
            "Gobln uses `u64` bitmasks with `~avail + 1u64`, logical `>>`, and bounded `(0..remaining).foldb(...)` (100% total, no `with(Diverge)`).",
            "Rust uses `u64` bitmasks with `avail.wrapping_neg()` and `black_box(N)`.",
        ],
    ),
}


@dataclass(frozen=True)
class Variant:
    key: str
    label: str
    source_rel: str
    flags: str
    style: str
    cmd: list[str]
    artifact: Path
    wasm_bytes: int | None = None


def first_line(cmd: list[str]) -> str:
    try:
        out = subprocess.check_output(cmd, text=True, stderr=subprocess.STDOUT)
        out = ANSI_RE.sub("", out).strip()
        return out.splitlines()[0] if out else "unknown"
    except Exception:
        return "unknown"


def cpu_model() -> str:
    try:
        for line in Path("/proc/cpuinfo").read_text(encoding="utf-8").splitlines():
            if line.startswith("model name"):
                return line.split(":", 1)[1].strip()
    except OSError:
        pass
    return platform.processor() or "unknown"


def run_checked(
    cmd: list[str], *, env: dict[str, str] | None = None, capture: bool = False
) -> subprocess.CompletedProcess[str]:
    merged = os.environ.copy()
    if env:
        merged.update(env)
    return subprocess.run(
        cmd, cwd=ROOT, env=merged, text=True, capture_output=capture, check=True
    )


def run_timed(cmd: list[str]) -> tuple[float, str, bytes]:
    t0 = time.perf_counter()
    proc = subprocess.run(
        cmd, cwd=ROOT, stdout=subprocess.PIPE, stderr=subprocess.PIPE, check=True
    )
    elapsed_ms = (time.perf_counter() - t0) * 1000.0
    if proc.stderr:
        raise RuntimeError(
            f"unexpected stderr from {cmd}: {proc.stderr.decode('utf-8', 'replace')}"
        )
    return elapsed_ms, proc.stdout.decode("utf-8"), proc.stdout


def measure_peak_rss_kb(cmd: list[str]) -> int:
    pid = os.fork()
    if pid == 0:
        devnull = os.open(os.devnull, os.O_WRONLY)
        os.dup2(devnull, 1)
        os.dup2(devnull, 2)
        os.close(devnull)
        os.execvp(cmd[0], cmd)
    _, status, rusage = os.wait4(pid, 0)
    if not os.WIFEXITED(status) or os.WEXITSTATUS(status) != 0:
        raise RuntimeError(f"RSS pass failed for {cmd} with status {status}")
    return int(rusage.ru_maxrss)


def check_telemetry_free_runtime(runtime_lib: Path) -> str:
    if not runtime_lib.is_file():
        return "missing"
    if not shutil.which("objdump"):
        return "present (objdump unavailable)"
    try:
        out = subprocess.check_output(
            ["objdump", "-d", str(runtime_lib)],
            text=True,
            stderr=subprocess.DEVNULL,
        )
        m = re.search(r"<gob_alloc_telemetry_enabled>:\n((?:[^\n]*\n){1,4})", out)
        if m and "xor" in m.group(1) and "ret" in m.group(1):
            return "verified telemetry-free"
        return "present (check telemetry symbols manually)"
    except Exception:
        return "present"


def build_variants(
    spec: BenchSpec,
    build_dir: Path,
    gob_bin: Path,
    gob_env: dict[str, str],
) -> tuple[list[Variant], list[tuple[str, str]]]:
    variants: list[Variant] = []
    skipped: list[tuple[str, str]] = []
    bdir = build_dir / spec.name
    bdir.mkdir(parents=True, exist_ok=True)

    gob_src = ROOT / spec.gob_rel
    rust_src = ROOT / spec.rust_rel

    # 1. Gobln Native LLVM (O2)
    gob_nat = bdir / f"{spec.name}_gob_native"
    run_checked(
        [str(gob_bin), "build", "--target", "native", str(gob_src), "-o", str(gob_nat)],
        env=gob_env,
    )
    variants.append(
        Variant(
            key="gob_native_o2",
            label="Gobln Native (O2)",
            source_rel=spec.gob_rel,
            flags="gob build --target native (OptLevel::O2, telemetry-free libgobln_runtime.a)",
            style="immutable `Vec` + Perceus FBIP",
            cmd=[str(gob_nat)],
            artifact=gob_nat,
        )
    )

    # 2. Gobln Core Wasm (.cwasm via wasmtime compile)
    if shutil.which("wasmtime"):
        gob_wasm = bdir / f"{spec.name}_gob.wasm"
        gob_cwasm = bdir / f"{spec.name}_gob.cwasm"
        run_checked(
            [
                str(gob_bin),
                "build",
                "--target",
                "wasi",
                str(gob_src),
                "-o",
                str(gob_wasm),
            ],
            env=gob_env,
        )
        run_checked(["wasmtime", "compile", str(gob_wasm), "-o", str(gob_cwasm)])
        variants.append(
            Variant(
                key="gob_cwasm",
                label="Gobln `.cwasm`",
                source_rel=spec.gob_rel,
                flags="gob build --target wasi + wasmtime compile -> wasmtime run --allow-precompiled",
                style="immutable `Vec` + Perceus FBIP",
                cmd=["wasmtime", "run", "--allow-precompiled", str(gob_cwasm)],
                artifact=gob_cwasm,
                wasm_bytes=gob_wasm.stat().st_size,
            )
        )
    else:
        skipped.append(("gob_cwasm", "wasmtime not installed"))

    # 3 & 4. Rust (O2 matching Gobln, O3 reference)
    if shutil.which("rustc"):
        rust_o2 = bdir / f"{spec.name}_rust_o2"
        rust_o3 = bdir / f"{spec.name}_rust_o3"
        run_checked(
            [
                "rustc",
                "--edition=2024",
                "-C",
                "opt-level=2",
                str(rust_src),
                "-o",
                str(rust_o2),
            ]
        )
        run_checked(
            [
                "rustc",
                "--edition=2024",
                "-C",
                "opt-level=3",
                str(rust_src),
                "-o",
                str(rust_o3),
            ]
        )
        variants.append(
            Variant(
                key="rust_o2",
                label="Rust (O2)",
                source_rel=spec.rust_rel,
                flags="rustc --edition=2024 -C opt-level=2",
                style="safe mutable",
                cmd=[str(rust_o2)],
                artifact=rust_o2,
            )
        )
        variants.append(
            Variant(
                key="rust_o3",
                label="Rust (O3) _(ref)_",
                source_rel=spec.rust_rel,
                flags="rustc --edition=2024 -C opt-level=3",
                style="safe mutable (ref)",
                cmd=[str(rust_o3)],
                artifact=rust_o3,
            )
        )
    else:
        skipped.append(("rust", "rustc not installed"))

    return variants, skipped


def format_ratio(num: float, den: float | None) -> str:
    if not den or den <= 0:
        return "-"
    return f"{num / den:.2f}x"


def run_benchmark(
    spec: BenchSpec,
    build_dir: Path,
    gob_bin: Path,
    gob_bin_desc: str,
    rt_status: str,
    short_sha: str,
    env_info: dict[str, object],
    warmup: int,
    rounds: int,
) -> tuple[Path, Path]:
    print(f"\n==> [{spec.name}] Building variants ({spec.n_desc})...")
    gob_tmp = build_dir / "gob_tmp"
    gob_cache = build_dir / "gob_cache"
    gob_tmp.mkdir(parents=True, exist_ok=True)
    gob_cache.mkdir(parents=True, exist_ok=True)
    gob_env = {
        "TMPDIR": str(gob_tmp),
        "XDG_CACHE_HOME": str(gob_cache),
    }
    if RUNTIME_LIB.is_file():
        gob_env["GOBLN_RUNTIME_LIB"] = str(RUNTIME_LIB)

    variants, skipped = build_variants(spec, build_dir, gob_bin, gob_env)

    print(
        f"==> [{spec.name}] Verifying byte-identical stdout across {len(variants)} variants..."
    )
    ref_bytes: bytes | None = None
    ref_text = ""
    ref_label = ""
    for v in variants:
        _, out_text, out_bytes = run_timed(v.cmd)
        if ref_bytes is None:
            ref_bytes = out_bytes
            ref_text = out_text
            ref_label = v.label
        elif out_bytes != ref_bytes:
            raise AssertionError(
                f"[{spec.name}] stdout mismatch between {v.label} and {ref_label}:\n"
                f"  {ref_label}: {ref_bytes!r}\n"
                f"  {v.label}: {out_bytes!r}"
            )
    assert ref_bytes is not None
    print(f"    verified stdout: {ref_bytes!r}")

    print(
        f"==> [{spec.name}] Warmup ({warmup}) + {rounds} interleaved rotated rounds..."
    )
    for v in variants:
        for _ in range(warmup):
            run_timed(v.cmd)

    runs_ms: dict[str, list[float]] = {v.key: [] for v in variants}
    for r in range(rounds):
        order = variants[r % len(variants) :] + variants[: r % len(variants)]
        for v in order:
            ms, _, out_bytes = run_timed(v.cmd)
            if out_bytes != ref_bytes:
                raise AssertionError(
                    f"[{spec.name}] round {r} stdout mismatch on {v.label}: {out_bytes!r}"
                )
            runs_ms[v.key].append(round(ms, 2))
            print(f"    r{r + 1} {v.key:<15} {ms:8.2f} ms")

    rss_kb: dict[str, int] = {}
    for v in variants:
        rss_kb[v.key] = measure_peak_rss_kb(v.cmd)

    medians = {v.key: statistics.median(runs_ms[v.key]) for v in variants}
    rust_o2_med = medians.get("rust_o2")
    rust_o3_med = medians.get("rust_o3")
    gob_nat_med = medians.get("gob_native_o2")

    sources: dict[str, dict[str, object]] = {}
    results: dict[str, dict[str, object]] = {}
    for v in variants:
        src_entry: dict[str, object] = {
            "source": v.source_rel,
            "flags": v.flags,
            "style": v.style,
        }
        if v.wasm_bytes is not None:
            src_entry["wasm_bytes"] = v.wasm_bytes
        sources[v.key] = src_entry

        xs = runs_ms[v.key]
        med = medians[v.key]
        results[v.key] = {
            "runs_ms": xs,
            "min_ms": round(min(xs), 2),
            "median_ms": round(med, 2),
            "max_ms": round(max(xs), 2),
            "vs_rust_o2": round(med / rust_o2_med, 2) if rust_o2_med else None,
            "vs_rust_o3": round(med / rust_o3_med, 2) if rust_o3_med else None,
            "vs_gob_native": round(med / gob_nat_med, 2) if gob_nat_med else None,
            "artifact_bytes": v.artifact.stat().st_size,
            "peak_rss_kb": rss_kb[v.key],
            "stdout_match": True,
        }

    parent_rss_kb = int(resource.getrusage(resource.RUSAGE_SELF).ru_maxrss)
    payload = {
        "commit": short_sha,
        "date": dt.date.today().isoformat(),
        "workload": spec.name,
        "n_value": spec.n_value,
        "expected_stdout": ref_text,
        "methodology": {
            "warmup_runs_per_variant": warmup,
            "timed_rounds": rounds,
            "interleaved_rotated_start_order": True,
            "serial_quiet_execution": True,
            "timer": "Python time.perf_counter() (wall clock including subprocess startup)",
            "rss_method": "os.wait4(ru_maxrss) in a separate non-timed pass",
            "rss_caveat": (
                f"On Linux, ru_maxrss after fork()+execve() inherits the Python parent high-water mark "
                f"(~{parent_rss_kb} KB in this session), so smaller native binary RSS values are upper bounds."
            ),
            "opt_level_caveat": "Gobln Native uses OptLevel::O2 (default). Rust O2 matches O2; Rust O3 is included as a reference row.",
        },
        "environment": {
            **env_info,
            "gob_release_binary": gob_bin_desc,
            "gob_native_runtime": rt_status,
        },
        "sources": sources,
        "results": results,
        "skipped": skipped,
        "notes": spec.notes,
    }

    RESULTS_DIR.mkdir(parents=True, exist_ok=True)
    json_path = RESULTS_DIR / f"{spec.name}_compare_{short_sha}.json"
    md_path = RESULTS_DIR / f"{spec.name}_compare_{short_sha}.md"
    json_path.write_text(json.dumps(payload, indent=2) + "\n", encoding="utf-8")

    md_lines = [
        f"# `{spec.name}` (`{spec.n_desc}`) Comparison (`{short_sha}`)",
        "",
        f"- **Commit:** `{short_sha}` (`{spec.gob_rel}`)",
        f"- **Host:** {env_info['cpu']} ({env_info['nproc']}T), `{env_info['os']}`",
        f"- **Toolchains:** {gob_bin_desc} ({rt_status}), `{env_info['rustc']}`, `{env_info['wasmtime']}`",
        f"- **Protocol:** {warmup} unrecorded warm-up → {rounds} interleaved serial rounds with rotated start order; byte-exact stdout verified on every run (`{ref_bytes.decode('utf-8')!r}`).",
        "",
        f"## Results (`{spec.n_desc}`)",
        "",
        "| Variant | Source / Style | Runs (ms) | Min | Median | Max | vs Rust O2 | vs Rust O3 | Peak RSS (KB) | Artifact | Stdout |",
        "| :--- | :--- | :--- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | :---: |",
    ]
    for v in variants:
        r = results[v.key]
        runs_str = ", ".join(f"{x:.2f}" for x in r["runs_ms"])
        artifact_str = (
            f"`{r['artifact_bytes']:,} B` (`.wasm`: `{v.wasm_bytes:,} B`)"
            if v.wasm_bytes is not None
            else f"`{r['artifact_bytes']:,} B`"
        )
        style_cell = f"`{v.source_rel}`, {v.style}"
        md_lines.append(
            f"| **{v.label}** | {style_cell} | `{runs_str}` | {r['min_ms']:.2f} | **{r['median_ms']:.2f}** | "
            f"{r['max_ms']:.2f} | {format_ratio(medians[v.key], rust_o2_med)} | "
            f"{format_ratio(medians[v.key], rust_o3_med)} | "
            f"{r['peak_rss_kb']:,} | {artifact_str} | OK |"
        )
    if skipped:
        md_lines += ["", "## Skipped Targets", ""]
        for k, reason in skipped:
            md_lines.append(f"- `{k}`: {reason}")
    md_lines += ["", "## Methodology Notes", ""]
    for note in spec.notes:
        md_lines.append(f"- {note}")
    md_lines.append(
        f"- **Peak RSS (`os.wait4`):** After `fork()`+`execve()` on Linux, `ru_maxrss` inherits the Python parent "
        f"high-water mark (`~{parent_rss_kb:,} KB` in this session); values at or near that floor are upper bounds."
    )
    md_path.write_text("\n".join(md_lines) + "\n", encoding="utf-8")
    print(f"==> Wrote {json_path.relative_to(ROOT)} and {md_path.relative_to(ROOT)}")
    return json_path, md_path


def run_combined_soa(
    build_dir: Path,
    gob_bin: Path,
    gob_bin_desc: str,
    rt_status: str,
    short_sha: str,
    env_info: dict[str, object],
    warmup: int,
    rounds: int,
) -> tuple[Path, Path]:
    cdir = BENCH_DIR / "combined_soa"
    bdir = build_dir / "combined_soa"
    bdir.mkdir(parents=True, exist_ok=True)
    gob_tmp = build_dir / "gob_tmp"
    gob_cache = build_dir / "gob_cache"
    gob_tmp.mkdir(parents=True, exist_ok=True)
    gob_cache.mkdir(parents=True, exist_ok=True)
    gob_env = {"TMPDIR": str(gob_tmp), "XDG_CACHE_HOME": str(gob_cache)}
    if RUNTIME_LIB.is_file():
        gob_env["GOBLN_RUNTIME_LIB"] = str(RUNTIME_LIB)

    variants: list[Variant] = []
    for key, label, fname, style in [
        (
            "gob_full",
            "Gobln `full`",
            "gob-full.gob",
            "4-col fusion + `fma` + `select` + `rsqrt_approx` + `sum_reassoc`",
        ),
        (
            "gob_strict_sqrt",
            "Gobln `strict-sqrt`",
            "gob-strict-sqrt.gob",
            "4-col fusion + `1/sqrt` + `sum_reassoc`",
        ),
        (
            "gob_strict_all",
            "Gobln `strict-all`",
            "gob-strict-all.gob",
            "4-col fusion + `1/sqrt` + strict `.sum()`",
        ),
    ]:
        out_bin = bdir / key
        run_checked(
            [
                str(gob_bin),
                "build",
                "--target",
                "native",
                "--opt-level",
                "O3",
                "--target-cpu",
                "native",
                str(cdir / fname),
                "-o",
                str(out_bin),
            ],
            env=gob_env,
        )
        variants.append(
            Variant(
                key=key,
                label=label,
                source_rel=f"bench/combined_soa/{fname}",
                flags="gob build --target native --opt-level O3 --target-cpu native",
                style=style,
                cmd=[str(out_bin)],
                artifact=out_bin,
            )
        )

    rs_bin = bdir / "rust_strict"
    run_checked(
        [
            "rustc",
            "-C",
            "opt-level=3",
            "-C",
            "target-cpu=native",
            str(cdir / "rust-strict.rs"),
            "-o",
            str(rs_bin),
        ]
    )
    variants.append(
        Variant(
            key="rust_strict",
            label="Rust `strict`",
            source_rel="bench/combined_soa/rust-strict.rs",
            flags="rustc -C opt-level=3 -C target-cpu=native",
            style="SoA `mul_add` + `1/sqrt` + `.sum()`",
            cmd=[str(rs_bin)],
            artifact=rs_bin,
        )
    )

    print("\n==> [combined_soa] Verifying checksums (zero NaN/inf)...")
    outputs: dict[str, str] = {}
    for v in variants:
        _, out_text, _ = run_timed(v.cmd)
        s = out_text.strip()
        if "NaN" in s or "nan" in s or "inf" in s.lower():
            raise AssertionError(
                f"[combined_soa] non-finite output from {v.label}: {s!r}"
            )
        outputs[v.key] = s
        print(f"    {v.key:<16} {s}")

    print(
        f"==> [combined_soa] Warmup ({warmup}) + {rounds} interleaved rotated rounds..."
    )
    for v in variants:
        for _ in range(warmup):
            run_timed(v.cmd)
    runs_ms: dict[str, list[float]] = {v.key: [] for v in variants}
    for r in range(rounds):
        order = variants[r % len(variants) :] + variants[: r % len(variants)]
        for v in order:
            ms, _, _ = run_timed(v.cmd)
            runs_ms[v.key].append(round(ms, 2))
            print(f"    r{r + 1} {v.key:<16} {ms:8.2f} ms")

    medians = {v.key: statistics.median(runs_ms[v.key]) for v in variants}
    rs_med = medians["rust_strict"]
    strict_med = medians["gob_strict_all"]
    results = {
        v.key: {
            "runs_ms": runs_ms[v.key],
            "min_ms": round(min(runs_ms[v.key]), 2),
            "median_ms": round(medians[v.key], 2),
            "max_ms": round(max(runs_ms[v.key]), 2),
            "vs_rust_strict": round(medians[v.key] / rs_med, 3),
            "vs_gob_strict_all": round(medians[v.key] / strict_med, 3),
            "stdout": outputs[v.key],
            "artifact_bytes": v.artifact.stat().st_size,
        }
        for v in variants
    }
    RESULTS_DIR.mkdir(parents=True, exist_ok=True)
    json_path = RESULTS_DIR / f"combined_soa_compare_{short_sha}.json"
    md_path = RESULTS_DIR / f"combined_soa_compare_{short_sha}.md"
    json_path.write_text(
        json.dumps(
            {
                "commit": short_sha,
                "date": dt.date.today().isoformat(),
                "workload": "combined_soa",
                "environment": {
                    **env_info,
                    "gob_release_binary": gob_bin_desc,
                    "gob_native_runtime": rt_status,
                },
                "results": results,
            },
            indent=2,
        )
        + "\n",
        encoding="utf-8",
    )
    md_lines = [
        f"# `combined_soa` Comparison (`{short_sha}`)",
        "",
        f"- **Host:** {env_info['cpu']} ({env_info['nproc']}T), `{env_info['os']}`",
        f"- **Toolchains:** {gob_bin_desc} ({rt_status}), `{env_info['rustc']}`",
        "",
        "| Variant | Source / Style | Median (ms) | Min..Max (ms) | vs `rust-strict` | vs `gob-strict-all` | Stdout |",
        "| :--- | :--- | ---: | ---: | ---: | ---: | :--- |",
    ]
    for v in variants:
        r = results[v.key]
        md_lines.append(
            f"| **{v.label}** | `{v.source_rel}`, {v.style} | **{r['median_ms']:.2f}** | {r['min_ms']:.2f}..{r['max_ms']:.2f} | {r['vs_rust_strict']:.3f}x | {r['vs_gob_strict_all']:.3f}x | `{r['stdout']}` |"
        )
    md_path.write_text("\n".join(md_lines) + "\n", encoding="utf-8")
    print(f"==> Wrote {json_path.relative_to(ROOT)} and {md_path.relative_to(ROOT)}")
    return json_path, md_path


def main() -> int:
    parser = argparse.ArgumentParser(description="Gobln vs. Rust benchmark runner.")
    parser.add_argument(
        "--only",
        action="append",
        choices=sorted(list(SPECS.keys()) + ["combined_soa"]),
        help="Run only the specified benchmark(s) (repeatable).",
    )
    parser.add_argument("--warmup", type=int, default=1)
    parser.add_argument("--rounds", type=int, default=5)
    args = parser.parse_args()

    selected_names = args.only or (list(SPECS.keys()) + ["combined_soa"])
    short_sha = first_line(["git", "rev-parse", "--short", "HEAD"])

    if GOB_BIN.is_file():
        gob_bin = GOB_BIN
        gob_bin_desc = f"`target/release/gob` (`{first_line([str(GOB_BIN), '--version'])}`, built at `{short_sha}`)"
    elif shutil.which("gob"):
        gob_bin = Path(shutil.which("gob") or "gob")
        gob_bin_desc = f"`gob` on PATH (`{first_line([str(gob_bin), '--version'])}`)"
    else:
        raise SystemExit("ERROR: neither target/release/gob nor gob on PATH found")

    rt_status = check_telemetry_free_runtime(RUNTIME_LIB)
    env_info = {
        "cpu": cpu_model(),
        "nproc": os.cpu_count(),
        "os": first_line(["uname", "-srm"]),
        "rustc": first_line(["rustc", "--version"]),
        "wasmtime": first_line(["wasmtime", "--version"]),
    }

    env_build_dir = os.environ.get("GOBLN_BENCH_BUILD_DIR")
    ctx = (
        contextlib.nullcontext(Path(env_build_dir))
        if env_build_dir
        else tempfile.TemporaryDirectory(prefix="gobln-bench-")
    )
    with ctx as td:
        build_dir = Path(td)
        build_dir.mkdir(parents=True, exist_ok=True)
        for name in selected_names:
            if name == "combined_soa":
                run_combined_soa(
                    build_dir=build_dir,
                    gob_bin=gob_bin,
                    gob_bin_desc=gob_bin_desc,
                    rt_status=rt_status,
                    short_sha=short_sha,
                    env_info=env_info,
                    warmup=args.warmup,
                    rounds=args.rounds,
                )
            else:
                run_benchmark(
                    spec=SPECS[name],
                    build_dir=build_dir,
                    gob_bin=gob_bin,
                    gob_bin_desc=gob_bin_desc,
                    rt_status=rt_status,
                    short_sha=short_sha,
                    env_info=env_info,
                    warmup=args.warmup,
                    rounds=args.rounds,
                )
    return 0


if __name__ == "__main__":
    sys.exit(main())
