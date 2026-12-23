//! Accumulator for sums of many products.

use lunamodel_error::LunaModelResult;
use lunamodel_types::{Bias, VarIdx, Vtype, Vtype::*};
use rustc_hash::FxHashMap;

use crate::ops::LmMulAssign;
use crate::ops::utils::{check_envs, reduce_vars_mul};
use crate::prelude::{ArcEnv, Expression, VarRef};

/// Sums many products into one [`Expression`].
///
/// `Expression` keeps its terms sorted, so each `+=` of a variable with a small
/// index moves all terms after it. `ProductSum` collects the terms unsorted and
/// sorts them once in [`take`](Self::take). Consequently, the order of the
/// variables has little effect on the cost.
///
/// The `add` methods trust the ids they receive. Call [`check_var`](Self::check_var)
/// and [`check_expr`](Self::check_expr) once for each operand first.
#[derive(Debug)]
pub struct ProductSum {
    /// The environment, offset, and higher-order terms of the current sum.
    out: Expression,
    linear: Terms<VarIdx>,
    quadratic: Terms<(VarIdx, VarIdx)>,
    /// Type and inverse of each variable that was part of a product.
    info: FxHashMap<VarIdx, (Vtype, Option<VarIdx>)>,
}

impl ProductSum {
    /// Creates an empty sum in `env`.
    pub fn new(env: ArcEnv) -> Self {
        Self {
            out: Expression::empty(env),
            linear: Terms::default(),
            quadratic: Terms::default(),
            info: FxHashMap::default(),
        }
    }

    /// Fails if `var` was removed or belongs to a different environment.
    pub fn check_var(&self, var: &VarRef) -> LunaModelResult<()> {
        check_envs(&self.out, var)
    }

    /// Fails if `expr` uses a removed variable or belongs to a different environment.
    pub fn check_expr(&self, expr: &Expression) -> LunaModelResult<()> {
        check_envs(&self.out, expr)
    }

    /// Adds `bias` times the product of `vars`, reduced the way `*` reduces it.
    pub fn add_vars(&mut self, vars: &[VarIdx], bias: Bias) -> LunaModelResult<()> {
        match *vars {
            [] => self.out.offset += bias,
            [u] => self.linear.push(u, bias),
            // Most products have two factors, so they skip the map of `reduce_vars_mul`.
            [u, v] => match self.info(u)? {
                (Spin, _) if u == v => self.out.offset += bias,
                (Binary | InvertedBinary, _) if u == v => self.linear.push(u, bias),
                (_, inverted) if inverted == Some(v) => (),
                _ => self.push_quadratic(u, v, bias),
            },
            _ => {
                for &v in vars {
                    self.info(v)?;
                }
                let info = &self.info;
                match reduce_vars_mul(vars, |v| info[&v].0, |v| info[&v].1).as_deref() {
                    None => (),
                    Some([]) => self.out.offset += bias,
                    Some(&[u]) => self.linear.push(u, bias),
                    Some(&[u, v]) => self.push_quadratic(u, v, bias),
                    Some(vs) => self.push_higher_order(vs, bias),
                }
            }
        }
        Ok(())
    }

    /// Adds `bias` times `expr`.
    pub fn add_expr(&mut self, expr: &Expression, bias: Bias) {
        self.out.offset += expr.offset * bias;
        let terms = expr.linear.iter().map(|(u, b)| (u, b * bias));
        self.linear.extend(expr.linear.len(), terms);
        if let Some(q) = &expr.quadratic {
            let terms = q.iter_flat().map(|(u, v, b)| ((u, v), b * bias));
            self.quadratic.extend(q.iter_flat().count(), terms);
        }
        for (vs, b) in expr.higher_order.iter().flat_map(|h| h.iter()) {
            self.push_higher_order(vs, b * bias);
        }
    }

    /// Adds `bias` times the product of `vars` and `exprs`.
    ///
    /// One or two expressions are multiplied out straight into the sum. With more,
    /// all but the last are multiplied into one expression first, which merges
    /// their equal terms. `vars` is the same after the call as before.
    pub fn add_exprs(
        &mut self,
        vars: &mut Vec<VarIdx>,
        exprs: &[&Expression],
        bias: Bias,
    ) -> LunaModelResult<()> {
        match exprs {
            [expr] if vars.is_empty() => {
                self.add_expr(expr, bias);
                Ok(())
            }
            [first, mid @ .., last] if !mid.is_empty() => {
                let mut head = (*first).clone();
                for e in mid {
                    head.mul_assign(*e)?;
                }
                self.expand(vars, &[&head, last], 1.0, bias)
            }
            _ => self.expand(vars, exprs, 1.0, bias),
        }
    }

