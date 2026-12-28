# `binary_trees_arena` (Per-Tree Arena, `MIN_DEPTH=4`, `MAX_DEPTH=18`) Comparison (`0c880e5`)

- **Commit:** `0c880e5`
- **Host:** `AMD Ryzen 5 5600G with Radeon Graphics` (12T), `Linux 7.3.9-arch1-1 x86_64`
- **Toolchains:** `gob` release (telemetry-free `libgobln_runtime.a`), `rustc 1.102.0-nightly (8eb778d04 2026-11-12)`, `wasmtime 52.0.1 (f2806c6e8 2026-12-22)`, `hyperfine 2.0.0`, `tcmalloc_minimal: /usr/lib/libtcmalloc_minimal.so.4`
- **Protocol:** byte-identical stdout verified across all targets (and vs `binary_trees_compare_9dd90f5.json`) → `hyperfine --warmup 1 --runs 5` (`--shell=none` for direct targets; `env LD_PRELOAD=...` for `tcmalloc_min`)
- **Gobln `Arena[T]` layout verdict:** **`PARTIALLY_BOXED`**

## Arena Timing Table

| Target                                      | Median (ms) | Mean ± Stddev (ms) |    Min..Max (ms) | Peak RSS (MiB) | vs Rust Gen O2 | vs Rust Plain O2 | vs Gobln Arena Native |      Artifact | Allocator / Notes                                                                |
| :------------------------------------------ | ----------: | -----------------: | ---------------: | -------------: | -------------: | ---------------: | --------------------: | ------------: | :------------------------------------------------------------------------------- |
| **Gobln Arena Native (O2)**                 | **1788.97** |     1789.37 ± 9.89 | 1779.83..1802.92 |           35.0 |          4.02x |            5.59x |                 1.00x | `5,750,536 B` | `Arena[Node]` (`VecPtr`), unboxed `Leaf` sentinel, boxed `Branch` & tuple return |
| **Gobln Arena Native (O2, `tcmalloc_min`)** | **1479.97** |    1484.86 ± 34.52 | 1451.16..1529.72 |           33.7 |          3.32x |            4.62x |                 0.83x | `5,750,536 B` | same binary as Gobln Arena Native (O2), `LD_PRELOAD` `tcmalloc_min`              |
| **Gobln Arena `.cwasm`**                    | **2428.06** |    2437.73 ± 26.65 | 2409.45..2474.32 |           50.6 |          5.45x |            7.58x |                 1.36x |    `95,888 B` | WASI + `wasmtime compile`, `Arena[Node]` (`.wasm`: 25944 B)                      |
| **Rust Gen-Arena (O2)**                     |  **445.19** |     452.19 ± 22.13 |   427.73..476.79 |           56.1 |          1.00x |            1.39x |                 0.25x | `4,621,208 B` | `-C opt-level=2`, `Vec<GenSlot>` + gen check, `black_box(MAX_DEPTH)`             |
| **Rust Gen-Arena (O3)**                     |  **465.55** |     460.93 ± 13.82 |   443.83..474.98 |           56.0 |          1.05x |            1.45x |                 0.26x | `4,621,240 B` | `-C opt-level=3`, `Vec<GenSlot>` + gen check, `black_box(MAX_DEPTH)`             |
| **Rust Plain Vec-Index (O2) [ref]**         |  **320.17** |      316.49 ± 9.67 |   299.38..322.83 |           26.2 |          0.72x |            1.00x |                 0.18x | `4,621,208 B` | `-C opt-level=2`, `Vec<PlainNode>` (no gen check) [ref]                          |
| **Rust Plain Vec-Index (O3) [ref]**         |  **308.45** |      309.08 ± 5.89 |   301.51..318.04 |           26.3 |          0.69x |            0.96x |                 0.17x | `4,621,240 B` | `-C opt-level=3`, `Vec<PlainNode>` (no gen check) [ref]                          |

## Context: Recursive-`enum` Baseline (`9dd90f5`, read-only reference)

> Separate workload/representation from `binary_trees_arena` — shown for context only, not ranked above.

