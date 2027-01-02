#!/usr/bin/env python3
"""Gobln vs. Rust `binary_trees_arena` benchmark harness.

Compares per-tree arena implementations (one Arena created and dropped per tree,
`MIN_DEPTH=4`, `MAX_DEPTH=18`, matching `binary_trees` CLBG stdout):
  1. Gobln Arena Native (O2, glibc)
  2. Gobln Arena Native (O2, tcmalloc_min via LD_PRELOAD, if installed)
  3. Gobln Arena `.cwasm` (WASI + `wasmtime compile`)
  4. Rust Gen-Arena (O2, `--mode gen`, zero external crates)
  5. Rust Gen-Arena (O3, `--mode gen`, zero external crates)
  6. Rust Plain Vec-Index (O2, `--mode plain`) [ref]
  7. Rust Plain Vec-Index (O3, `--mode plain`) [ref]

Reads `bench/results/binary_trees_compare_9dd90f5.json` strictly read-only for a
separate recursive-`enum` context section (never mixed into the main arena table).
"""

from __future__ import annotations

import datetime as dt
import json
import os
import platform
import re
import shlex
import shutil
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
BENCH_DIR = ROOT / "bench"
BUILD_DIR = Path("/tmp/gobln-bench-arena")
RESULTS_DIR = BENCH_DIR / "results"

GOB_SRC = BENCH_DIR / "binary_trees_arena" / "gob.gob"
RUST_SRC = BENCH_DIR / "binary_trees_arena" / "rust.rs"
REC_ENUM_REF_JSON = RESULTS_DIR / "binary_trees_compare_9dd90f5.json"

GOB_BIN = ROOT / "target" / "release" / "gob"
RUNTIME_LIB = ROOT / "target" / "release" / "libgobln_runtime.a"

MIN_DEPTH = 4
MAX_DEPTH = 18
WARMUP = 1
RUNS = 5

ANSI_RE = re.compile(r"\x1b\[[0-9;?]*[A-Za-z]")


def run(
    cmd: list[str],
    *,
    env: dict[str, str] | None = None,
    capture: bool = False,
) -> subprocess.CompletedProcess[str]:
    merged = os.environ.copy()
    if env:
        merged.update(env)
    return subprocess.run(
        cmd, cwd=ROOT, env=merged, text=True, capture_output=capture, check=True
    )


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


def find_tcmalloc_minimal() -> Path | None:
    for candidate in (
        "/usr/lib/libtcmalloc_minimal.so.4",
        "/usr/lib/libtcmalloc_minimal.so",
        "/usr/lib/x86_64-linux-gnu/libtcmalloc_minimal.so.4",
        "/usr/lib/x86_64-linux-gnu/libtcmalloc_minimal.so",
        "/usr/lib64/libtcmalloc_minimal.so.4",
        "/usr/lib64/libtcmalloc_minimal.so",
    ):
        p = Path(candidate)
        if p.is_file():
            return p
    return None


