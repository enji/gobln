use std::collections::HashSet;

use gobln_syntax::Span;
use gobln_syntax::diagnostic::E0202_TYPE_MISMATCH;

use crate::checker::TypeChecker;
use crate::typed_ast::{
  TypedBlock, TypedExpr, TypedExprKind, TypedFn, TypedInterpPart, TypedLambda, TypedPattern, TypedPatternKind, TypedStmt,
  TypedTraversal,
};
use crate::types::Ty;

#[derive(Debug, Clone)]
pub(crate) enum TyVarOrigin {
  EmptyArrayLit,
  CollectionNew(&'static str),
}

#[derive(Debug, Clone)]
pub(crate) struct TyVarEntry {
  pub(crate) resolved: Option<Ty>,
  pub(crate) span: Span,
  pub(crate) origin: TyVarOrigin,
}

impl<'a> TypeChecker<'a> {
  /// Creates a fresh unification type variable `?T{id}` tracked in `self.ty_vars`.
  pub(crate) fn fresh_ty_var(&mut self, span: Span, origin: TyVarOrigin) -> Ty {
    let id = self.ty_vars.len() as u32;
    self.ty_vars.push(TyVarEntry {
      resolved: None,
      span,
      origin,
    });
    Ty::Var(id)
  }

  /// Resolves the outermost `Ty::Var` chain without recursing into child types.
  pub(crate) fn resolve_head(&self, ty: &Ty) -> Ty {
    let mut cur = ty.clone();
    let mut steps = 0usize;
    while let Ty::Var(id) = cur {
      if steps > self.ty_vars.len() {
        break;
      }
      steps += 1;
      match self.ty_vars.get(id as usize).and_then(|e| e.resolved.as_ref()) {
        Some(next) => cur = next.clone(),
        None => break,
      }
    }
    cur
  }

  /// Recursively resolves all bound `Ty::Var` occurrences within `ty`.
  pub(crate) fn resolve_ty(&self, ty: &Ty) -> Ty {
    let head = self.resolve_head(ty);
    match head {
      Ty::Tuple(ts) => Ty::Tuple(ts.iter().map(|t| self.resolve_ty(t)).collect()),
      Ty::Array(t, n) => Ty::Array(Box::new(self.resolve_ty(&t)), n),
      Ty::Vec(t) => Ty::Vec(Box::new(self.resolve_ty(&t))),
      Ty::Slice(t) => Ty::Slice(Box::new(self.resolve_ty(&t))),
      Ty::Deque(t) => Ty::Deque(Box::new(self.resolve_ty(&t))),
      Ty::Map(k, v) => Ty::Map(Box::new(self.resolve_ty(&k)), Box::new(self.resolve_ty(&v))),
      Ty::Set(t) => Ty::Set(Box::new(self.resolve_ty(&t))),
      Ty::SortedMap(k, v) => Ty::SortedMap(Box::new(self.resolve_ty(&k)), Box::new(self.resolve_ty(&v))),
      Ty::Heap(t) => Ty::Heap(Box::new(self.resolve_ty(&t))),
      Ty::Arena(t) => Ty::Arena(Box::new(self.resolve_ty(&t))),
      Ty::Id(t) => Ty::Id(Box::new(self.resolve_ty(&t))),
      Ty::Grid(t) => Ty::Grid(Box::new(self.resolve_ty(&t))),
      Ty::NonEmpty(t) => Ty::NonEmpty(Box::new(self.resolve_ty(&t))),
      Ty::Range(t) => Ty::Range(Box::new(self.resolve_ty(&t))),
      Ty::RangeFrom(t) => Ty::RangeFrom(Box::new(self.resolve_ty(&t))),
      Ty::Option(t) => Ty::Option(Box::new(self.resolve_ty(&t))),
      Ty::Result(ok, err) => Ty::Result(Box::new(self.resolve_ty(&ok)), Box::new(self.resolve_ty(&err))),
      Ty::Step(t) => Ty::Step(Box::new(self.resolve_ty(&t))),
      Ty::OutBuf(t) => Ty::OutBuf(Box::new(self.resolve_ty(&t))),
      Ty::Fn { params, ret, effects } => Ty::Fn {
        params: params.iter().map(|p| self.resolve_ty(p)).collect(),
        ret: Box::new(self.resolve_ty(&ret)),
        effects,
      },
      Ty::Closure(mut c) => {
        c.params = c.params.iter().map(|p| self.resolve_ty(p)).collect();
        c.ret = self.resolve_ty(&c.ret);
        Ty::Closure(c)
      }
      Ty::FusedRecipe(mut r) => {
        r.elem_ty = self.resolve_ty(&r.elem_ty);
        Ty::FusedRecipe(r)
      }
      other => other,
    }
  }

