pub mod borrow;
pub mod dce;
pub mod effects;
pub mod fusion;
pub mod ir;
pub mod layout;
pub mod lower;
pub mod opt;
pub mod rc;
pub mod sroa;
pub mod unbox_tuple_ret;

pub use borrow::infer_borrows;
pub use dce::{compute_required_runtime_features, eliminate_dead_code};
pub use effects::{CallGraphSccs, FnEffectFlags, compute_call_graph_sccs, compute_fn_effect_flags};
pub use ir::{
    ArrayLayoutId, BasicBlock, BlockId, DictId, EnumId, EnumLayout, FieldLayout, FusedBufKind,
    FuncId, HostOp,
    InlineArrayLayout, IrBigIntBinaryOp, IrBigIntUnaryOp, IrBinOp, IrBitUnaryOp, IrDbTxOp,
    IrExternFn,
    IrFunction, IrInst, IrMathF64BinaryOp, IrMathF64UnaryOp, IrModule, IrTest, IrType, IrUnOp,
    LocalId, Ownership, RcKind, SoaColArg, SourceLoc, SourceLocId, StringId, StructId,
    StructLayout,
    Terminator, TraitDict, VariantLayout,
};
pub use layout::{
    MAX_INLINE_POD_BYTES, MAX_INLINE_POD_FIELDS, PodTarget, PodVecLayout, is_inline_pod_struct,
    pod_vec_elem_layout,
};
pub use lower::{
    OPTION_TAG_NONE, OPTION_TAG_SOME, RESULT_TAG_ERR, RESULT_TAG_OK, STEP_TAG_CONTINUE,
    STEP_TAG_STOP, lower_program, lower_program_for_reactor, lower_program_for_tests,
    lower_program_raw,
};
pub use opt::{
    OptOptions, forward_copy_vec_reads, fuse_pod_vec_accesses, hoist_vec_uniqueness_out_of_loops,
    optimize_pre_rc, optimize_vec_set_fields_and_bounds, total_ir_ops, version_scalar_vec_loops,
};
pub use rc::{
    inline_array_elem_needs_drop, insert_reference_counting, promote_escaping_inline_arrays,
};
pub use sroa::run_sroa;
pub use unbox_tuple_ret::unbox_direct_2tuple_returns;

#[cfg(test)]
mod tests {
    use gobln_syntax::parse_source;
    use gobln_typeck::check_program;

    use super::*;

    #[test]
    fn lowers_unified_tuples_zero_payload_enums_and_conversions() {
        let src = r#"
      type Point = (x: i64, y: i64) derive(Eq, Show);
      type Velocity = (dx: i64, dy: i64);

      enum Dir {
        North,
        South,
      }

      enum Shape {
        Circle(i64),
        Rect(Point),
      }

      fn score(s: Shape, d: Dir) -> i64 {
        let bonus = match d {
          Dir::North -> 1,
          Dir::South -> 2,
        };
        match s {
          Shape::Circle(r) -> r * r + bonus,
          Shape::Rect((w, h)) -> w * h + bonus,
        }
      }

      fn main() {
        let p: Point = (6, 7);
        let v = retag[Velocity](p);
        let _ = score(Shape::Rect((v.dx, v.dy)), Dir::North);
      }
    "#;
        let ast = parse_source("test.gob", src).expect("parse ok");
        let typed = check_program("test.gob", src, &ast).expect("typeck ok");
        let ir = lower_program(&typed);
        let point_layout = ir
            .structs
            .iter()
            .find(|s| s.name == "Point")
            .expect("Point layout");
        assert!(ir.structs.iter().any(|s| s.name == "Velocity"));
        assert_eq!(point_layout.total_size, 24);
        let dir_layout = ir
            .enums
            .iter()
            .find(|e| e.name == "Dir")
            .expect("Dir layout");
        let shape_layout = ir
            .enums
            .iter()
            .find(|e| e.name == "Shape")
            .expect("Shape layout");
        assert!(
            dir_layout.is_unit_only,
            "Dir must lower to zero-allocation scalar tag"
        );
        assert!(!shape_layout.is_unit_only, "Shape has payloads");
        assert!(ir.entry_func.is_some());
        assert!(ir.dump().contains("scalar-tag"));
    }