| Target                                | Median (ms) | Peak RSS (MiB) |
| :------------------------------------ | ----------: | -------------: |
| Gobln Native (O2)                     |      748.55 |           27.0 |
| Gobln Native (O2, `tcmalloc_min`)     |      493.17 |           25.7 |
| Gobln `.cwasm`                        |      659.23 |           26.5 |
| Rust `Box` (O2)                       |     1799.66 |           34.0 |
| Rust `Box` (O2, `tcmalloc_min`) [ref] |      844.46 |           25.2 |
| OCaml (`-O2`)                         |      407.30 |           25.1 |
| Koka (`-O2`)                          |      255.75 |           15.4 |

## Step 0 `Arena[T]` Layout & IR Findings

- **Verdict:** `PARTIALLY_BOXED`
- **Backing:** IrType::VecPtr (direct Vec[T], no Slot[T] wrapper, no runtime generation counter) (`lower.rs:416,5414,5592,5707-5746`)
- **Handle:** IrType::I64 (append-only index, opaque in type system; no integer-to-Id cast) (`lower.rs:401`)
- **`get` return:** T directly via IrInst::VecGetRaw (no Option[T] wrapping) (`lower.rs:5734-5746`)
- **Chosen `Node`:** `enum Node { Leaf, Branch(Id[Node], Id[Node]) }`
- **`Leaf`:** unboxed .rodata / static_data immortal sentinel (rc = -1, 0 B heap object, 8 B VecPtr slot)
- **`Branch`:** heap-allocated EnumPtr (gob_alloc_uninit(32), 48 B glibc chunk + 8 B VecPtr slot)
- **Extra IR overhead:** make_tree returns (Arena[Node], Id[Node]) which heap-allocates tuple struct #4 (__Tuple4, gob_alloc_uninit(32)) per call and drops it in the caller.
- **Extra IR overhead:** check_tree emits RcInc/RcDec on the EnumPtr retrieved from VecGetRaw on every node visit (VecGetRaw is excluded from compute_borrowed_children).
- **Extra IR overhead:** check_tree requires `with(Diverge)` because Id[Node] is an opaque handle rather than a structural match subterm.

## Methodology & Fairness Notes

- Per-tree Arena lifecycle: every tree (stretch depth 19, long-lived depth 18, and every iteration in the depth 4..18 loop) creates and drops its own fresh Arena. No single append-only arena is reused across trees.
- Slot model parity: both Gobln `Arena[Node]` and Rust `--mode gen` / `--mode plain` allocate one slot per `Leaf` and one slot per `Branch` (`2^(d+1) - 1` slots per tree) using default `new()` / `Vec::new()` (no `with_capacity`, since `stdlib/collections/arena.gob` has none).
- Layout verdict (`PARTIALLY_BOXED`): `Arena[T]` lowers directly to `VecPtr` (`Vec[T]`) and `Id[T]` lowers to `I64` with zero `Slot[T]` wrapper and zero `Option[T]` wrapping on `get`. Pure-scalar structs are inline POD in `Vec`, but because `Id[Node]` is opaque (no sentinel `Id` constructor), recursive tree `Node` uses `enum Node { Leaf, Branch(Id[Node], Id[Node]) }` — `Leaf` is an unboxed sentinel (0 B heap) while `Branch` is a heap-allocated `EnumPtr` (`32 B` / `48 B` glibc chunk), and returning `(Arena[Node], Id[Node])` allocates a `32 B` tuple struct per `make_tree` call.
- Generational check note: `stdlib/collections/arena.gob:1` describes `Arena[T]` as generational, but because it is append-only (no `remove`), the current lowering omits any runtime generation field/check. Rust `--mode gen` includes a `u32` generation check in `get(&self, id) -> Option<GenNode>` (primary generational-arena counterpart); Rust `--mode plain` is a raw `Vec<PlainNode>` + `usize` index reference with no generation counter.
- Stdout uses exact CLBG tab-separated lines and was verified byte-for-byte identical across all targets and against `bench/results/binary_trees_compare_9dd90f5.json`.

## Verified Stdout

```text
stretch tree of depth 19	 check: 1048575
262144	 trees of depth 4	 check: 8126464
65536	 trees of depth 6	 check: 8323072
16384	 trees of depth 8	 check: 8372224
4096	 trees of depth 10	 check: 8384512
1024	 trees of depth 12	 check: 8387584
256	 trees of depth 14	 check: 8388352
64	 trees of depth 16	 check: 8388544
16	 trees of depth 18	 check: 8388592
long lived tree of depth 18	 check: 524287
```