  fn occurs_in(&self, var_id: u32, ty: &Ty) -> bool {
    let resolved = self.resolve_head(ty);
    match resolved {
      Ty::Var(id) => id == var_id,
      Ty::Tuple(ts) => ts.iter().any(|t| self.occurs_in(var_id, t)),
      Ty::Array(t, _)
      | Ty::Vec(t)
      | Ty::Slice(t)
      | Ty::Deque(t)
      | Ty::Set(t)
      | Ty::Heap(t)
      | Ty::Arena(t)
      | Ty::Id(t)
      | Ty::Grid(t)
      | Ty::NonEmpty(t)
      | Ty::Range(t)
      | Ty::RangeFrom(t)
      | Ty::Option(t)
      | Ty::Step(t)
      | Ty::OutBuf(t) => self.occurs_in(var_id, &t),
      Ty::Map(a, b) | Ty::SortedMap(a, b) | Ty::Result(a, b) => self.occurs_in(var_id, &a) || self.occurs_in(var_id, &b),
      Ty::Fn { params, ret, .. } => {
        params.iter().any(|p| self.occurs_in(var_id, p)) || self.occurs_in(var_id, &ret)
      }
      Ty::Closure(c) => c.params.iter().any(|p| self.occurs_in(var_id, p)) || self.occurs_in(var_id, &c.ret),
      Ty::FusedRecipe(r) => self.occurs_in(var_id, &r.elem_ty),
      _ => false,
    }
  }