    #[test]
    fn loop_fusion_eliminates_all_intermediate_vecs_and_dce_prunes_unused_stdlib() {
        let src = r#"
      use std::collections::vec::{collect, fold, skip_while, take_while};

      fn main() {
        let _ = (0..100)
          .collect(|x| { guard x % 2 == 0; x * 3 })
          .skip_while(|y| y < 10)
          .take_while(|y| y < 50)
          .fold(0, |acc, y| acc + y);
      }
    "#;
        let ast = parse_source("fusion.gob", src).expect("parse ok");
        let typed = check_program("fusion.gob", src, &ast).expect("typeck ok");
        // Before DCE, std.collections.vec functions (`unused_stdlib_helper`, etc.) are present:
        assert!(typed.functions.len() > 1);

        let ir = lower_program(&typed);
        // Reachability DCE must prune ALL unused stdlib functions, leaving ONLY `main`!
        assert_eq!(ir.functions.len(), 1, "DCE should keep only `main`");
        assert_eq!(ir.functions[0].name, "main");

        // Single-pass loop fusion: ZERO `VecNew` or `VecPush` instructions in `main`!
        for bb in &ir.functions[0].blocks {
            for inst in &bb.insts {
                assert!(
                    !matches!(inst, IrInst::VecNew { .. } | IrInst::VecPush { .. }),
                    "fused pipeline must allocate ZERO intermediate Vecs, found {inst:?}"
                );
            }
        }
    }

    #[test]
    fn pipeline_fusion_zero_alloc_for_filter_map_take_sum_and_single_loop() {
        let src = r#"
      fn main() {
        let _ = (1..1000)
          .filter(|x| x % 3 == 0 || x % 5 == 0)
          .map(|x| x * 2)
          .take(10)
          .sum();
      }
    "#;
        let ast = parse_source("euler_fusion.gob", src).expect("parse ok");
        let typed = check_program("euler_fusion.gob", src, &ast).expect("typeck ok");
        let ir = lower_program(&typed);
        assert_eq!(ir.functions.len(), 1, "DCE should keep only `main`");
        let main_fn = &ir.functions[0];
        assert_eq!(main_fn.name, "main");

        for bb in &main_fn.blocks {
            for inst in &bb.insts {
                assert!(
                    !matches!(
                        inst,
                        IrInst::VecNew { .. }
                            | IrInst::VecWithCapacity { .. }
                            | IrInst::VecPush { .. }
                            | IrInst::Call { .. }
                    ),
                    "fused filter.map.take.sum must have ZERO Vec allocations and ZERO calls, found {inst:?}"
                );
            }
        }

        // Count true DFS back-edges in the CFG to verify the entire pipeline fused into a single loop.
        fn count_back_edges(blocks: &[BasicBlock], cur: usize, state: &mut [u8]) -> usize {
            state[cur] = 1; // visiting (on DFS stack)
            let mut back = 0;
            let succs: Vec<usize> = match &blocks[cur].term {
                Terminator::Jump { target } => vec![target.0 as usize],
                Terminator::Branch {
                    then_bb, else_bb, ..
                } => vec![then_bb.0 as usize, else_bb.0 as usize],
                Terminator::Switch { cases, default, .. } => {
                    let mut v: Vec<usize> = cases.iter().map(|(_, b)| b.0 as usize).collect();
                    v.push(default.0 as usize);
                    v
                }
                Terminator::Return { .. }
                | Terminator::ReturnMulti { .. }
                | Terminator::Trap { .. }
                | Terminator::Unreachable => vec![],
            };
            for s in succs {
                if state[s] == 1 {
                    back += 1;
                } else if state[s] == 0 {
                    back += count_back_edges(blocks, s, state);
                }
            }
            state[cur] = 2; // visited
            back
        }
        let mut state = vec![0u8; main_fn.blocks.len()];
        let back_edges = count_back_edges(&main_fn.blocks, 0, &mut state);
        assert_eq!(
            back_edges, 1,
            "pipeline must fuse into a single loop (expected 1 CFG back-edge, got {back_edges})"
        );
    }

