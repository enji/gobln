//! Bidirectional synchronization checks between `library/std/*.gob` and `gobln-typeck`
//! (`spec/docgen.md`, Section 2).

use std::collections::{BTreeMap, BTreeSet};

use gobln_syntax::ast::{FnSig, Item};
use gobln_syntax::diagnostic::{E0604_BUILTIN_STUB_MISMATCH, E0605_PRELUDE_MISMATCH};
use gobln_syntax::{Diagnostic, Span, parse_stdlib_source};
use gobln_typeck::{BuiltinFnSpec, PreludeSymbol};

use crate::render::{Subst, render_bound_with, render_effect_ref_with, render_type_with};
use crate::{BuiltinStub, PRELUDE_FILE, Stdlib, TRAITS_FILE};

/// Alpha-normalized signature used to compare a `library/std/` stub against a `gobln-typeck` spec
/// independently of generic type parameter names (e.g. `A` vs `Acc`) and parameter labels.
#[derive(Debug, Clone, PartialEq, Eq)]
struct NormalizedSig {
    type_param_bounds: Vec<Vec<String>>,
    param_types: Vec<String>,
    ret_type: String,
    effects: Vec<String>,
}

fn normalize_sig(sig: &FnSig) -> NormalizedSig {
    let mut subst = Subst::new();
    for (idx, gp) in sig.type_params.iter().enumerate() {
        subst.insert(gp.name.clone(), format!("#{idx}"));
    }
    let type_param_bounds = sig
        .type_params
        .iter()
        .map(|gp| {
            let mut bs: Vec<String> = gp
                .bounds
                .iter()
                .map(|b| render_bound_with(b, &subst))
                .collect();
            bs.sort();
            bs
        })
        .collect();
    let param_types = sig
        .params
        .iter()
        .map(|p| render_type_with(&p.ty, &subst))
        .collect();
    let ret_type = render_type_with(&sig.ret_type, &subst);
    let mut effects: Vec<String> = sig
        .effects
        .iter()
        .map(|e| render_effect_ref_with(e, &subst))
        .collect();
    effects.sort();
    NormalizedSig {
        type_param_bounds,
        param_types,
        ret_type,
        effects,
    }
}

fn parse_expected_sig(spec: &BuiltinFnSpec) -> Result<FnSig, String> {
    let synthetic = format!("builtin fn {};\n", spec.signature);
    let prog = parse_stdlib_source("<gobln-typeck::BUILTIN_FNS>", &synthetic).map_err(|diags| {
        format!(
            "invalid registry signature `{}`: {}",
            spec.signature, diags[0].message
        )
    })?;
    match prog.items.into_iter().next() {
        Some(Item::BuiltinFn(sig)) => Ok(sig),
        _ => Err(format!(
            "registry signature `{}` did not parse as `builtin fn`",
            spec.signature
        )),
    }
}

fn describe_mismatch(expected: &NormalizedSig, actual: &NormalizedSig) -> Vec<&'static str> {
    let mut reasons = Vec::new();
    if expected.type_param_bounds.len() != actual.type_param_bounds.len() {
        reasons.push("generic parameter count");
    } else if expected.type_param_bounds != actual.type_param_bounds {
        reasons.push("generic trait bounds");
    }
    if expected.param_types.len() != actual.param_types.len() {
        reasons.push("parameter arity");
    } else if expected.param_types != actual.param_types {
        reasons.push("parameter types");
    }
    if expected.ret_type != actual.ret_type {
        reasons.push("return type");
    }
    if expected.effects != actual.effects {
        reasons.push("`with(...)` effects");
    }
    reasons
}