  /// Unifies two types, binding any encountered `Ty::Var` in `self.ty_vars`.
  pub(crate) fn unify_tys(&mut self, a: &Ty, b: &Ty) -> Option<Ty> {
    let ra = self.resolve_head(a);
    let rb = self.resolve_head(b);
    if ra == rb {
      return Some(self.resolve_ty(&ra));
    }
    match (ra, rb) {
      (Ty::Error, _) | (_, Ty::Error) => Some(Ty::Error),
      (Ty::Unknown, other) | (other, Ty::Unknown) => Some(self.resolve_ty(&other)),
      (Ty::Var(id), other) | (other, Ty::Var(id)) => {
        if self.occurs_in(id, &other) {
          return None;
        }
        if let Some(entry) = self.ty_vars.get_mut(id as usize) {
          entry.resolved = Some(other.clone());
        }
        Some(self.resolve_ty(&other))
      }
      (Ty::Tuple(xs), Ty::Tuple(ys)) if xs.len() == ys.len() => {
        let mut out = Vec::with_capacity(xs.len());
        for (x, y) in xs.iter().zip(ys.iter()) {
          out.push(self.unify_tys(x, y)?);
        }
        Some(Ty::Tuple(out))
      }
      (Ty::Array(x, n1), Ty::Array(y, n2)) if n1 == n2 => self.unify_tys(&x, &y).map(|t| Ty::Array(Box::new(t), n1)),
      (Ty::Vec(x), Ty::Vec(y)) => self.unify_tys(&x, &y).map(|t| Ty::Vec(Box::new(t))),
      (Ty::Slice(x), Ty::Slice(y)) => self.unify_tys(&x, &y).map(|t| Ty::Slice(Box::new(t))),
      (Ty::Deque(x), Ty::Deque(y)) => self.unify_tys(&x, &y).map(|t| Ty::Deque(Box::new(t))),
      (Ty::Map(k1, v1), Ty::Map(k2, v2)) => {
        let k = self.unify_tys(&k1, &k2)?;
        let v = self.unify_tys(&v1, &v2)?;
        Some(Ty::Map(Box::new(k), Box::new(v)))
      }
      (Ty::Set(x), Ty::Set(y)) => self.unify_tys(&x, &y).map(|t| Ty::Set(Box::new(t))),
      (Ty::SortedMap(k1, v1), Ty::SortedMap(k2, v2)) => {
        let k = self.unify_tys(&k1, &k2)?;
        let v = self.unify_tys(&v1, &v2)?;
        Some(Ty::SortedMap(Box::new(k), Box::new(v)))
      }
      (Ty::Heap(x), Ty::Heap(y)) => self.unify_tys(&x, &y).map(|t| Ty::Heap(Box::new(t))),
      (Ty::Arena(x), Ty::Arena(y)) => self.unify_tys(&x, &y).map(|t| Ty::Arena(Box::new(t))),
      (Ty::Id(x), Ty::Id(y)) => self.unify_tys(&x, &y).map(|t| Ty::Id(Box::new(t))),
      (Ty::Grid(x), Ty::Grid(y)) => self.unify_tys(&x, &y).map(|t| Ty::Grid(Box::new(t))),
      (Ty::NonEmpty(x), Ty::NonEmpty(y)) => self.unify_tys(&x, &y).map(|t| Ty::NonEmpty(Box::new(t))),
      (Ty::Range(x), Ty::Range(y)) => self.unify_tys(&x, &y).map(|t| Ty::Range(Box::new(t))),
      (Ty::RangeFrom(x), Ty::RangeFrom(y)) => self.unify_tys(&x, &y).map(|t| Ty::RangeFrom(Box::new(t))),
      (Ty::Option(x), Ty::Option(y)) => self.unify_tys(&x, &y).map(|t| Ty::Option(Box::new(t))),
      (Ty::Result(ok1, err1), Ty::Result(ok2, err2)) => {
        let ok = self.unify_tys(&ok1, &ok2)?;
        let err = self.unify_tys(&err1, &err2)?;
        Some(Ty::Result(Box::new(ok), Box::new(err)))
      }
      (Ty::Step(x), Ty::Step(y)) => self.unify_tys(&x, &y).map(|t| Ty::Step(Box::new(t))),
      (Ty::OutBuf(x), Ty::OutBuf(y)) => self.unify_tys(&x, &y).map(|t| Ty::OutBuf(Box::new(t))),
      (
        Ty::Fn {
          params: p1,
          ret: r1,
          effects: e1,
        },
        Ty::Fn {
          params: p2,
          ret: r2,
          effects: e2,
        },
      ) if p1.len() == p2.len() && e1 == e2 => {
        let mut params = Vec::with_capacity(p1.len());
        for (x, y) in p1.iter().zip(p2.iter()) {
          params.push(self.unify_tys(x, y)?);
        }
        let ret = self.unify_tys(&r1, &r2)?;
        Some(Ty::Fn {
          params,
          ret: Box::new(ret),
          effects: e1,
        })
      }
      _ => None,
    }
  }

  /// Resolves `ty` and reports a diagnostic once for any still-unresolved `Ty::Var`.
  fn zonk_ty(&mut self, ty: &mut Ty, reported: &mut HashSet<u32>) {
    let resolved = self.resolve_ty(ty);
    *ty = self.replace_unresolved_vars(resolved, reported);
  }