    #[test]
    fn pipeline_fusion_presizes_vec_and_inlines_named_functions() {
        let src = r#"
      fn double(x: i64) -> i64 {
        let k = 2;
        x * k
      }

      fn main() {
        let _ = (0..50)
          .drop(5)
          .map(double)
          .zip_with_index()
          .take(20)
          .collect();
      }
    "#;
        let ast = parse_source("presize_inline.gob", src).expect("parse ok");
        let typed = check_program("presize_inline.gob", src, &ast).expect("typeck ok");
        let ir = lower_program(&typed);

        // `double` was inlined directly into the fused loop, so DCE removes `double` too!
        assert_eq!(
            ir.functions.len(),
            1,
            "named callback `double` should be inlined and pruned by DCE"
        );
        let main_fn = &ir.functions[0];
        let mut vec_new_count = 0usize;
        let mut vec_cap_count = 0usize;
        let mut call_count = 0usize;
        for bb in &main_fn.blocks {
            for inst in &bb.insts {
                match inst {
                    IrInst::VecNew { .. } => vec_new_count += 1,
                    IrInst::VecWithCapacity { .. } => vec_cap_count += 1,
                    IrInst::Call { .. } => call_count += 1,
                    _ => {}
                }
            }
        }
        assert_eq!(
            vec_new_count, 0,
            "exact-size collect must not use un-sized VecNew"
        );
        assert_eq!(
            vec_cap_count, 1,
            "exact-size collect must allocate output Vec once with VecWithCapacity"
        );
        assert_eq!(
            call_count, 0,
            "named callback `double` must be inlined with ZERO Call instructions inside the fused loop"
        );
    }

    #[test]
    fn foldb_eliminates_step_boxing_and_scalarizes_tuple_state_in_loop() {
        let src = r#"
      fn main() {
        let (total, _, _) = (0..)
          .foldb((0, 1, 2), |(acc, a, b), _| {
            if b > 4000000 {
              Step::Stop((acc, a, b))
            } else {
              let next_acc = if b % 2 == 0 { acc + b } else { acc };
              Step::Continue((next_acc, b, a + b))
            }
          });
        assert(total >= 0);
      }
    "#;
        let ast = parse_source("euler2_ir.gob", src).expect("parse ok");
        let typed = check_program("euler2_ir.gob", src, &ast).expect("typeck ok");
        let ir = lower_program(&typed);
        assert_eq!(ir.functions.len(), 1);
        let main_fn = &ir.functions[0];

        let mut struct_new_count = 0usize;
        for bb in &main_fn.blocks {
            for inst in &bb.insts {
                assert!(
                    !matches!(
                        inst,
                        IrInst::EnumNew { .. }
                            | IrInst::EnumTag { .. }
                            | IrInst::EnumPayloadGet { .. }
                            | IrInst::VecNew { .. }
                            | IrInst::VecPush { .. }
                            | IrInst::Call { .. }
                    ),
                    "fused foldb must eliminate ALL Step enum boxing and intermediate Vecs, found {inst:?}"
                );
                if matches!(inst, IrInst::StructNew { .. }) {
                    struct_new_count += 1;
                }
            }
        }
        // Phase 2 pre-RC SROA eliminates even the post-loop exit tuple materialization.
        assert_eq!(
            struct_new_count, 0,
            "state tuple must be completely scalarized including post-loop exit (expected 0 StructNew, got {struct_new_count})"
        );
    }