    /// Multiplies out `exprs` one after the other. `coeff` is the product of the
    /// coefficients so far, and `bias` comes last, so rounding matches `*`.
    fn expand(
        &mut self,
        vars: &mut Vec<VarIdx>,
        exprs: &[&Expression],
        coeff: Bias,
        bias: Bias,
    ) -> LunaModelResult<()> {
        let Some((e, rest)) = exprs.split_first() else {
            return self.add_vars(vars, coeff * bias);
        };
        let n = vars.len();
        if e.offset != Bias::default() {
            self.expand(vars, rest, coeff * e.offset, bias)?;
        }
        for (u, b) in e.linear.iter() {
            vars.push(u);
            self.expand(vars, rest, coeff * b, bias)?;
            vars.truncate(n);
        }
        for (u, v, b) in e.quadratic.iter().flat_map(|q| q.iter_flat()) {
            vars.extend([u, v]);
            self.expand(vars, rest, coeff * b, bias)?;
            vars.truncate(n);
        }
        for (vs, b) in e.higher_order.iter().flat_map(|h| h.iter()) {
            vars.extend_from_slice(vs);
            self.expand(vars, rest, coeff * b, bias)?;
            vars.truncate(n);
        }
        Ok(())
    }

    /// Returns the sum and starts the next one from zero.
    pub fn take(&mut self) -> Expression {
        let next = Expression::empty(self.out.env.clone());
        let mut out = std::mem::replace(&mut self.out, next);
        // The terms arrive sorted, so each one is appended. Terms that cancelled
        // stay as stored zeros, as they do with `+=`.
        for (u, b) in self.linear.drain() {
            out.linear[u] = b;
        }
        for (uv, b) in self.quadratic.drain() {
            out.quadratic.get_or_insert_default()[uv] = b;
        }
        out
    }

    fn push_quadratic(&mut self, u: VarIdx, v: VarIdx, bias: Bias) {
        self.quadratic.push((u.min(v), u.max(v)), bias);
    }

    fn push_higher_order(&mut self, vars: &[VarIdx], bias: Bias) {
        if bias != Bias::default() {
            *self.out.higher_order.get_or_insert_default() += (vars, bias);
        }
    }

    /// Looks up the type and inverse of `var`, once for each variable.
    fn info(&mut self, var: VarIdx) -> LunaModelResult<(Vtype, Option<VarIdx>)> {
        if let Some(&info) = self.info.get(&var) {
            return Ok(info);
        }
        let env = self.out.env.read_arc();
        let v = env.get(var)?;
        let info = (v.vtype, v.inverted);
        self.info.insert(var, info);
        Ok(info)
    }
}

/// Terms that are sorted only when needed. A key can occur more than once.
#[derive(Debug)]
struct Terms<K> {
    items: Vec<(K, Bias)>,
    /// Number of leading items that are sorted and have distinct keys.
    merged: usize,
    /// Number of items at which [`push`](Self::push) merges equal keys.
    limit: usize,
}

/// Smallest number of items that is worth a merge before the end of the sum.
const MIN_LIMIT: usize = 1 << 10;

impl<K> Default for Terms<K> {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            merged: 0,
            limit: MIN_LIMIT,
        }
    }
}

impl<K: Ord + Copy> Terms<K> {
    fn push(&mut self, key: K, bias: Bias) {
        if bias == Bias::default() {
            return;
        }
        if self.items.len() >= self.limit {
            // Without this, a sum of many equal terms would hold all of them. The
            // limit doubles with the distinct keys, so the merges stay cheap.
            self.merge();
            self.limit = MIN_LIMIT.max(2 * self.items.len());
        }
        self.items.push((key, bias));
    }

    /// Adds the `len` terms of `run`, which is sorted and has distinct keys.
    ///
    /// A long run is added in step with the merged items. Consequently, a sum of
    /// expressions with the same variables needs no sort.
    fn extend(&mut self, len: usize, run: impl Iterator<Item = (K, Bias)>) {
        // One step passes all merged items, which a short run does not pay back.
        if 8 * len < self.items.len() {
            return run.for_each(|(key, bias)| self.push(key, bias));
        }
        self.merge();
        let mut pos = 0;
        for (key, bias) in run.filter(|t| t.1 != Bias::default()) {
            while pos < self.merged && self.items[pos].0 < key {
                pos += 1;
            }
            if pos < self.merged && self.items[pos].0 == key {
                self.items[pos].1 += bias;
            } else {
                self.items.push((key, bias));
            }
        }
    }