/// Checks bidirectional synchronization between `builtin fn` stubs in `stdlib` and the compiler's
/// `registry` (`gobln_typeck::BUILTIN_FNS`), allowing stubs in `planned` during incremental rollout.
pub fn check_builtin_sync(
    stdlib: &Stdlib,
    registry: &[BuiltinFnSpec],
    planned: &[&str],
) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    let planned_set: BTreeSet<&str> = planned.iter().copied().collect();

    // Index stdlib stubs by `(module, name, param_types)` so distinct modules may declare
    // domain-specific builtins with the same name (e.g. `std.math.abs(f64)` and
    // `std.bigint.abs(BigInt)`), while still rejecting duplicate overloads in the same module.
    let mut stubs_by_mod_name: BTreeMap<(&str, &str), Vec<(&BuiltinStub, NormalizedSig)>> =
        BTreeMap::new();
    let mut stubs_by_sig: BTreeMap<(&str, &str, Vec<String>), &BuiltinStub> = BTreeMap::new();
    for stub in &stdlib.stubs {
        let norm = normalize_sig(&stub.sig);
        if let Some(prev) = stubs_by_sig.insert(
            (
                stub.module.as_str(),
                stub.sig.name.as_str(),
                norm.param_types.clone(),
            ),
            stub,
        ) {
            out.push(
        stdlib
          .diag(
            E0604_BUILTIN_STUB_MISMATCH,
            format!(
              "duplicate `builtin fn {}` stub with identical parameter types (also declared in `{}`)",
              stub.sig.name, prev.file
            ),
            &stub.file,
            stub.sig.span,
            &format!("module/builtin_fn:{}", stub.sig.name),
          )
          .with_hint("Keep each `builtin fn` overload unique by `(module, name, param_types)`."),
      );
        }
        stubs_by_mod_name
            .entry((stub.module.as_str(), stub.sig.name.as_str()))
            .or_default()
            .push((stub, norm));
    }

    let mut reg_specs_by_mod_name: BTreeMap<(&str, &str), Vec<&BuiltinFnSpec>> = BTreeMap::new();
    for spec in registry {
        reg_specs_by_mod_name
            .entry((spec.module, spec.name))
            .or_default()
            .push(spec);
    }
    let mut matched_stub_sigs: BTreeSet<(&str, &str, Vec<String>)> = BTreeSet::new();

    // Rule 1 & 3: Every registered builtin overload has a stub with an exact matching signature in the expected module.
    for ((module, name), specs) in &reg_specs_by_mod_name {
        let stubs = stubs_by_mod_name.get(&(*module, *name));
        for spec in specs {
            let expected_sig = match parse_expected_sig(spec) {
                Ok(sig) => sig,
                Err(msg) => {
                    let file = stdlib.file_for_module(spec.module);
                    out.push(stdlib.diag(
                        E0604_BUILTIN_STUB_MISMATCH,
                        msg,
                        &file,
                        Span::new(0, 0),
                        &format!("module/builtin_fn:{}", spec.name),
                    ));
                    continue;
                }
            };
            let exp_norm = normalize_sig(&expected_sig);

            let matched = stubs.and_then(|list| {
                if specs.len() == 1 && list.len() == 1 {
                    Some(&list[0])
                } else {
                    list.iter()
                        .find(|(_, act_norm)| act_norm.param_types == exp_norm.param_types)
                }
            });

            let Some((stub, act_norm)) = matched else {
                let file = stdlib.file_for_module(spec.module);
                out.push(
          stdlib
            .diag(
              E0604_BUILTIN_STUB_MISMATCH,
              format!(
                "compiler builtin `{}` (expected in `{}`) has no `builtin fn` stub in `{}/`",
                spec.signature, spec.module, stdlib.root
              ),
              &file,
              Span::new(0, 0),
              &format!("module/builtin_fn:{}", spec.name),
            )
            .with_expected(format!("builtin fn {};", spec.signature))
            .with_hint(format!("Add a documented `builtin fn {};` stub to `{file}`.", spec.signature)),
        );
                continue;
            };

            matched_stub_sigs.insert((
                stub.module.as_str(),
                stub.sig.name.as_str(),
                act_norm.param_types.clone(),
            ));

            if stub.module != spec.module {
                out.push(
          stdlib
            .diag(
              E0604_BUILTIN_STUB_MISMATCH,
              format!(
                "`builtin fn {}` is declared in `{}` but `gobln-typeck` expects it in `{}`",
                spec.name, stub.module, spec.module
              ),
              &stub.file,
              stub.sig.span,
              &format!("module/builtin_fn:{}", spec.name),
            )
            .with_expected(spec.module)
            .with_actual(stub.module.clone()),
        );
            }

            if &exp_norm != act_norm {
                let diffs = describe_mismatch(&exp_norm, act_norm).join(", ");
                let actual_rendered = crate::render_fn_signature(
                    &stub.sig.name,
                    &stub.sig.type_params,
                    &stub.sig.params,
                    &stub.sig.ret_type,
                    &stub.sig.effects,
                );
                out.push(
          stdlib
            .diag(
              E0604_BUILTIN_STUB_MISMATCH,
              format!(
                "`builtin fn {}` stub disagrees with `gobln-typeck` ({diffs})",
                spec.name
              ),
              &stub.file,
              stub.sig.span,
              &format!("module/builtin_fn:{}", spec.name),
            )
            .with_expected(format!("builtin fn {};", spec.signature))
            .with_actual(format!("builtin fn {actual_rendered};"))
            .with_hint("Update the `builtin fn` stub or `gobln_typeck::builtins::BUILTIN_FNS` so both match."),
        );
            }
        }
    }

    // Rule 2: No ghost stubs (every `builtin fn` overload must exist in `gobln-typeck` unless in `planned`).
    for stub in &stdlib.stubs {
        let norm = normalize_sig(&stub.sig);
        if !matched_stub_sigs.contains(&(
            stub.module.as_str(),
            stub.sig.name.as_str(),
            norm.param_types,
        )) && !planned_set.contains(stub.sig.name.as_str())
        {
            out.push(
        stdlib
          .diag(
            E0604_BUILTIN_STUB_MISMATCH,
            format!(
              "ghost stub `builtin fn {}` in `{}` is not registered in `gobln-typeck`",
              stub.sig.name, stub.module
            ),
            &stub.file,
            stub.sig.span,
            &format!("module/builtin_fn:{}", stub.sig.name),
          )
          .with_hint("Implement and register the builtin in `gobln-typeck`, or remove the stale stub."),
      );
        }
    }

    out
}