    #[test]
    fn scan_presizes_vec_when_length_known_and_eachb_scanb_eliminate_step_boxing() {
        // 1. `scan` on exact-size pipeline allocates output Vec ONCE via `VecWithCapacity` (ZERO `VecNew`).
        let scan_src = r#"
      fn main() {
        let _ = (0..100).map(|x| x * 2).scan(0, |s, x| s + x).collect();
      }
    "#;
        let ast = parse_source("scan_cap.gob", scan_src).expect("parse ok");
        let typed = check_program("scan_cap.gob", scan_src, &ast).expect("typeck ok");
        let ir = lower_program(&typed);
        let main_fn = &ir.functions[0];
        let mut vec_new = 0usize;
        let mut vec_cap = 0usize;
        for bb in &main_fn.blocks {
            for inst in &bb.insts {
                if matches!(inst, IrInst::VecNew { .. }) {
                    vec_new += 1;
                }
                if matches!(inst, IrInst::VecWithCapacity { .. }) {
                    vec_cap += 1;
                }
            }
        }
        assert_eq!(vec_new, 0, "exact-size scan must not emit VecNew");
        assert_eq!(
            vec_cap, 1,
            "exact-size scan must emit exactly one VecWithCapacity"
        );

        // 2. `eachb` and `scanb` on `0..` eliminate ALL `Step` boxing (`EnumNew`/`EnumTag`/`EnumPayloadGet`).
        let break_src = r#"
      fn main() {
        (0..).eachb(|x| {
          if x >= 5 { Step::Stop(()) } else { Step::Continue(()) }
        });
        let _ = (0..).scanb(0, |s, x| {
          let ns = s + x;
          if ns >= 10 { Step::Stop(ns) } else { Step::Continue(ns) }
        }).collect();
      }
    "#;
        let ast2 = parse_source("break_ir.gob", break_src).expect("parse ok");
        let typed2 = check_program("break_ir.gob", break_src, &ast2).expect("typeck ok");
        let ir2 = lower_program(&typed2);
        for bb in &ir2.functions[0].blocks {
            for inst in &bb.insts {
                assert!(
                    !matches!(
                        inst,
                        IrInst::EnumNew { .. }
                            | IrInst::EnumTag { .. }
                            | IrInst::EnumPayloadGet { .. }
                    ),
                    "fused eachb/scanb must eliminate ALL Step enum boxing, found {inst:?}"
                );
            }
        }
    }

    #[test]
    fn perceus_fbip_inserts_rc_inc_only_for_shared_and_not_for_unique_pipeline() {
        // Unique pipeline: `v` consumed at last use -> ZERO RcInc on VecPush!
        let unique_src = r#"
      fn main() {
        let v: Vec[i64] = [1, 2, 3].(vec::push)(4).(vec::push)(5);
        assert(vec::len(v) == 5usize);
      }
    "#;
        let ast = parse_source("unique.gob", unique_src).expect("parse ok");
        let typed = check_program("unique.gob", unique_src, &ast).expect("typeck ok");
        let ir = lower_program(&typed);
        let rc_incs: usize = ir.functions[0]
            .blocks
            .iter()
            .flat_map(|b| &b.insts)
            .filter(|i| matches!(i, IrInst::RcInc { .. }))
            .count();
        let rc_decs: usize = ir.functions[0]
            .blocks
            .iter()
            .flat_map(|b| &b.insts)
            .filter(|i| matches!(i, IrInst::RcDec { .. }))
            .count();
        assert_eq!(rc_incs, 0, "unique FBIP pipeline must emit ZERO RcInc");
        assert!(
            rc_decs >= 1,
            "unique Vec must be deterministically freed via RcDec at last use"
        );

        // Shared value: `v1` used after `vec.push(v1, 4)` -> MUST emit RcInc so CoW triggers!
        let shared_src = r#"
      fn main() {
        let v1: Vec[i64] = [1, 2, 3];
        let v2 = vec::push(v1, 4);
        assert(vec::len(v1) + vec::len(v2) == 7usize);
      }
    "#;
        let ast2 = parse_source("shared.gob", shared_src).expect("parse ok");
        let typed2 = check_program("shared.gob", shared_src, &ast2).expect("typeck ok");
        let ir2 = lower_program(&typed2);
        let rc_incs2: usize = ir2.functions[0]
            .blocks
            .iter()
            .flat_map(|b| &b.insts)
            .filter(|i| matches!(i, IrInst::RcInc { .. }))
            .count();
        assert!(
            rc_incs2 >= 1,
            "shared Vec must emit RcInc before vec::push to trigger CoW"
        );
    }