    /// Sorts the items and adds up equal keys. The sort is stable, so the biases
    /// of a key are added in the order they came in.
    fn merge(&mut self) {
        if self.merged == self.items.len() {
            return;
        }
        self.items.sort_by_key(|t| t.0);
        self.items.dedup_by(|next, kept| {
            let same = next.0 == kept.0;
            if same {
                kept.1 += next.1;
            }
            same
        });
        self.merged = self.items.len();
    }

    /// Removes and returns the merged terms, sorted by key.
    fn drain(&mut self) -> impl Iterator<Item = (K, Bias)> {
        self.merge();
        self.merged = 0;
        self.limit = MIN_LIMIT;
        self.items.drain(..)
    }
}

#[cfg(test)]
mod tests {
    use super::{MIN_LIMIT, ProductSum};
    use crate::prelude::{ArcEnv, Expression, LmAddAssign, VarRef};
    use lunamodel_types::{Bias, Vtype};

    /// One variable of each type, plus the inverse of the binary.
    fn all_vtypes() -> (ArcEnv, Vec<VarRef>) {
        let mut env = ArcEnv::default();
        let mut vars: Vec<VarRef> = [Vtype::Binary, Vtype::Spin, Vtype::Integer, Vtype::Real]
            .into_iter()
            .enumerate()
            .map(|(i, vtype)| env.insert(&format!("v{i}"), vtype, None).unwrap())
            .collect();
        vars.push((!&vars[0]).unwrap());
        (env, vars)
    }

    #[test]
    fn add_vars_reduces_like_mul() {
        let (env, vars) = all_vtypes();
        let mut sum = ProductSum::new(env);
        for u in &vars {
            for v in &vars {
                sum.add_vars(&[u.id, v.id], 2.0).unwrap();
                assert_eq!(sum.take(), ((u * v).unwrap() * 2.0).unwrap());
                for w in &vars {
                    sum.add_vars(&[u.id, v.id, w.id], 2.0).unwrap();
                    let want = (((u * v).unwrap() * w).unwrap() * 2.0).unwrap();
                    // `*` stores a zero where the inverse pair cancels a term.
                    let mut want_clean = Expression::empty(want.env.clone());
                    want_clean.add_assign(&want).unwrap();
                    assert_eq!(sum.take(), want_clean, "{u} {v} {w}");
                }
            }
        }
    }

    #[test]
    fn terms_in_any_order_give_the_same_sum() {
        let mut env = ArcEnv::default();
        let ids: Vec<_> = (0..50)
            .map(|i| env.insert(&format!("x{i}"), Vtype::Real, None).unwrap().id)
            .collect();
        let mut sum = ProductSum::new(env);
        // 7 and 50 are coprime, so the steps visit each variable once.
        let mut sum_in = |order: &dyn Fn(usize) -> usize| {
            for i in 0..50 {
                let (u, v) = (order(i), order((i + 1) % 50));
                sum.add_vars(&[ids[u]], u as Bias).unwrap();
                sum.add_vars(&[ids[u], ids[v]], 1.0).unwrap();
            }
            sum.take()
        };
        let (sorted, reversed) = (sum_in(&|i| i), sum_in(&|i| 49 - i));
        assert_eq!(sorted, reversed);
        let shuffled = sum_in(&|i| (7 * i) % 50);
        assert_eq!(sorted.linear, shuffled.linear);
        assert!(shuffled.linear.iter().is_sorted_by_key(|(u, _)| u));
        assert_eq!(shuffled.quadratic(ids[7], ids[0]), 1.0);
    }