/// Rule 4: Verifies that `library/std/prelude.gob` exists, every listed symbol resolves to an existing
/// public declaration in `library/std/`, and the set matches the compiler's default Prelude bindings.
pub fn check_prelude_sync(stdlib: &Stdlib, expected: &[PreludeSymbol]) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    let prelude_path = format!("{}/{PRELUDE_FILE}", stdlib.root);

    let Some(prelude) = &stdlib.prelude else {
        out.push(
      stdlib
        .diag(
          E0605_PRELUDE_MISMATCH,
          format!("missing `{prelude_path}` declaring the Prelude re-exports"),
          &prelude_path,
          Span::new(0, 0),
          "module/prelude",
        )
        .with_hint(format!("Create `{prelude_path}` with `use std.<mod>.{{...}};` listing every Prelude symbol.")),
    );
        return out;
    };

    // Build map of all public items declared across stdlib modules.
    let mut public_items: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for m in &stdlib.modules {
        let set = public_items.entry(m.path.as_str()).or_default();
        for it in &m.items {
            set.insert(it.name.as_str());
        }
    }

    let mut declared: BTreeSet<(String, String)> = BTreeSet::new();
    for entry in &prelude.entries {
        if !declared.insert((entry.module.clone(), entry.name.clone())) {
            out.push(
                stdlib
                    .diag(
                        E0605_PRELUDE_MISMATCH,
                        format!(
                            "duplicate Prelude entry `{}::{}` in `{}`",
                            entry.module, entry.name, prelude.file
                        ),
                        &prelude.file,
                        entry.span,
                        "module/prelude",
                    )
                    .with_hint("List each Prelude symbol once."),
            );
            continue;
        }

        match public_items.get(entry.module.as_str()) {
      None => out.push(
        stdlib
          .diag(
            E0605_PRELUDE_MISMATCH,
            format!("Prelude references unknown stdlib module `{}`", entry.module),
            &prelude.file,
            entry.span,
            "module/prelude",
          )
          .with_hint("Check the module path against files under `library/std/`."),
      ),
      Some(items) if !items.contains(entry.name.as_str()) => out.push(
        stdlib
          .diag(
            E0605_PRELUDE_MISMATCH,
            format!(
              "Prelude symbol `{}::{}` does not resolve to any public declaration in `{}`",
              entry.module, entry.name, entry.module
            ),
            &prelude.file,
            entry.span,
            "module/prelude",
          )
          .with_hint("Declare the symbol in the target stdlib module or remove it from `prelude.gob`."),
      ),
      Some(_) => {}
    }
    }

    let expected_set: BTreeSet<(String, String)> = expected
        .iter()
        .map(|s| (s.module.to_string(), s.name.to_string()))
        .collect();

    for (module, name) in expected_set.difference(&declared) {
        out.push(
            stdlib
                .diag(
                    E0605_PRELUDE_MISMATCH,
                    format!(
                        "compiler Prelude binding `{module}::{name}` is missing from `{}`",
                        prelude.file
                    ),
                    &prelude.file,
                    Span::new(0, 0),
                    "module/prelude",
                )
                .with_expected(format!("use {module}::{name};"))
                .with_hint(format!(
                    "Add `{name}` from `{module}` to `{}`.",
                    prelude.file
                )),
        );
    }

    for (module, name) in declared.difference(&expected_set) {
        let span = prelude
            .entries
            .iter()
            .find(|e| &e.module == module && &e.name == name)
            .map(|e| e.span)
            .unwrap_or(Span::new(0, 0));
        out.push(
      stdlib
        .diag(
          E0605_PRELUDE_MISMATCH,
          format!(
            "`{module}::{name}` is listed in `{}` but is not a default Prelude binding in `gobln-typeck`",
            prelude.file
          ),
          &prelude.file,
          span,
          "module/prelude",
        )
        .with_hint("Remove it from `prelude.gob` or register it in `gobln_typeck::builtins::PRELUDE_SYMBOLS`."),
    );
    }

    out
}