  fn replace_unresolved_vars(&mut self, ty: Ty, reported: &mut HashSet<u32>) -> Ty {
    match ty {
      Ty::Var(id) => {
        if reported.insert(id)
          && let Some(entry) = self.ty_vars.get(id as usize).cloned()
        {
          let (msg, hint) = match entry.origin {
            TyVarOrigin::EmptyArrayLit => (
              "cannot infer element type of empty array literal `[]` (空配列 `[]` の要素型を推論できません)".to_string(),
              "Add a type annotation `let xs: Vec[T] = [];` or use `vec.new[T]()`.".to_string(),
            ),
            TyVarOrigin::CollectionNew(ctor) => (
              format!("cannot infer type argument of `{ctor}()`"),
              format!("Add a type annotation or specify an explicit type argument like `{ctor}[i64]()`."),
            ),
          };
          self.diagnostics.push(self.diag(E0202_TYPE_MISMATCH, msg, entry.span).with_hint(hint));
        }
        Ty::Error
      }
      Ty::Tuple(ts) => Ty::Tuple(ts.into_iter().map(|t| self.replace_unresolved_vars(t, reported)).collect()),
      Ty::Array(t, n) => Ty::Array(Box::new(self.replace_unresolved_vars(*t, reported)), n),
      Ty::Vec(t) => Ty::Vec(Box::new(self.replace_unresolved_vars(*t, reported))),
      Ty::Slice(t) => Ty::Slice(Box::new(self.replace_unresolved_vars(*t, reported))),
      Ty::Deque(t) => Ty::Deque(Box::new(self.replace_unresolved_vars(*t, reported))),
      Ty::Map(k, v) => Ty::Map(
        Box::new(self.replace_unresolved_vars(*k, reported)),
        Box::new(self.replace_unresolved_vars(*v, reported)),
      ),
      Ty::Set(t) => Ty::Set(Box::new(self.replace_unresolved_vars(*t, reported))),
      Ty::SortedMap(k, v) => Ty::SortedMap(
        Box::new(self.replace_unresolved_vars(*k, reported)),
        Box::new(self.replace_unresolved_vars(*v, reported)),
      ),
      Ty::Heap(t) => Ty::Heap(Box::new(self.replace_unresolved_vars(*t, reported))),
      Ty::Arena(t) => Ty::Arena(Box::new(self.replace_unresolved_vars(*t, reported))),
      Ty::Id(t) => Ty::Id(Box::new(self.replace_unresolved_vars(*t, reported))),
      Ty::Grid(t) => Ty::Grid(Box::new(self.replace_unresolved_vars(*t, reported))),
      Ty::NonEmpty(t) => Ty::NonEmpty(Box::new(self.replace_unresolved_vars(*t, reported))),
      Ty::Range(t) => Ty::Range(Box::new(self.replace_unresolved_vars(*t, reported))),
      Ty::RangeFrom(t) => Ty::RangeFrom(Box::new(self.replace_unresolved_vars(*t, reported))),
      Ty::Option(t) => Ty::Option(Box::new(self.replace_unresolved_vars(*t, reported))),
      Ty::Result(ok, err) => Ty::Result(
        Box::new(self.replace_unresolved_vars(*ok, reported)),
        Box::new(self.replace_unresolved_vars(*err, reported)),
      ),
      Ty::Step(t) => Ty::Step(Box::new(self.replace_unresolved_vars(*t, reported))),
      Ty::OutBuf(t) => Ty::OutBuf(Box::new(self.replace_unresolved_vars(*t, reported))),
      Ty::Fn { params, ret, effects } => Ty::Fn {
        params: params.into_iter().map(|p| self.replace_unresolved_vars(p, reported)).collect(),
        ret: Box::new(self.replace_unresolved_vars(*ret, reported)),
        effects,
      },
      Ty::Closure(mut c) => {
        c.params = c.params.into_iter().map(|p| self.replace_unresolved_vars(p, reported)).collect();
        c.ret = self.replace_unresolved_vars(c.ret, reported);
        Ty::Closure(c)
      }
      Ty::FusedRecipe(mut r) => {
        r.elem_ty = self.replace_unresolved_vars(r.elem_ty, reported);
        Ty::FusedRecipe(r)
      }
      other => other,
    }
  }

