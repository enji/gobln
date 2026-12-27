#!/usr/bin/env python3
"""Cross-language P1 benchmark runner comparing Gobln, Rust (naive AoS), Koka, OCaml, and GHC.

Reuses Gobln (`.cwasm`, Native LLVM) and Rust (naive AoS) numbers from a P1 JSON
baseline (`--baseline <path>`, defaulting to the latest `bench/results/p1_after_*.json`
or `p1_baseline_*.json`) without modifying that baseline file.

Workloads:
  - `p12_scan`   (REPEAT=10, TARGET=500): Koka, OCaml, GHC + reused Gobln/Rust
  - `p12_unfold` (REPEAT=10, TARGET=500): Koka, OCaml, GHC + reused Gobln/Rust
  - `nbody`      (STEPS=50_000_000):      Koka, OCaml + reused Gobln/Rust (GHC EXCLUDED)
  - `rc_stress`  (ROUNDS=2000):           Gobln/Rust reference note only

Writes JSON and Markdown reports under `--output-dir` (default: `bench/results/`).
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
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
BENCH_DIR = ROOT / "bench"
BUILD_DIR = BENCH_DIR / "build" / "cross"
RESULTS_DIR = BENCH_DIR / "results"
REQUIRED_BASELINE_KEYS = ("env", "workloads", "ir_metrics", "sizes", "leak_gate", "timings")
REQUIRED_WORKLOADS = ("p12_scan", "p12_unfold", "nbody", "rc_stress")

KOKA_DIR = BENCH_DIR / "koka"
KOKA_SRC_STAGE = BUILD_DIR / "koka-src"
KOKA_BUILD_DIR = BUILD_DIR / "koka-build"
OCAML_DIR = BENCH_DIR / "ocaml"
HASKELL_DIR = BENCH_DIR / "haskell"
GHC_BUILD_DIR = BUILD_DIR / "ghc-build"
STRIP_DIR = BUILD_DIR / "stripped"

EXPECTED_P12 = "76576500 765765000"
EXPECTED_NBODY_1000 = (-0.169075164, -0.169087605)
EXPECTED_NBODY_50M = (-0.169075164, -0.169059907)
NBODY_EXTRAP_LIMIT_S = 180.0
FLOAT_RE = re.compile(r"-?\d+\.\d+")


def run(cmd: list[str], *, capture: bool = False, check: bool = True) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        cmd,
        cwd=ROOT,
        text=True,
        capture_output=capture,
        check=check,
    )


ANSI_RE = re.compile(r"\x1b\[[0-9;?]*[A-Za-z]")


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


def parse_nbody_energies(stdout: str) -> tuple[float, float]:
    vals = [float(m.group(0)) for m in FLOAT_RE.finditer(stdout)]
    if len(vals) < 2:
        raise AssertionError(f"Expected 2 float energies in stdout, got: {stdout!r}")
    return vals[0], vals[1]


def check_nbody(stdout: str, expected: tuple[float, float], label: str) -> tuple[float, float]:
    e0, e1 = parse_nbody_energies(stdout)
    if abs(e0 - expected[0]) > 1e-9 or abs(e1 - expected[1]) > 1e-9:
        raise AssertionError(
            f"nbody mismatch ({label}): got ({e0:.9f}, {e1:.9f}), expected ({expected[0]:.9f}, {expected[1]:.9f})"
        )
    return e0, e1


def ocaml_flambda_status() -> str:
    try:
        out = subprocess.check_output(["ocamlopt", "-config"], text=True, stderr=subprocess.STDOUT)
        for line in out.splitlines():
            if line.startswith("flambda:"):
                return line.split(":", 1)[1].strip()
    except Exception:
        pass
    return "unknown"


def measure_sizes(binary: Path, smoke_args: list[str], expected_kind: str) -> dict[str, int | str | None]:
    raw_bytes = binary.stat().st_size
    STRIP_DIR.mkdir(parents=True, exist_ok=True)
    stripped_path = STRIP_DIR / binary.name
    shutil.copy2(binary, stripped_path)
    res = subprocess.run(["strip", str(stripped_path)], text=True, capture_output=True)
    if res.returncode != 0:
        stripped_path.unlink(missing_ok=True)
        return {
            "unstripped_bytes": raw_bytes,
            "stripped_bytes": None,
            "strip_note": f"strip failed: {res.stderr.strip()}",
        }
    try:
        chk = run([str(stripped_path), *smoke_args], capture=True)
        if expected_kind == "p12":
            if chk.stdout.strip() != EXPECTED_P12:
                raise AssertionError(f"stripped mismatch: {chk.stdout.strip()!r}")
        else:
            check_nbody(chk.stdout, EXPECTED_NBODY_1000, f"stripped {binary.name}")
    except Exception as exc:
        stripped_path.unlink(missing_ok=True)
        return {
            "unstripped_bytes": raw_bytes,
            "stripped_bytes": None,
            "strip_note": f"stripped binary failed smoke check: {exc}",
        }
    return {
        "unstripped_bytes": raw_bytes,
        "stripped_bytes": stripped_path.stat().st_size,
        "strip_note": "ok",
    }


def parse_hyperfine_json(hf_json: Path) -> dict[str, dict[str, float]]:
    data = json.loads(hf_json.read_text())
    out: dict[str, dict[str, float]] = {}
    for res in data["results"]:
        if data.get("schema_version") == 2 and "summary" in res:
            key = res["name"]
            tw = res["summary"]["time_wall_clock"]
            entry: dict[str, float] = {
                "mean_ms": tw["mean"] * 1000.0,
                "stddev_ms": (tw.get("stddev") or 0.0) * 1000.0,
                "min_ms": tw["min"] * 1000.0,
                "max_ms": tw["max"] * 1000.0,
            }
            rss = res["summary"].get("memory_peak_resident")
            if rss:
                entry["peak_rss_mib"] = rss["mean"] / (1024.0 * 1024.0)
            out[key] = entry
        else:
            key = res["command"]
            out[key] = {
                "mean_ms": res["mean"] * 1000.0,
                "stddev_ms": (res.get("stddev") or 0.0) * 1000.0,
                "min_ms": res["min"] * 1000.0,
                "max_ms": res["max"] * 1000.0,
            }
    return out


def fmt_size(unstripped: int | None, stripped: int | None, extra: str = "") -> str:
    if unstripped is None:
        return "-"
    u = f"{unstripped / 1024:.1f}"
    if stripped is not None:
        return f"{u} / {stripped / 1024:.1f}{extra}"
    return f"{u} / N/A{extra}"


def inspect_koka_nbody_reuse() -> dict[str, object]:
    matches = sorted(KOKA_BUILD_DIR.rglob("nbody.c"))
    if not matches:
        return {"found": False}
    txt = matches[0].read_text()
    new_body_calls = re.findall(r"kk_nbody__new_Body\(([^,]+),", txt)
    reuse_null = sum(1 for arg in new_body_calls if arg.strip() == "kk_reuse_null")
    reuse_non_null = len(new_body_calls) - reuse_null
    return {
        "found": True,
        "c_file": str(matches[0].relative_to(ROOT)),
        "new_body_sites": len(new_body_calls),
        "kk_reuse_null_sites": reuse_null,
        "kk_reuse_token_sites": reuse_non_null,
    }


def _baseline_sort_key(path: Path) -> tuple[str, str]:
    m = re.search(r"(\d{8})\.json$", path.name)
    return (m.group(1) if m else "", path.name)


def resolve_baseline_path(explicit: str | None) -> Path:
    if explicit:
        p = Path(explicit)
        if not p.is_absolute():
            p = (ROOT / p).resolve()
        if not p.is_file():
            raise FileNotFoundError(f"baseline JSON not found: {p}")
        return p
    after = sorted(RESULTS_DIR.glob("p1_after_*.json"), key=_baseline_sort_key)
    if after:
        return after[-1]
    base = sorted(RESULTS_DIR.glob("p1_baseline_*.json"), key=_baseline_sort_key)
    if base:
        return base[-1]
    raise FileNotFoundError(f"no p1_after_*.json or p1_baseline_*.json found under {RESULTS_DIR}")


def validate_baseline(data: dict[str, object], path: Path) -> None:
    missing = [k for k in REQUIRED_BASELINE_KEYS if k not in data]
    if missing:
        raise ValueError(f"baseline JSON {path} missing required keys: {', '.join(missing)}")
    workloads = data["workloads"]
    timings = data["timings"]
    if not isinstance(workloads, dict) or not isinstance(timings, dict):
        raise ValueError(f"baseline JSON {path} has invalid workloads/timings structure")
    for w in REQUIRED_WORKLOADS:
        if w not in workloads or w not in timings:
            raise ValueError(f"baseline JSON {path} missing required workload `{w}`")


def main() -> int:
    parser = argparse.ArgumentParser(description="Cross-language P1 benchmark runner")
    parser.add_argument(
        "--baseline",
        default=None,
        help="Path to P1 baseline JSON (default: latest bench/results/p1_after_*.json, else p1_baseline_*.json)",
    )
    parser.add_argument(
        "--output-dir",
        default=str(RESULTS_DIR),
        help="Directory for generated cross-language JSON/MD reports (default: bench/results)",
    )
    parser.add_argument(
        "--dry-run",
        action="store_true",
        help="Resolve and validate --baseline without compiling or running benchmarks",
    )
    args = parser.parse_args()

    try:
        baseline_path = resolve_baseline_path(args.baseline)
        baseline = json.loads(baseline_path.read_text())
        validate_baseline(baseline, baseline_path)
    except (FileNotFoundError, ValueError, json.JSONDecodeError) as exc:
        print(f"ERROR: {exc}", file=sys.stderr)
        return 1

    try:
        baseline_rel = str(baseline_path.relative_to(ROOT))
    except ValueError:
        baseline_rel = str(baseline_path)
    base_env = baseline["env"]
    base_commit = base_env["git_head"]
    out_dir = Path(args.output_dir)

    print(f"==> Selected baseline: {baseline_rel} (Gobln commit: {base_commit})")
    if args.dry_run:
        return 0

    BUILD_DIR.mkdir(parents=True, exist_ok=True)
    KOKA_SRC_STAGE.mkdir(parents=True, exist_ok=True)
    KOKA_BUILD_DIR.mkdir(parents=True, exist_ok=True)
    GHC_BUILD_DIR.mkdir(parents=True, exist_ok=True)
    out_dir.mkdir(parents=True, exist_ok=True)

    cur_cpu = cpu_model()
    cur_nproc = os.cpu_count() or 0
    cur_os = f"{platform.system()} {platform.release()} {platform.machine()}"
    host_match = (
        cur_cpu == base_env["cpu"]
        and cur_nproc == base_env["nproc"]
        and cur_os == base_env["os"]
    )
    flambda = ocaml_flambda_status()

    env_meta = {
        "date": dt.date.today().isoformat(),
        "baseline_json": baseline_rel,
        "baseline_gob_commit": base_commit,
        "cpu": cur_cpu,
        "nproc": cur_nproc,
        "os": cur_os,
        "host_matches_baseline": host_match,
        "koka": first_line(["koka", "--version"]),
        "ocamlopt": first_line(["ocamlopt", "-version"]),
        "ocaml_flambda": flambda,
        "ghc": first_line(["ghc", "--version"]),
        "hyperfine": first_line(["hyperfine", "--version"]),
        "koka_flags": "koka -O2 -i<staged> --builddir=<dir> -o <out> <src> (uses gcc release backend; `_` filenames staged with `-` for Koka module rule)",
        "ocaml_flags": f"ocamlopt -O2 -o <out> <src> (flambda: {flambda}; note `-O2` requires flambda or is accepted as no-op on non-flambda)",
        "ghc_flags": "ghc -dynamic -O2 -outputdir <dir> -o <out> <src> (Arch Linux GHC 9.6.7 ships dynamic base libs only)",
        "baseline_env": base_env,
    }

    print(f"==> Host check vs {base_commit}: match={host_match} ({cur_cpu}, {cur_nproc}T, {cur_os})")
    print(f"==> Toolchains: {env_meta['koka']} | OCaml {env_meta['ocamlopt']} (flambda={flambda}) | {env_meta['ghc']}")

    # Compile Koka (stage hyphenated names because Koka maps `_` -> `/` in module paths)
    binaries: dict[str, dict[str, Path]] = {"p12_scan": {}, "p12_unfold": {}, "nbody": {}}
    koka_specs = [
        ("p12_scan", KOKA_DIR / "p12_scan.kk", "p12-scan.kk"),
        ("p12_unfold", KOKA_DIR / "p12_unfold.kk", "p12-unfold.kk"),
        ("nbody", KOKA_DIR / "nbody.kk", "nbody.kk"),
    ]
    print("==> Compiling Koka (-O2)...")
    compile_warnings: dict[str, str] = {}
    for wname, src, staged_name in koka_specs:
        staged = KOKA_SRC_STAGE / staged_name
        shutil.copy2(src, staged)
        out = BUILD_DIR / f"koka_{wname}"
        proc = run(
            [
                "koka", "-O2",
                f"-i{KOKA_SRC_STAGE}",
                f"--builddir={KOKA_BUILD_DIR}",
                "-o", str(out),
                str(staged),
            ],
            capture=True,
        )
        if "warning:" in (proc.stdout + proc.stderr):
            compile_warnings[f"koka_{wname}"] = "upstream kklib/mimalloc gcc -Wstringop-overflow warning"
        binaries[wname]["koka"] = out

    print("==> Compiling OCaml (-O2)...")
    for wname in ("p12_scan", "p12_unfold", "nbody"):
        src = OCAML_DIR / f"{wname}.ml"
        out = BUILD_DIR / f"ocaml_{wname}"
        proc = run(["ocamlopt", "-O2", "-o", str(out), str(src)], capture=True)
        if proc.stderr.strip():
            compile_warnings[f"ocaml_{wname}"] = proc.stderr.strip()
        binaries[wname]["ocaml"] = out

    print("==> Compiling GHC (-dynamic -O2)...")
    for wname in ("p12_scan", "p12_unfold"):
        src = HASKELL_DIR / f"{wname}.hs"
        out = BUILD_DIR / f"ghc_{wname}"
        proc = run(
            ["ghc", "-dynamic", "-O2", f"-outputdir", str(GHC_BUILD_DIR), "-o", str(out), str(src)],
            capture=True,
        )
        if proc.stderr.strip():
            compile_warnings[f"ghc_{wname}"] = proc.stderr.strip()
        binaries[wname]["ghc"] = out

    # Phase A: Checksums, 1K/1M nbody probes, and stripped-binary checks
    print("==> Phase A: Correctness, smoke checks & nbody 1M extrapolation probes...")
    probes: dict[str, dict[str, float | str]] = {}
    sizes: dict[str, dict[str, dict[str, int | str | None]]] = {"p12_scan": {}, "p12_unfold": {}, "nbody": {}}
    checksums: dict[str, dict[str, str]] = {"p12_scan": {}, "p12_unfold": {}, "nbody": {}}

    for wname in ("p12_scan", "p12_unfold"):
        for lang, bin_path in binaries[wname].items():
            out = run([str(bin_path)], capture=True).stdout.strip()
            if out != EXPECTED_P12:
                raise AssertionError(f"{lang} {wname} mismatch: {out!r} != {EXPECTED_P12!r}")
            checksums[wname][lang] = out
            sizes[wname][lang] = measure_sizes(bin_path, [], "p12")
            print(f"    [OK] {lang:5s} {wname:10s}: {out} | size={sizes[wname][lang]['unstripped_bytes']}B (strip={sizes[wname][lang]['stripped_bytes']})")

    for lang in ("koka", "ocaml"):
        bin_path = binaries["nbody"][lang]
        out_1k = run([str(bin_path), "1000"], capture=True).stdout.strip()
        e0_1k, e1_1k = check_nbody(out_1k, EXPECTED_NBODY_1000, f"{lang} nbody 1000")
        t0 = time.perf_counter()
        out_1m = run([str(bin_path), "1000000"], capture=True).stdout.strip()
        dt_1m_ms = (time.perf_counter() - t0) * 1000.0
        extrap_s = dt_1m_ms * 50.0 / 1000.0
        probes[lang] = {
            "nbody_1k_checksum": f"{e0_1k:.9f} / {e1_1k:.9f}",
            "nbody_1m_ms": dt_1m_ms,
            "nbody_50m_extrap_s": extrap_s,
            "nbody_1m_checksum": " / ".join(out_1m.splitlines()),
        }
        print(f"    [OK] {lang:5s} nbody 1K : {e0_1k:.9f} / {e1_1k:.9f}")
        print(f"    [OK] {lang:5s} nbody 1M : {dt_1m_ms:.1f} ms (50M extrap: {extrap_s:.1f}s)")
        if extrap_s > NBODY_EXTRAP_LIMIT_S:
            raise RuntimeError(
                f"{lang} nbody 50M extrapolation {extrap_s:.1f}s exceeds {NBODY_EXTRAP_LIMIT_S:.0f}s guardrail"
            )
        sizes["nbody"][lang] = measure_sizes(bin_path, ["1000"], "nbody")

    koka_reuse = inspect_koka_nbody_reuse()
    print(f"    [INFO] Koka nbody.c reuse check: {koka_reuse}")

    # Phase B: hyperfine timing
    print("==> Phase B: hyperfine benchmarks...")
    new_timings: dict[str, dict[str, dict[str, float]]] = {"p12_scan": {}, "p12_unfold": {}, "nbody": {}}

    for wname in ("p12_scan", "p12_unfold"):
        hf_json = BUILD_DIR / f"hf_{wname}.json"
        cmd = [
            "hyperfine", "--style", "basic",
            "--warmup", "2", "--runs", "5",
            "--export-json", str(hf_json),
        ]
        for lang in ("koka", "ocaml", "ghc"):
            cmd += ["--command-name", lang, str(binaries[wname][lang])]
        print(f"    hyperfine {wname} (warmup=2, runs=5)...")
        run(cmd)
        new_timings[wname] = parse_hyperfine_json(hf_json)

    # Full 50M nbody checksum verification + hyperfine (matching 1e1c7d2: warmup=1, runs=3)
    for lang in ("koka", "ocaml"):
        bin_path = binaries["nbody"][lang]
        print(f"    verifying {lang} nbody 50M checksum...")
        out_50m = run([str(bin_path)], capture=True).stdout.strip()
        e0_50m, e1_50m = check_nbody(out_50m, EXPECTED_NBODY_50M, f"{lang} nbody 50M")
        checksums["nbody"][lang] = f"{e0_50m:.9f} / {e1_50m:.9f}"
        print(f"    [OK] {lang} nbody 50M: {checksums['nbody'][lang]}")

    hf_nbody = BUILD_DIR / "hf_nbody.json"
    print("    hyperfine nbody (koka, ocaml; warmup=1, runs=3)...")
    run([
        "hyperfine", "--style", "basic",
        "--warmup", "1", "--runs", "3",
        "--export-json", str(hf_nbody),
        "--command-name", "koka", str(binaries["nbody"]["koka"]),
        "--command-name", "ocaml", str(binaries["nbody"]["ocaml"]),
    ])
    new_timings["nbody"] = parse_hyperfine_json(hf_nbody)

    # Combine with 1e1c7d2 baseline JSON
    combined_timings: dict[str, dict[str, object]] = {}
    for wname in ("p12_scan", "p12_unfold", "nbody"):
        base_t = baseline["timings"][wname]
        rust_mean = base_t["rust_aos"]["mean_ms"]
        gob_nat_mean = base_t["gobln_native"]["mean_ms"]
        base_sz = baseline["sizes"][wname]
        base_ir = baseline["ir_metrics"][wname]
        base_lk = baseline["leak_gate"][wname]

        entries: dict[str, object] = {}
        for tkey, label, note in [
            ("gobln_cwasm", "Gobln `.cwasm`", f"Reused `{base_commit}`"),
            ("gobln_native", "Gobln Native", f"Reused `{base_commit}`; `OptLevel::O2`"),
            ("rust_aos", "Rust AoS", f"Reused `{base_commit}`; `opt-level=3`"),
        ]:
            st = dict(base_t[tkey])
            st["label"] = label
            st["source"] = base_commit
            st["ratio_vs_rust"] = st["mean_ms"] / rust_mean
            st["ratio_vs_gobln_native"] = st["mean_ms"] / gob_nat_mean
            if tkey == "gobln_cwasm":
                st["unstripped_bytes"] = base_sz["cwasm_bytes"]
                st["stripped_bytes"] = None
                st["size_extra"] = f" (`.wasm`: {base_sz['wasm_bytes']/1024:.1f})"
                st["live_allocs"] = str(base_lk["wasm_live_allocs"])
                st["ir_metrics"] = base_ir
            elif tkey == "gobln_native":
                st["unstripped_bytes"] = base_sz["native_bytes"]
                st["stripped_bytes"] = base_sz["native_stripped_bytes"]
                st["size_extra"] = ""
                st["live_allocs"] = f"{base_lk['native_live_allocs_delta']} (delta)"
                st["ir_metrics"] = base_ir
            else:
                st["unstripped_bytes"] = base_sz["rust_bytes"]
                st["stripped_bytes"] = base_sz["rust_stripped_bytes"]
                st["size_extra"] = ""
                st["live_allocs"] = "N/A (Drop)"
                st["ir_metrics"] = None
            st["note"] = note
            entries[tkey] = st

        lang_meta = {
            "koka": ("Koka (`-O2`)", "int64, strict scan/unfold" if wname != "nbody" else "boxed `struct body` + `vector`, `kk_reuse_null`"),
            "ocaml": ("OCaml (`-O2`)", "63-bit `int`, `Seq`" if wname != "nbody" else "all-`float` record (unboxed in OCaml), `array`"),
            "ghc": ("GHC (`-dynamic -O2`)", "64-bit `Int`, `scanl1`/`unfoldr`, `IORef` anti-hoist"),
        }
        for lang in ("koka", "ocaml", "ghc"):
            if wname == "nbody" and lang == "ghc":
                entries["ghc"] = {
                    "label": "GHC (`-dynamic -O2`)",
                    "status": "excluded",
                    "reason": "Excluded by user request (lazy AoS overhead / host load risk)",
                    "note": "Excluded (lazy AoS overhead / host load risk)",
                }
                continue
            st = dict(new_timings[wname][lang])
            label, note = lang_meta[lang]
            st["label"] = label
            st["source"] = "measured"
            st["status"] = "ok"
            st["ratio_vs_rust"] = st["mean_ms"] / rust_mean
            st["ratio_vs_gobln_native"] = st["mean_ms"] / gob_nat_mean
            sz = sizes[wname][lang]
            st["unstripped_bytes"] = sz["unstripped_bytes"]
            st["stripped_bytes"] = sz["stripped_bytes"]
            st["size_extra"] = " (dyn)" if lang == "ghc" else ""
            st["strip_note"] = sz["strip_note"]
            st["checksum"] = checksums[wname][lang]
            st["note"] = note
            entries[lang] = st

        combined_timings[wname] = entries

    rc_stress_ref = {
        "params": baseline["workloads"]["rc_stress"]["params"],
        "checksum": baseline["workloads"]["rc_stress"]["checksum"],
        "ir_metrics": baseline["ir_metrics"]["rc_stress"],
        "leak_gate": baseline["leak_gate"]["rc_stress"],
        "timings": baseline["timings"]["rc_stress"],
        "note": f"Skipped for Koka, OCaml, and GHC; preserved as Gobln/Rust baseline reference from {base_commit}.",
    }

    summary = {
        "env": env_meta,
        "compile_warnings": compile_warnings,
        "nbody_1m_probes": probes,
        "koka_nbody_reuse_audit": koka_reuse,
        "workloads": {
            "p12_scan": {"params": "REPEAT=10, TARGET=500", "warmup": 2, "runs": 5, "checksum": EXPECTED_P12},
            "p12_unfold": {"params": "REPEAT=10, TARGET=500", "warmup": 2, "runs": 5, "checksum": EXPECTED_P12},
            "nbody": {"params": "STEPS=50000000", "warmup": 1, "runs": 3, "checksum": f"{EXPECTED_NBODY_50M[0]:.9f} / {EXPECTED_NBODY_50M[1]:.9f}"},
        },
        "results": combined_timings,
        "rc_stress_reference": rc_stress_ref,
    }

    stamp = dt.date.today().strftime("%Y%m%d")
    json_out = out_dir / f"p1_cross_lang_{stamp}.json"
    md_out = out_dir / f"p1_cross_lang_{stamp}.md"
    json_out.write_text(json.dumps(summary, indent=2) + "\n")

    lines = [
        f"# P1 Cross-Language Benchmark Results ({env_meta['date']})",
        "",
        f"Extends baseline `{baseline_rel}` (Gobln commit `{base_commit}`) with **Koka**, **OCaml**, and **GHC (Haskell)**.",
        "",
        "## Environment & Compiler Flags",
        "",
        "| Component | Version / Detail |",
        "| :--- | :--- |",
        f"| **CPU** | `{env_meta['cpu']}` ({env_meta['nproc']} threads) |",
        f"| **OS** | `{env_meta['os']}` |",
        f"| **Host vs `{base_commit}`** | `{'MATCH' if host_match else 'MISMATCH'}` |",
        f"| **Koka** | `{env_meta['koka']}` (`{env_meta['koka_flags']}`) |",
        f"| **OCaml** | `ocamlopt {env_meta['ocamlopt']}` (`flambda: {flambda}`; `ocamlopt -O2`) |",
        f"| **GHC** | `{env_meta['ghc']}` (`ghc -dynamic -O2`, Arch dynamic base libs) |",
        f"| **rustc (`{base_commit}`)** | `{base_env['rustc']}` (`cargo build --release`) |",
        f"| **wasmtime (`{base_commit}`)** | `{base_env['wasmtime']}` (`run --allow-precompiled`) |",
        f"| **LLVM (`{base_commit}`)** | `{base_env['llvm_opt']}` (`gob build --target native`, `OptLevel::O2`) |",
        f"| **hyperfine** | `{env_meta['hyperfine']}` |",
        "",
        "## Main Comparison Table",
        "",
        "| Workload | Target | Mean ms ± Stddev | Min..Max | vs Rust | vs Gobln Native | Size (KB, unstripped / stripped) | Notes |",
        "| :--- | :--- | ---: | ---: | ---: | ---: | ---: | :--- |",
    ]
    order = ["gobln_cwasm", "gobln_native", "rust_aos", "koka", "ocaml", "ghc"]
    for wname in ("p12_scan", "p12_unfold", "nbody"):
        for tkey in order:
            entry = combined_timings[wname][tkey]
            assert isinstance(entry, dict)
            if entry.get("status") == "excluded":
                lines.append(
                    f"| `{wname}` | {entry['label']} | **Excluded** | - | - | - | - | {entry['reason']} |"
                )
            else:
                sz_str = fmt_size(
                    entry.get("unstripped_bytes"),
                    entry.get("stripped_bytes"),
                    str(entry.get("size_extra", "")),
                )
                lines.append(
                    f"| `{wname}` | {entry['label']} | {entry['mean_ms']:.2f} ± {entry['stddev_ms']:.2f} | "
                    f"{entry['min_ms']:.2f}..{entry['max_ms']:.2f} | "
                    f"{entry['ratio_vs_rust']:.2f}x | {entry['ratio_vs_gobln_native']:.2f}x | "
                    f"{sz_str} | {entry['note']} |"
                )

    lines += [
        "",
        f"## Gobln IR & Leak Gate Reference (Preserved from `{base_commit}`)",
        "",
        "| Workload | StructNew | EnumNew | CallIndirect | RcInc / RcDec | Wasm `live_allocs` | Native `live_allocs` delta | Checksum |",
        "| :--- | ---: | ---: | ---: | ---: | :---: | :---: | :--- |",
    ]
    for wname in ("p12_scan", "p12_unfold", "nbody", "rc_stress"):
        irm = baseline["ir_metrics"][wname]
        lk = baseline["leak_gate"][wname]
        cs = baseline["workloads"][wname]["checksum"]
        lines.append(
            f"| `{wname}` | {irm['StructNew']} | {irm['EnumNew']} | {irm['CallIndirect']} | "
            f"{irm['RcInc']} / {irm['RcDec']} | {lk['wasm_live_allocs']} | {lk['native_live_allocs_delta']} | `{cs}` |"
        )

    lines += [
        "",
        f"## `rc_stress` Reference Note (Gobln / Rust Only, `ROUNDS=2000`, `{base_commit}`)",
        "",
        f"- Skipped for Koka, OCaml, and GHC. Baseline checksum: `{rc_stress_ref['checksum']}`.",
        f"- Gobln `.cwasm`: `{rc_stress_ref['timings']['gobln_cwasm']['mean_ms']:.2f} ± {rc_stress_ref['timings']['gobln_cwasm']['stddev_ms']:.2f} ms` (`{rc_stress_ref['timings']['gobln_cwasm']['ratio_vs_rust']:.2f}x` vs Rust).",
        f"- Gobln Native: `{rc_stress_ref['timings']['gobln_native']['mean_ms']:.2f} ± {rc_stress_ref['timings']['gobln_native']['stddev_ms']:.2f} ms` (`{rc_stress_ref['timings']['gobln_native']['ratio_vs_rust']:.2f}x` vs Rust).",
        f"- Rust AoS: `{rc_stress_ref['timings']['rust_aos']['mean_ms']:.2f} ± {rc_stress_ref['timings']['rust_aos']['stddev_ms']:.2f} ms` (`1.00x`).",
        "",
        "## `nbody` 1M-Step Pre-Flight Probes",
        "",
    ]
    for lang in ("koka", "ocaml"):
        pr = probes[lang]
        disp = "OCaml" if lang == "ocaml" else lang.capitalize()
        lines.append(
            f"- **{disp}**: `STEPS=1_000` checksum `{pr['nbody_1k_checksum']}`; `STEPS=1_000_000` = `{pr['nbody_1m_ms']:.1f} ms` (`50M` extrap: `{pr['nbody_50m_extrap_s']:.1f} s`)."
        )

    lines += [
        "",
        "## Representation & Fairness Notes",
        "",
        "- **Koka (`p12_scan`, `p12_unfold`):** Uses fixed-width `int64` (`std/num/int64`) to avoid arbitrary-precision `int` overhead. Because Koka is strict and has no infinite lazy list, `scan-find` and `unfold-find` use tail-recursive callback loops matching Gobln/Rust semantics. Koka 3.2.9 maps `_` in filenames to `/` in module names, so the runner stages hyphenated copies (`p12-scan.kk`, `p12-unfold.kk`) under `bench/build/cross/koka-src/`.",
        f"- **Koka (`nbody`):** Uses heap-allocated immutable `struct body` (7 `float64` fields) inside `var bodies : vector<body>` updated via `bodies[i] := bi(...)` (`kk_ref_vector_assign_borrow`) and `for(...)` loops. Generated C inspection (`{koka_reuse.get('c_file', 'n/a')}`): **{koka_reuse.get('kk_reuse_null_sites', 'n/a')} / {koka_reuse.get('new_body_sites', 'n/a')}** `kk_nbody__new_Body` call sites pass `kk_reuse_null` (no Perceus struct reuse fired across `vector` read/update/assign, matching Gobln's current lack of reuse tokens). Uses `koka`'s default `gcc` release backend (`drelease`).",
        f"- **OCaml (`p12_scan`, `p12_unfold`):** Uses native 63-bit unboxed `int` on `amd64` (no overflow for `p12`, avoids boxed `Int64.t` heap churn) with `Seq.ints 1 |> Seq.scan (+) 0 |> Seq.drop 1` and `Seq.unfold`, plus `Sys.opaque_identity target` to prevent hoisting. `ocamlopt -config` reports `flambda: {flambda}`.",
        "- **OCaml (`nbody`):** Uses naive AoS immutable `type body` record (all-`float` fields) inside `body array` updated via `{ bi with ... }`. OCaml natively uses an unboxed representation for all-`float` records and allocates short-lived updated records on the generational minor heap (bump pointer, no `calloc`/`free`/atomics), which is a real runtime advantage vs boxed heap `StructPtr` in Gobln and Koka.",
        "- **GHC (`p12_scan`, `p12_unfold`):** Uses 64-bit unboxed `Int` with `scanl1 (+) [1..]` and `Data.List.unfoldr` + `Data.List.find`. Reads `target` from an `IORef` inside the `IO` loop so GHC does not float the `NOINLINE` pure `solveOnce target` call out of the `REPEAT=10` loop (initial probe without `IORef` ran in ~95 ms = 1× instead of 10×). Built with `-dynamic` because Arch Linux GHC 9.6.7 provides dynamic `base` libraries only; stripped binary size (~14–18 KB) reflects dynamic linking against `libHSbase`/`libHSrts`.",
        "- **GHC (`nbody`):** Explicitly excluded by user request (lazy AoS overhead / host load risk).",
        f"- **Binary sizes:** Koka statically bundles `kklib` + `mimalloc` (~12 MB unstripped). `p12` warmup=2/runs=5 and `nbody` warmup=1/runs=3 match `{base_commit}`.",
    ]
    if compile_warnings:
        lines += ["", "## Compiler Warnings Observed", ""]
        for k, v in compile_warnings.items():
            lines.append(f"- `{k}`: {v}")

    md_out.write_text("\n".join(lines) + "\n")
    print(f"==> Wrote {json_out.relative_to(ROOT)} and {md_out.relative_to(ROOT)}")
    print("\n" + "\n".join(lines))
    return 0


if __name__ == "__main__":
    sys.exit(main())