/// Checks bidirectional synchronization between `builtin trait` stubs in `library/std/traits.gob`
/// and `gobln_typeck::traits::CLOSED_BOUND_TRAITS` (reusing `E0604_BUILTIN_STUB_MISMATCH`).
pub fn check_trait_sync(stdlib: &Stdlib, expected: &[&str]) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    let Some(td) = &stdlib.traits else {
        let path = format!("{}/{TRAITS_FILE}", stdlib.root);
        out.push(
            stdlib
                .diag(
                    E0604_BUILTIN_STUB_MISMATCH,
                    format!(
                        "missing `{path}` declaring `builtin trait` stubs for `CLOSED_BOUND_TRAITS`"
                    ),
                    &path,
                    Span::new(0, 0),
                    "traits",
                )
                .with_hint(format!(
                    "Create `{path}` declaring all traits in `CLOSED_BOUND_TRAITS`."
                )),
        );
        return out;
    };

    let mut declared: BTreeSet<&str> = BTreeSet::new();
    for tr in &td.traits {
        if !declared.insert(tr.name.as_str()) {
            out.push(
                stdlib
                    .diag(
                        E0604_BUILTIN_STUB_MISMATCH,
                        format!(
                            "duplicate `builtin trait {}` stub in `{}`",
                            tr.name, td.file
                        ),
                        &td.file,
                        tr.span,
                        &format!("traits/trait:{}", tr.name),
                    )
                    .with_hint("Keep exactly one `builtin trait` stub per closed built-in trait."),
            );
        }
    }

    let expected_set: BTreeSet<&str> = expected.iter().copied().collect();
    for name in expected_set.difference(&declared) {
        out.push(
            stdlib
                .diag(
                    E0604_BUILTIN_STUB_MISMATCH,
                    format!(
                        "closed built-in trait `{name}` has no `builtin trait` stub in `{}`",
                        td.file
                    ),
                    &td.file,
                    Span::new(0, 0),
                    &format!("traits/trait:{name}"),
                )
                .with_expected(format!("builtin trait {name} {{ ... }}"))
                .with_hint(format!(
                    "Add `builtin trait {name}` to `{}` or remove it from `CLOSED_BOUND_TRAITS`.",
                    td.file
                )),
        );
    }

    for tr in &td.traits {
        if !expected_set.contains(tr.name.as_str()) {
            out.push(
        stdlib
          .diag(
            E0604_BUILTIN_STUB_MISMATCH,
            format!("`builtin trait {}` in `{}` is not in `CLOSED_BOUND_TRAITS`", tr.name, td.file),
            &td.file,
            tr.span,
            &format!("traits/trait:{}", tr.name),
          )
          .with_hint("Remove the extra stub or register it in `gobln_typeck::traits::CLOSED_BOUND_TRAITS`."),
      );
        }
    }

    out
}