  /// Applies all unified type variable substitutions across `func` and reports any remaining
  /// unresolved type variables at the end of function checking.
  pub(crate) fn zonk_fn(&mut self, func: &mut TypedFn) {
    let mut reported = HashSet::new();
    for (_, pty) in &mut func.params {
      self.zonk_ty(pty, &mut reported);
    }
    self.zonk_ty(&mut func.ret_ty, &mut reported);
    for r in &mut func.requires {
      self.zonk_expr(&mut r.cond, &mut reported);
    }
    for e in &mut func.ensures {
      self.zonk_expr(&mut e.cond, &mut reported);
    }
    self.zonk_block(&mut func.body, &mut reported);
  }

  fn zonk_block(&mut self, block: &mut TypedBlock, reported: &mut HashSet<u32>) {
    for stmt in &mut block.stmts {
      match stmt {
        TypedStmt::Let { pattern, value, .. } => {
          self.zonk_expr(value, reported);
          self.zonk_pattern(pattern, reported);
        }
        TypedStmt::Guard { cond, .. } => self.zonk_expr(cond, reported),
        TypedStmt::Expr { expr, .. } => self.zonk_expr(expr, reported),
      }
    }
    if let Some(t) = &mut block.tail {
      self.zonk_expr(t, reported);
    }
    self.zonk_ty(&mut block.ty, reported);
  }

  fn zonk_pattern(&mut self, pat: &mut TypedPattern, reported: &mut HashSet<u32>) {
    self.zonk_ty(&mut pat.ty, reported);
    match &mut pat.kind {
      TypedPatternKind::Tuple(ps)
      | TypedPatternKind::NominalTuple { fields: ps, .. }
      | TypedPatternKind::Enum { args: ps, .. } => {
        for p in ps {
          self.zonk_pattern(p, reported);
        }
      }
      TypedPatternKind::OptionSome(inner)
      | TypedPatternKind::ResultOk(inner)
      | TypedPatternKind::ResultErr(inner)
      | TypedPatternKind::StepContinue(inner)
      | TypedPatternKind::StepStop(inner) => self.zonk_pattern(inner, reported),
      _ => {}
    }
  }

  fn zonk_lambda(&mut self, lam: &mut TypedLambda, reported: &mut HashSet<u32>) {
    for (_, pty) in &mut lam.params {
      self.zonk_ty(pty, reported);
    }
    self.zonk_block(&mut lam.body, reported);
  }