def main() -> int:
    BUILD_DIR.mkdir(parents=True, exist_ok=True)
    RESULTS_DIR.mkdir(parents=True, exist_ok=True)
    short_sha = first_line(["git", "rev-parse", "--short", "HEAD"])
    tcmalloc_lib = find_tcmalloc_minimal()

    print("==> Building release gob and telemetry-free gobln-runtime...")
    run(["cargo", "build", "--offline", "--release", "-p", "gobln-runtime", "--quiet"])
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

    # (key, label, cmd, artifact, note, allocator, ld_preload)
    targets: list[tuple[str, str, list[str], Path, str, str, str | None]] = []
    skipped: list[tuple[str, str]] = []

    # 1. Gobln Arena Native (O2, glibc)
    gob_nat = BUILD_DIR / "bt_gob_arena_native"
    run(
        [str(GOB_BIN), "build", "--target", "native", str(GOB_SRC), "-o", str(gob_nat)],
        env={"GOBLN_RUNTIME_LIB": str(RUNTIME_LIB)},
    )
    targets.append(
        (
            "gobln_arena_native",
            "Gobln Arena Native (O2)",
            [str(gob_nat)],
            gob_nat,
            "`Arena[Node]` (`VecPtr`), unboxed `Leaf` sentinel, boxed `Branch` & tuple return",
            "glibc",
            None,
        )
    )

    # 2. Gobln Arena Native (O2, tcmalloc_min)
    if tcmalloc_lib is not None:
        targets.append(
            (
                "gobln_arena_native_tcmalloc",
                "Gobln Arena Native (O2, `tcmalloc_min`)",
                ["env", f"LD_PRELOAD={tcmalloc_lib}", str(gob_nat)],
                gob_nat,
                "same binary as Gobln Arena Native (O2), `LD_PRELOAD` `tcmalloc_min`",
                f"tcmalloc_minimal ({tcmalloc_lib})",
                str(tcmalloc_lib),
            )
        )
    else:
        skipped.append(
            ("gobln_arena_native_tcmalloc", "libtcmalloc_minimal.so not installed")
        )

    # 3. Gobln Arena .cwasm
    if shutil.which("wasmtime"):
        gob_wasm = BUILD_DIR / "bt_gob_arena.wasm"
        gob_cwasm = BUILD_DIR / "bt_gob_arena.cwasm"
        run(
            [
                str(GOB_BIN),
                "build",
                "--target",
                "wasi",
                str(GOB_SRC),
                "-o",
                str(gob_wasm),
            ]
        )
        run(["wasmtime", "compile", str(gob_wasm), "-o", str(gob_cwasm)])
        targets.append(
            (
                "gobln_arena_cwasm",
                "Gobln Arena `.cwasm`",
                ["wasmtime", "run", "--allow-precompiled", str(gob_cwasm)],
                gob_cwasm,
                f"WASI + `wasmtime compile`, `Arena[Node]` (`.wasm`: {gob_wasm.stat().st_size} B)",
                "wasm_freelist",
                None,
            )
        )
    else:
        skipped.append(("gobln_arena_cwasm", "wasmtime not installed"))

    # 4-7. Rust Gen-Arena and Plain Vec-Index (O2 and O3, zero external crates)
    if shutil.which("rustc"):
        rust_o2 = BUILD_DIR / "bt_rust_arena_o2"
        rust_o3 = BUILD_DIR / "bt_rust_arena_o3"
        run(
            [
                "rustc",
                "--edition=2024",
                "-C",
                "opt-level=2",
                str(RUST_SRC),
                "-o",
                str(rust_o2),
            ]
        )
        run(
            [
                "rustc",
                "--edition=2024",
                "-C",
                "opt-level=3",
                str(RUST_SRC),
                "-o",
                str(rust_o3),
            ]
        )
        targets.append(
            (
                "rust_gen_o2",
                "Rust Gen-Arena (O2)",
                [str(rust_o2), "--mode", "gen"],
                rust_o2,
                "`-C opt-level=2`, `Vec<GenSlot>` + gen check, `black_box(MAX_DEPTH)`",
                "glibc",
                None,
            )
        )
        targets.append(
            (
                "rust_gen_o3",
                "Rust Gen-Arena (O3)",
                [str(rust_o3), "--mode", "gen"],
                rust_o3,
                "`-C opt-level=3`, `Vec<GenSlot>` + gen check, `black_box(MAX_DEPTH)`",
                "glibc",
                None,
            )
        )
        targets.append(
            (
                "rust_plain_o2",
                "Rust Plain Vec-Index (O2) [ref]",
                [str(rust_o2), "--mode", "plain"],
                rust_o2,
                "`-C opt-level=2`, `Vec<PlainNode>` (no gen check) [ref]",
                "glibc",
                None,
            )
        )
        targets.append(
            (
                "rust_plain_o3",
                "Rust Plain Vec-Index (O3) [ref]",
                [str(rust_o3), "--mode", "plain"],
                rust_o3,
                "`-C opt-level=3`, `Vec<PlainNode>` (no gen check) [ref]",
                "glibc",
                None,
            )
        )
    else:
        skipped.append(("rust_arena", "rustc not installed"))

    rec_ref = (
        json.loads(REC_ENUM_REF_JSON.read_text())
        if REC_ENUM_REF_JSON.is_file()
        else None
    )
    expected_stdout = rec_ref["stdout"] if rec_ref else None

    print("==> Verifying byte-identical stdout across all targets...")
    ref_out: str | None = expected_stdout
    ref_label = str(REC_ENUM_REF_JSON.name) if expected_stdout is not None else ""
    for _, label, cmd, _, _, _, _ in targets:
        proc = run(cmd, capture=True)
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
        print(
            "NOTE: hyperfine not installed; stdout parity verified, skipping timing run."
        )
        return 0

    print(
        f"==> Timing {len(targets)} targets with hyperfine (warmup={WARMUP}, runs={RUNS})..."
    )
    timings: dict[str, dict[str, object]] = {}
    for key, label, cmd, artifact, note, allocator, ld_preload in targets:
        hf_json = BUILD_DIR / f"hf_{key}.json"
        hf_cmd = [
            "hyperfine",
            "--style",
            "none",
            "--warmup",
            str(WARMUP),
            "--runs",
            str(RUNS),
            "--export-json",
            str(hf_json),
        ]
        if ld_preload is None:
            hf_cmd += ["--shell=none", shlex.join(cmd)]
        else:
            hf_cmd.append(shlex.join(cmd))
        run(hf_cmd)
        res = json.loads(hf_json.read_text())["results"][0]
        if "summary" in res and "time_wall_clock" in res["summary"]:
            tw = res["summary"]["time_wall_clock"]
            mem = res["summary"].get("memory_peak_resident")
            runs_ms = [
                m["time_wall_clock"]["value"] * 1000.0 for m in res["measurements"]
            ]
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
            "allocator": allocator,
            "ld_preload": ld_preload,
            "note": note,
        }

    rust_gen_o2_med = (
        timings["rust_gen_o2"]["median_ms"] if "rust_gen_o2" in timings else None
    )
    rust_plain_o2_med = (
        timings["rust_plain_o2"]["median_ms"] if "rust_plain_o2" in timings else None
    )
    gob_nat_med = timings["gobln_arena_native"]["median_ms"]

    env_meta = {
        "date": dt.date.today().isoformat(),
        "git_head": short_sha,
        "cpu": cpu_model(),
        "nproc": os.cpu_count(),
        "os": first_line(["uname", "-srm"]),
        "rustc": first_line(["rustc", "--version"]),
        "wasmtime": first_line(["wasmtime", "--version"]),
        "hyperfine": first_line(["hyperfine", "--version"]),
        "tcmalloc_minimal": str(tcmalloc_lib) if tcmalloc_lib is not None else None,
        "min_depth": MIN_DEPTH,
        "max_depth": MAX_DEPTH,
        "warmup": WARMUP,
        "runs": RUNS,
    }

    layout_verdict = {
        "verdict": "PARTIALLY_BOXED",
        "arena_backing": "IrType::VecPtr (direct Vec[T], no Slot[T] wrapper, no runtime generation counter)",
        "id_representation": "IrType::I64 (append-only index, opaque in type system; no integer-to-Id cast)",
        "get_return": "T directly via IrInst::VecGetRaw (no Option[T] wrapping)",
        "chosen_node_type": "enum Node { Leaf, Branch(Id[Node], Id[Node]) }",
        "leaf_storage": "unboxed .rodata / static_data immortal sentinel (rc = -1, 0 B heap object, 8 B VecPtr slot)",
        "branch_storage": "heap-allocated EnumPtr (gob_alloc_uninit(32), 48 B glibc chunk + 8 B VecPtr slot)",
        "extra_ir_overhead": [
            "make_tree returns (Arena[Node], Id[Node]) which heap-allocates tuple struct #4 (__Tuple4, gob_alloc_uninit(32)) per call and drops it in the caller.",
            "check_tree emits RcInc/RcDec on the EnumPtr retrieved from VecGetRaw on every node visit (VecGetRaw is excluded from compute_borrowed_children).",
            "check_tree requires `with(Diverge)` because Id[Node] is an opaque handle rather than a structural match subterm.",
        ],
        "source_evidence": [
            "stdlib/collections/arena.gob:1-42",
            "crates/gobln-ir/src/lower.rs:401,416,5414,5592,5707-5746",
            "crates/gobln-ir/src/layout.rs:65-122",
        ],
    }

    notes = [
        "Per-tree Arena lifecycle: every tree (stretch depth 19, long-lived depth 18, and every iteration in the depth 4..18 loop) creates and drops its own fresh Arena. No single append-only arena is reused across trees.",
        "Slot model parity: both Gobln `Arena[Node]` and Rust `--mode gen` / `--mode plain` allocate one slot per `Leaf` and one slot per `Branch` (`2^(d+1) - 1` slots per tree) using default `new()` / `Vec::new()` (no `with_capacity`, since `stdlib/collections/arena.gob` has none).",
        "Layout verdict (`PARTIALLY_BOXED`): `Arena[T]` lowers directly to `VecPtr` (`Vec[T]`) and `Id[T]` lowers to `I64` with zero `Slot[T]` wrapper and zero `Option[T]` wrapping on `get`. Pure-scalar structs are inline POD in `Vec`, but because `Id[Node]` is opaque (no sentinel `Id` constructor), recursive tree `Node` uses `enum Node { Leaf, Branch(Id[Node], Id[Node]) }` — `Leaf` is an unboxed sentinel (0 B heap) while `Branch` is a heap-allocated `EnumPtr` (`32 B` / `48 B` glibc chunk), and returning `(Arena[Node], Id[Node])` allocates a `32 B` tuple struct per `make_tree` call.",
        "Generational check note: `stdlib/collections/arena.gob:1` describes `Arena[T]` as generational, but because it is append-only (no `remove`), the current lowering omits any runtime generation field/check. Rust `--mode gen` includes a `u32` generation check in `get(&self, id) -> Option<GenNode>` (primary generational-arena counterpart); Rust `--mode plain` is a raw `Vec<PlainNode>` + `usize` index reference with no generation counter.",
        "Stdout uses exact CLBG tab-separated lines and was verified byte-for-byte identical across all targets and against `bench/results/binary_trees_compare_9dd90f5.json`.",
    ]

    rec_context = None
    if rec_ref is not None:
        rec_context = {
            "source_json": str(REC_ENUM_REF_JSON.relative_to(ROOT)),
            "git_head": rec_ref["env"]["git_head"],
            "targets": {
                k: {
                    "label": v["label"],
                    "median_ms": v["median_ms"],
                    "peak_rss_mib": v.get("peak_rss_mib"),
                    "allocator": v.get(
                        "allocator", "glibc" if "native" in k or "rust" in k else None
                    ),
                }
                for k, v in rec_ref["timings"].items()
                if k
                in (
                    "gobln_native",
                    "gobln_native_tcmalloc",
                    "gobln_cwasm",
                    "rust_o2",
                    "rust_o2_tcmalloc",
                )
            },
        }

    summary = {
        "env": env_meta,
        "stdout": ref_out,
        "layout_verdict": layout_verdict,
        "timings": timings,
        "skipped": skipped,
        "notes": notes,
        "recursive_enum_context": rec_context,
    }
    json_out = RESULTS_DIR / f"binary_trees_arena_compare_{short_sha}.json"
    md_out = RESULTS_DIR / f"binary_trees_arena_compare_{short_sha}.md"
    json_out.write_text(json.dumps(summary, indent=2) + "\n")

    lines = [
        f"# `binary_trees_arena` (Per-Tree Arena, `MIN_DEPTH={MIN_DEPTH}`, `MAX_DEPTH={MAX_DEPTH}`) Comparison (`{short_sha}`)",
        "",
        f"- **Commit:** `{short_sha}`",
        f"- **Host:** `{env_meta['cpu']}` ({env_meta['nproc']}T), `{env_meta['os']}`",
        f"- **Toolchains:** `gob` release (telemetry-free `libgobln_runtime.a`), `{env_meta['rustc']}`, `{env_meta['wasmtime']}`, `{env_meta['hyperfine']}`"
        + (f", `tcmalloc_minimal: {tcmalloc_lib}`" if tcmalloc_lib is not None else ""),
        f"- **Protocol:** byte-identical stdout verified across all targets (and vs `binary_trees_compare_9dd90f5.json`) → `hyperfine --warmup {WARMUP} --runs {RUNS}` (`--shell=none` for direct targets; `env LD_PRELOAD=...` for `tcmalloc_min`)",
        f"- **Gobln `Arena[T]` layout verdict:** **`{layout_verdict['verdict']}`**",
        "",
        "## Arena Timing Table",
        "",
        "| Target | Median (ms) | Mean ± Stddev (ms) | Min..Max (ms) | Peak RSS (MiB) | vs Rust Gen O2 | vs Rust Plain O2 | vs Gobln Arena Native | Artifact | Allocator / Notes |",
        "| :--- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | :--- |",
    ]
    for key, _, _, _, _, _, _ in targets:
        t = timings[key]
        med = float(t["median_ms"])
        rss = (
            f"{float(t['peak_rss_mib']):.1f}"
            if t.get("peak_rss_mib") is not None
            else "-"
        )
        rgen = f"{med / float(rust_gen_o2_med):.2f}x" if rust_gen_o2_med else "-"
        rpln = f"{med / float(rust_plain_o2_med):.2f}x" if rust_plain_o2_med else "-"
        rg = f"{med / float(gob_nat_med):.2f}x"
        lines.append(
            f"| **{t['label']}** | **{med:.2f}** | {float(t['mean_ms']):.2f} ± {float(t['stddev_ms']):.2f} | "
            f"{float(t['min_ms']):.2f}..{float(t['max_ms']):.2f} | {rss} | {rgen} | {rpln} | {rg} | "
            f"`{int(t['artifact_bytes']):,} B` | {t['note']} |"
        )
    if skipped:
        lines += ["", "## Skipped Targets", ""]
        for k, reason in skipped:
            lines.append(f"- `{k}`: {reason}")
    if rec_context is not None:
        lines += [
            "",
            f"## Context: Recursive-`enum` Baseline (`{rec_context['git_head']}`, read-only reference)",
            "",
            "> Separate workload/representation from `binary_trees_arena` — shown for context only, not ranked above.",
            "",
            "| Target | Median (ms) | Peak RSS (MiB) |",
            "| :--- | ---: | ---: |",
        ]
        for _, v in rec_context["targets"].items():
            rss = (
                f"{float(v['peak_rss_mib']):.1f}"
                if v.get("peak_rss_mib") is not None
                else "-"
            )
            lines.append(f"| {v['label']} | {float(v['median_ms']):.2f} | {rss} |")
    lines += [
        "",
        "## Step 0 `Arena[T]` Layout & IR Findings",
        "",
        f"- **Verdict:** `{layout_verdict['verdict']}`",
        f"- **Backing:** {layout_verdict['arena_backing']} (`lower.rs:416,5414,5592,5707-5746`)",
        f"- **Handle:** {layout_verdict['id_representation']} (`lower.rs:401`)",
        f"- **`get` return:** {layout_verdict['get_return']} (`lower.rs:5734-5746`)",
        f"- **Chosen `Node`:** `{layout_verdict['chosen_node_type']}`",
        f"- **`Leaf`:** {layout_verdict['leaf_storage']}",
        f"- **`Branch`:** {layout_verdict['branch_storage']}",
    ]
    for item in layout_verdict["extra_ir_overhead"]:
        lines.append(f"- **Extra IR overhead:** {item}")
    lines += [
        "",
        "## Methodology & Fairness Notes",
        "",
    ]
    for n in notes:
        lines.append(f"- {n}")
    lines += [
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