    #[test]
    fn rev_fuses_direct_sources_zero_alloc_and_uses_fbip_vec_reverse() {
        // 1. Range / Array / Vec directly followed by `rev()` + consumer -> ZERO intermediate Vecs!
        let zero_alloc_src = r#"
      fn rev_range_sum() -> i64 {
        (0..10).rev().map(|x| x * 2).sum()
      }
      fn rev_arr_sum() -> i64 {
        [1, 2, 3, 4].rev().fold(0, |a, x| a * 10 + x)
      }
      fn rev_vec_sum(xs: Vec[i64]) -> i64 {
        xs.rev().map(|x| x + 1).sum()
      }
      fn main() {
        let v: Vec[i64] = [10, 20, 30];
        let _ = rev_range_sum() + rev_arr_sum() + rev_vec_sum(v);
      }
    "#;
        let ast = parse_source("rev_fuse.gob", zero_alloc_src).expect("parse ok");
        let typed = check_program("rev_fuse.gob", zero_alloc_src, &ast).expect("typeck ok");
        let mut ir = lower_program_raw(&typed);
        optimize_pre_rc(
            &mut ir,
            &OptOptions {
                inline: false,
                ..OptOptions::default()
            },
        );
        infer_borrows(&mut ir);
        insert_reference_counting(&mut ir);
        eliminate_dead_code(&mut ir, false);
        for name in ["rev_range_sum", "rev_arr_sum", "rev_vec_sum"] {
            let f = ir.functions.iter().find(|f| f.name == name).expect(name);
            let has_vec_alloc = f.blocks.iter().flat_map(|b| &b.insts).any(|i| {
                matches!(
                    i,
                    IrInst::VecNew { .. }
                        | IrInst::VecWithCapacity { .. }
                        | IrInst::VecPush { .. }
                        | IrInst::VecReverse { .. }
                )
            });
            assert!(
                !has_vec_alloc,
                "`{name}` must fuse `rev()` with ZERO intermediate Vec allocations"
            );
        }

        // 2. Standalone `rev(v)` on unique Vec emits `VecReverse` with ZERO RcInc (FBIP in-place)!
        let fbip_src = r#"
      fn main() {
        let v: Vec[i64] = [1, 2, 3, 4];
        let r = rev(v);
        assert(vec::len(r) == 4usize);
      }
    "#;
        let ast2 = parse_source("rev_fbip.gob", fbip_src).expect("parse ok");
        let typed2 = check_program("rev_fbip.gob", fbip_src, &ast2).expect("typeck ok");
        let ir2 = lower_program(&typed2);
        let main_fn = &ir2.functions[0];
        assert!(
            main_fn
                .blocks
                .iter()
                .flat_map(|b| &b.insts)
                .any(|i| matches!(i, IrInst::VecReverse { .. })),
            "standalone `rev(v)` must lower to `IrInst::VecReverse`"
        );
        let rc_incs: usize = main_fn
            .blocks
            .iter()
            .flat_map(|b| &b.insts)
            .filter(|i| matches!(i, IrInst::RcInc { .. }))
            .count();
        assert_eq!(
            rc_incs, 0,
            "unique `rev(v)` must emit ZERO RcInc so reversal runs in-place"
        );
    }
}