  fn zonk_expr(&mut self, expr: &mut TypedExpr, reported: &mut HashSet<u32>) {
    self.zonk_ty(&mut expr.ty, reported);
    match &mut expr.kind {
      TypedExprKind::ResultOrFail {
        res: operand,
        ok_ty,
        err_ty,
      } => {
        self.zonk_ty(ok_ty, reported);
        self.zonk_ty(err_ty, reported);
        self.zonk_expr(operand, reported);
      }
      TypedExprKind::OptionOkOr { opt, err, ok_ty, err_ty } => {
        self.zonk_ty(ok_ty, reported);
        self.zonk_ty(err_ty, reported);
        self.zonk_expr(opt, reported);
        self.zonk_expr(err, reported);
      }
      TypedExprKind::OptionGetOr { opt, default, inner_ty } => {
        self.zonk_ty(inner_ty, reported);
        self.zonk_expr(opt, reported);
        self.zonk_expr(default, reported);
      }
      TypedExprKind::OptionGetOrElse { opt, fallback, inner_ty } => {
        self.zonk_ty(inner_ty, reported);
        self.zonk_expr(opt, reported);
        self.zonk_lambda(fallback, reported);
      }
      TypedExprKind::ResultGetOr {
        res,
        default,
        ok_ty,
        err_ty,
      } => {
        self.zonk_ty(ok_ty, reported);
        self.zonk_ty(err_ty, reported);
        self.zonk_expr(res, reported);
        self.zonk_expr(default, reported);
      }
      TypedExprKind::ResultGetOrElse {
        res,
        fallback,
        ok_ty,
        err_ty,
      } => {
        self.zonk_ty(ok_ty, reported);
        self.zonk_ty(err_ty, reported);
        self.zonk_expr(res, reported);
        self.zonk_lambda(fallback, reported);
      }
      TypedExprKind::OptionAndThen { opt, f, out_ty } => {
        self.zonk_ty(out_ty, reported);
        self.zonk_expr(opt, reported);
        self.zonk_lambda(f, reported);
      }
      TypedExprKind::ResultAndThen {
        res,
        f,
        out_ok_ty,
        err_ty,
      } => {
        self.zonk_ty(out_ok_ty, reported);
        self.zonk_ty(err_ty, reported);
        self.zonk_expr(res, reported);
        self.zonk_lambda(f, reported);
      }
      TypedExprKind::ResultMapErr {
        res,
        f,
        ok_ty,
        out_err_ty,
      } => {
        self.zonk_ty(ok_ty, reported);
        self.zonk_ty(out_err_ty, reported);
        self.zonk_expr(res, reported);
        self.zonk_lambda(f, reported);
      }
      TypedExprKind::VecUpdate { vec, index, body } => {
        self.zonk_expr(vec, reported);
        self.zonk_expr(index, reported);
        self.zonk_lambda(body, reported);
      }
      TypedExprKind::MapUpdate { map, key, default, body } => {
        self.zonk_expr(map, reported);
        self.zonk_expr(key, reported);
        self.zonk_expr(default, reported);
        self.zonk_lambda(body, reported);
      }
      TypedExprKind::VecSortByKey { vec, key, cmp } => {
        self.zonk_expr(vec, reported);
        self.zonk_lambda(key, reported);
        self.zonk_lambda(cmp, reported);
      }
      TypedExprKind::VecDedup { vec, eq } => {
        self.zonk_expr(vec, reported);
        self.zonk_lambda(eq, reported);
      }
      TypedExprKind::VecBinarySearch { vec, target, cmp } => {
        self.zonk_expr(vec, reported);
        self.zonk_expr(target, reported);
        self.zonk_lambda(cmp, reported);
      }
      TypedExprKind::VecNextPermutation { vec, cmp } => {
        self.zonk_expr(vec, reported);
        self.zonk_lambda(cmp, reported);
      }
      TypedExprKind::FailedRaise { err: operand, err_ty } => {
        self.zonk_ty(err_ty, reported);
        self.zonk_expr(operand, reported);
      }
      TypedExprKind::FfiReadOut { buf: operand, elem_ty } => {
        self.zonk_ty(elem_ty, reported);
        self.zonk_expr(operand, reported);
      }
      TypedExprKind::Unary { operand, .. }
      | TypedExprKind::OptionSome(operand)
      | TypedExprKind::ResultOk(operand)
      | TypedExprKind::ResultErr(operand)
      | TypedExprKind::StepContinue(operand)
      | TypedExprKind::StepStop(operand)
      | TypedExprKind::Bitcast { expr: operand }
      | TypedExprKind::Retag { expr: operand }
      | TypedExprKind::Widen { expr: operand }
      | TypedExprKind::Narrow { expr: operand }
      | TypedExprKind::FieldAccess { base: operand, .. }
      | TypedExprKind::TupleIndex { base: operand, .. }
      | TypedExprKind::IterableToVec { source: operand, .. }
      | TypedExprKind::FromIterFromVec { vec: operand, .. }
      | TypedExprKind::RangeFrom { start: operand }
      | TypedExprKind::FfiManage { raw_ptr: operand, .. }
      | TypedExprKind::FfiManagedRaw { managed: operand }
      | TypedExprKind::FfiPtrIsNull { ptr: operand } => {
        self.zonk_expr(operand, reported);
      }
      TypedExprKind::Cast { expr, from_ty, to_ty } => {
        self.zonk_expr(expr, reported);
        self.zonk_ty(from_ty, reported);
        self.zonk_ty(to_ty, reported);
      }
      TypedExprKind::FfiOutPtr { elem_ty } => {
        self.zonk_ty(elem_ty, reported);
      }
      TypedExprKind::Binary { lhs, rhs, .. }
      | TypedExprKind::Index { base: lhs, index: rhs }
      | TypedExprKind::Range {
        start: lhs, end: rhs, ..
      } => {
        self.zonk_expr(lhs, reported);
        self.zonk_expr(rhs, reported);
      }
      TypedExprKind::Tuple(es)
      | TypedExprKind::NominalTuple { fields: es, .. }
      | TypedExprKind::ArrayLit { elems: es, .. }
      | TypedExprKind::EnumCtor { args: es, .. }
      | TypedExprKind::Call { args: es, .. }
      | TypedExprKind::TraitMethodCall { args: es, .. }
      | TypedExprKind::IntrinsicCall { args: es, .. }
      | TypedExprKind::EffectOpCall { args: es, .. }
      | TypedExprKind::ExternCall { args: es, .. } => {
        for e in es {
          self.zonk_expr(e, reported);
        }
      }
      TypedExprKind::If {
        cond,
        then_branch,
        else_branch,
      } => {
        self.zonk_expr(cond, reported);
        self.zonk_block(then_branch, reported);
        self.zonk_expr(else_branch, reported);
      }
      TypedExprKind::Match { scrutinee, arms } => {
        self.zonk_expr(scrutinee, reported);
        for arm in arms {
          self.zonk_pattern(&mut arm.pattern, reported);
          self.zonk_expr(&mut arm.body, reported);
        }
      }
      TypedExprKind::Block(b) => self.zonk_block(b, reported),
      TypedExprKind::Return { value } => {
        if let Some(v) = value {
          self.zonk_expr(v, reported);
        }
      }
      TypedExprKind::Handle {
        body,
        effect_handlers,
        failed_handlers,
      } => {
        self.zonk_expr(body, reported);
        for eh in effect_handlers {
          for arm in &mut eh.op_arms {
            for (_, pty) in &mut arm.params {
              self.zonk_ty(pty, reported);
            }
            self.zonk_expr(&mut arm.body, reported);
          }
        }
        for fh in failed_handlers {
          self.zonk_ty(&mut fh.err_ty, reported);
          self.zonk_expr(&mut fh.body, reported);
        }
      }
      TypedExprKind::ContextBlock {
        message,
        body,
        captured_errs,
        ..
      } => {
        self.zonk_expr(message, reported);
        self.zonk_block(body, reported);
        for (ety, _) in captured_errs {
          self.zonk_ty(ety, reported);
        }
      }
      TypedExprKind::CatchBlock { body, ok_ty, err_ty } => {
        self.zonk_block(body, reported);
        self.zonk_ty(ok_ty, reported);
        self.zonk_ty(err_ty, reported);
      }
      TypedExprKind::AsyncTimeout { ms, body } => {
        self.zonk_expr(ms, reported);
        self.zonk_block(body, reported);
      }
      TypedExprKind::AsyncOffload { body, .. } => {
        if let Some(b) = body {
          self.zonk_block(b, reported);
        }
      }
      TypedExprKind::FfiWithCStr { s, body, .. } => {
        self.zonk_expr(s, reported);
        self.zonk_block(body, reported);
      }
      TypedExprKind::FfiWithSlice { vec, elem_ty, body, .. } => {
        self.zonk_expr(vec, reported);
        self.zonk_ty(elem_ty, reported);
        self.zonk_block(body, reported);
      }
      TypedExprKind::StringInterp { parts } => {
        for p in parts {
          if let TypedInterpPart::ShowExpr(se) = p {
            self.zonk_expr(se, reported);
          }
        }
      }
      TypedExprKind::Traversal(tr) => match tr {
        TypedTraversal::Collect { source, body }
        | TypedTraversal::Map { source, body }
        | TypedTraversal::FilterMap { source, body }
        | TypedTraversal::FlatMap { source, body }
        | TypedTraversal::FindMap { source, body }
        | TypedTraversal::Each { source, body }
        | TypedTraversal::Eachb { source, body } => {
          self.zonk_expr(source, reported);
          self.zonk_lambda(body, reported);
        }
        TypedTraversal::CollectIdentity { source }
        | TypedTraversal::Flatten { source }
        | TypedTraversal::ZipWithIndex { source }
        | TypedTraversal::Rev { source }
        | TypedTraversal::Sum { source }
        | TypedTraversal::Product { source }
        | TypedTraversal::Count { source }
        | TypedTraversal::StringBytes { source }
        | TypedTraversal::StringChars { source }
        | TypedTraversal::GridCoords { grid: source }
        | TypedTraversal::GridEntries { grid: source } => {
          self.zonk_expr(source, reported);
        }
        TypedTraversal::Chain { first, second }
        | TypedTraversal::Zip { first, second }
        | TypedTraversal::Cartesian { first, second } => {
          self.zonk_expr(first, reported);
          self.zonk_expr(second, reported);
        }
        TypedTraversal::Max { source, cmp } | TypedTraversal::Min { source, cmp } => {
          self.zonk_expr(source, reported);
          self.zonk_lambda(cmp, reported);
        }
        TypedTraversal::Fold { source, init, body }
        | TypedTraversal::Scan { source, init, body }
        | TypedTraversal::Scanb { source, init, body }
        | TypedTraversal::Foldb { source, init, body } => {
          self.zonk_expr(source, reported);
          self.zonk_expr(init, reported);
          self.zonk_lambda(body, reported);
        }
        TypedTraversal::Unfold { seed, step } => {
          self.zonk_expr(seed, reported);
          self.zonk_lambda(step, reported);
        }
        TypedTraversal::Filter { source, pred }
        | TypedTraversal::TakeWhile { source, pred }
        | TypedTraversal::SkipWhile { source, pred }
        | TypedTraversal::Find { source, pred }
        | TypedTraversal::Position { source, pred }
        | TypedTraversal::Any { source, pred }
        | TypedTraversal::All { source, pred } => {
          self.zonk_expr(source, reported);
          self.zonk_lambda(pred, reported);
        }
        TypedTraversal::Take { source, count }
        | TypedTraversal::Drop { source, count }
        | TypedTraversal::StepBy { source, step: count }
        | TypedTraversal::Nth { source, index: count }
        | TypedTraversal::Windows { source, size: count }
        | TypedTraversal::Chunks { source, size: count } => {
          self.zonk_expr(source, reported);
          self.zonk_expr(count, reported);
        }
        TypedTraversal::Converge { init, max_steps, body } => {
          self.zonk_expr(init, reported);
          self.zonk_expr(max_steps, reported);
          self.zonk_lambda(body, reported);
        }
        TypedTraversal::EventLoop { init, body } => {
          self.zonk_expr(init, reported);
          self.zonk_lambda(body, reported);
        }
      },
      TypedExprKind::ClosureNew { captures, .. } => {
        for c in captures {
          self.zonk_expr(c, reported);
        }
      }
      TypedExprKind::ClosureCall { env, args, .. } => {
        self.zonk_expr(env, reported);
        for a in args {
          self.zonk_expr(a, reported);
        }
      }
      TypedExprKind::ClosureErase { closure, .. } => {
        self.zonk_expr(closure, reported);
      }
      TypedExprKind::CallIndirect(ci) => {
        self.zonk_expr(&mut ci.callee, reported);
        for a in &mut ci.args {
          self.zonk_expr(a, reported);
        }
        for p in &mut ci.param_tys {
          self.zonk_ty(p, reported);
        }
        self.zonk_ty(&mut ci.ret_ty, reported);
      }
      TypedExprKind::IntLit(_)
      | TypedExprKind::FloatLit(_)
      | TypedExprKind::CharLit(_)
      | TypedExprKind::BoolLit(_)
      | TypedExprKind::StringLit(_)
      | TypedExprKind::UnitLit
      | TypedExprKind::Var(_)
      | TypedExprKind::FnRef(_)
      | TypedExprKind::OptionNone
      | TypedExprKind::AsyncAll { .. }
      | TypedExprKind::AsyncRace { .. }
      | TypedExprKind::Error => {}
    }
  }
}