    #[test]
    fn add_exprs_multiplies_like_mul() {
        let (_, v) = all_vtypes();
        // Offset, linear, quadratic, and higher-order terms.
        let e = |i: usize| -> Expression {
            let (a, b, c) = (&v[i], &v[(i + 1) % 4], &v[(i + 2) % 4]);
            let ab = (a * b).unwrap();
            let abc = (&ab * c).unwrap();
            (((abc + ab).unwrap() + (a * 3.0).unwrap()).unwrap() + 5.0).unwrap()
        };
        let (e0, e1, e2) = (e(0), e(1), e(2));
        let mut sum = ProductSum::new(e0.env.clone());
        let mut want = ((&e0 * &v[3]).unwrap() * 2.0).unwrap();
        for exprs in [&[&e0][..], &[&e0, &e1], &[&e0, &e1, &e2], &[&e0, &e0]] {
            let mut vars = vec![v[3].id];
            sum.add_exprs(&mut vars, exprs, 2.0).unwrap();
            assert_eq!(vars, [v[3].id]);
            if exprs.len() > 1 {
                want = exprs[1..].iter().fold(e0.clone(), |p, e| (p * *e).unwrap());
                want = ((want * &v[3]).unwrap() * 2.0).unwrap();
            }
            let diff = (sum.take() - &want).unwrap();
            assert_eq!(diff.offset, 0.0);
            assert!(diff.linear.is_empty());
            assert!(diff.quadratic.is_none_or(|q| q.is_empty()));
            assert!(diff.higher_order.is_none_or(|h| h.is_empty()));
        }
    }

    #[test]
    fn cancelled_terms_and_reuse() {
        let (env, v) = all_vtypes();
        let (r, i) = (v[3].id, v[2].id);
        let mut sum = ProductSum::new(env.clone());
        for bias in [1.0, -1.0] {
            for vars in [&[][..], &[r], &[r, i], &[r, r, i]] {
                sum.add_vars(vars, bias).unwrap();
            }
        }
        let out = sum.take();
        assert_eq!(out.offset, 0.0);
        assert!(out.linear.is_empty());
        assert!(out.quadratic.is_none_or(|q| q.is_empty()));
        assert!(out.higher_order.is_none_or(|h| h.is_empty()));

        // Nothing of the first sum is left.
        assert_eq!(sum.take(), Expression::empty(env));
        sum.add_vars(&[r], 3.0).unwrap();
        assert_eq!(sum.take().linear(r), 3.0);
    }

    #[test]
    fn add_expr_adds_long_and_short_runs() {
        let mut env = ArcEnv::default();
        let v: Vec<VarRef> = (0..100)
            .map(|i| env.insert(&format!("x{i}"), Vtype::Real, None).unwrap())
            .collect();
        // Runs of different length and overlap, between single terms. The biases
        // are not exact in binary, so the order of the additions matters.
        let runs = [40..60, 0..100, 99..100, 0..1, 30..70, 3..5, 0..100];
        let mut sum = ProductSum::new(env.clone());
        let mut want = Expression::empty(env.clone());
        for (i, run) in runs.into_iter().enumerate() {
            let mut e = Expression::empty(env.clone());
            for k in run {
                let bias = 0.1 * (i + k) as Bias;
                e.linear += (v[k].id, bias);
                e.add_assign((&[v[k].clone(), v[99 - k].clone()][..], bias))
                    .unwrap();
            }
            sum.add_expr(&e, 0.3);
            sum.add_vars(&[v[50].id], 0.7).unwrap();
            want.add_assign(&(e * 0.3).unwrap()).unwrap();
            want.linear += (v[50].id, 0.7);
        }
        assert_eq!(sum.take(), want);
    }

    #[test]
    fn many_equal_terms_stay_merged() {
        let (env, v) = all_vtypes();
        let mut sum = ProductSum::new(env);
        let n = 3 * MIN_LIMIT;
        for _ in 0..n {
            sum.add_vars(&[v[3].id], 1.0).unwrap();
            sum.add_vars(&[v[3].id, v[2].id], 1.0).unwrap();
        }
        assert!(sum.linear.items.len() <= MIN_LIMIT);
        assert!(sum.quadratic.items.len() <= MIN_LIMIT);
        let out = sum.take();
        assert_eq!(out.linear(v[3].id), n as Bias);
        assert_eq!(out.quadratic(v[2].id, v[3].id), n as Bias);
    }

    #[test]
    fn checks_reject_foreign_and_removed_variables() {
        let (mut env, v) = all_vtypes();
        let (_, other) = all_vtypes();
        let sum = ProductSum::new(env.clone());
        let e = (&v[3] * 2.0).unwrap();
        assert!(sum.check_var(&other[0]).is_err());
        assert!(sum.check_expr(&(&other[0] * 2.0).unwrap()).is_err());
        assert!(sum.check_var(&v[3]).is_ok() && sum.check_expr(&e).is_ok());
        env.remove(&v[3]).unwrap();
        assert!(sum.check_var(&v[3]).is_err() && sum.check_expr(&e).is_err());
    }
}
