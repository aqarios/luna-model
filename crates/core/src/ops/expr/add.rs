//! Addition implementations for expressions.

use std::ops::Mul;

use itertools::Itertools;
use lunamodel_error::LunaModelResult;
use lunamodel_types::Bias;

use crate::ops::traits::internal::PrvAddAssign;
use crate::ops::utils::{VarMulRes, VarMulRes::*, reduce_vars_mul};
use crate::ops::{LmAddAssign, utils::check_envs};
use crate::prelude::{HigherOrder, Linear, Quadratic};
use crate::{adds, radds};
use crate::{expression::Expression, variable::VarRef};

/// Adds a scalar bias to an expression by adjusting its constant offset.
// Bias
impl LmAddAssign<&Bias> for Expression {
    fn add_assign(&mut self, rhs: &Bias) -> LunaModelResult<()> {
        self.offset += rhs;
        Ok(())
    }
}

/// Adds an unsigned integer to an expression by converting it to a bias.
impl LmAddAssign<&usize> for Expression {
    fn add_assign(&mut self, rhs: &usize) -> LunaModelResult<()> {
        self.offset += *rhs as Bias;
        Ok(())
    }
}

/// Adds a single variable to an expression as a linear contribution.
impl LmAddAssign<&VarRef> for Expression {
    fn add_assign(&mut self, rhs: &VarRef) -> LunaModelResult<()> {
        check_envs(self, rhs)?;
        rhs.check_living()?;
        self.linear += (rhs.id(), 1.0);
        Ok(())
    }
}

/// Adds another expression term-wise after verifying environment compatibility.
impl LmAddAssign<&Expression> for Expression {
    fn add_assign(&mut self, rhs: &Expression) -> LunaModelResult<()> {
        check_envs(self, rhs)?;
        self.offset += rhs.offset;
        self.linear += &rhs.linear;
        match (self.quadratic.as_mut(), rhs.quadratic.as_ref()) {
            (Some(lq), Some(rq)) => *lq += rq,
            (None, Some(rq)) => self.quadratic = Some(rq.clone()),
            (Some(_), None) | (None, None) => (),
        }
        match (self.higher_order.as_mut(), rhs.higher_order.as_ref()) {
            (Some(lh), Some(rh)) => *lh += rh,
            (None, Some(rh)) => self.higher_order = Some(rh.clone()),
            (Some(_), None) | (None, None) => (),
        }
        Ok(())
    }
}

impl LmAddAssign<(&[VarRef], Bias)> for Expression {
    fn add_assign(&mut self, rhs: (&[VarRef], Bias)) -> LunaModelResult<()> {
        let (vars, bias) = rhs;
        match vars {
            [] => self.add_assign(bias)?,
            [u] => self.add_assign(u.mul(bias)?)?,
            [u, v] => {
                if let Some(q) = self.quadratic.as_mut() {
                    *q += (u.id, v.id, bias);
                } else {
                    let mut q = Quadratic::default();
                    q += (u.id, v.id, bias);
                    self.quadratic = Some(q);
                }
            }
            vs => {
                let vidxs = vs.iter().map(|v| v.id).collect_vec();

                if let Some(h) = self.higher_order.as_mut() {
                    *h += (vidxs.as_slice(), bias);
                } else {
                    let mut h = HigherOrder::default();
                    h += (vidxs.as_slice(), bias);
                    self.higher_order = Some(h);
                }
            }
        }
        Ok(())
    }
}

impl Expression {
    /// Adds `bias` times the product of `vars`, reduced the way `*` reduces it.
    ///
    /// Unlike adding `(vars, bias)`, this checks that each variable is alive and
    /// belongs to this environment, and it applies the variable-type rules, such
    /// as `x * x = x` for a binary `x`. It builds no intermediate expression.
    pub fn add_product(&mut self, vars: &[VarRef], bias: Bias) -> LunaModelResult<()> {
        for v in vars {
            check_envs(self, v)?;
        }
        let ids = vars.iter().map(|v| v.id).collect_vec();
        let reduced = if ids.len() < 2 {
            Some(ids)
        } else {
            let env = self.env.read_arc();
            reduce_vars_mul(&ids, |v| env[v].vtype, |v| env[v].inverted)
        };
        if let Some(ids) = reduced {
            self.aa(vec![VarMulRes::from((ids, bias))]);
        }
        Ok(())
    }
}

adds!(Expression => Bias, usize, VarRef, Expression);
radds!(Expression => Bias, usize, VarRef);

impl PrvAddAssign<Bias> for Expression {
    /// Internal fast path for adding a scalar bias.
    fn aa(&mut self, rhs: Bias) {
        self.offset += rhs;
    }
}

impl PrvAddAssign<Linear> for Expression {
    /// Internal fast path for adding linear storage directly.
    fn aa(&mut self, rhs: Linear) {
        self.linear += rhs;
    }
}

impl PrvAddAssign<Vec<VarMulRes>> for Expression {
    /// Internal accumulation path for multiplication results.
    ///
    /// Multiplication logic emits a stream of partially typed intermediate
    /// results (`Const`, `Lin`, `Quad`, `HiOr`), which are merged here into the
    /// final expression storage.
    fn aa(&mut self, rhs: Vec<VarMulRes>) {
        for item in rhs {
            match item {
                Const(c) => self.offset += c,
                Lin(l) => self.linear += l,
                Quad(q) => {
                    if let Some(expr_q) = self.quadratic.as_mut() {
                        *expr_q += q
                    } else {
                        let mut new_q = Quadratic::default();
                        new_q += q;
                        match new_q.is_zero() {
                            true => (),
                            false => self.quadratic = Some(new_q),
                        }
                    }
                }
                HiOr(h) => {
                    if let Some(expr_h) = self.higher_order.as_mut() {
                        *expr_h += h
                    } else {
                        let mut new_h = HigherOrder::default();
                        new_h += h;
                        match new_h.is_zero() {
                            true => (),
                            false => self.higher_order = Some(new_h),
                        }
                    }
                }
            }
        }
    }
}

impl PrvAddAssign<Option<Vec<VarMulRes>>> for Expression {
    /// Internal helper for optional multiplication result streams.
    fn aa(&mut self, rhs: Option<Vec<VarMulRes>>) {
        if let Some(vs) = rhs
            && !vs.is_empty()
        {
            self.aa(vs)
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::prelude::{ArcEnv, Expression, LmAddAssign, VarRef};
    use lunamodel_types::{Bias, Vtype};

    #[test]
    fn add_bias_to_expr() {
        let env = ArcEnv::default();

        let b: Bias = 12.34;
        let base = Expression::empty(env.clone());
        let base_res = (base.clone() + b).unwrap();

        {
            let e = base.clone();
            let res = e + b;
            assert_eq!(base_res, res.unwrap());
        }
        {
            let e = base.clone();
            let res = (&e) + b;
            assert_eq!(base_res, res.unwrap());
        }
        {
            let e = base.clone();
            let res = (&e) + b;
            assert_eq!(base_res, res.unwrap());
        }

        {
            let e = base.clone();
            let res = b + e;
            assert_eq!(base_res, res.unwrap());
        }
        {
            let e = base.clone();
            let res = b + (&e);
            assert_eq!(base_res, res.unwrap());
        }
        {
            let e = base.clone();
            let res = b + e;
            assert_eq!(base_res, res.unwrap());
        }
        {
            let e = base.clone();
            let res = b + (&e);
            assert_eq!(base_res, res.unwrap());
        }
    }

    #[test]
    fn add_assign_bias_to_expr() {
        let b = 12.34;
        let mut e = Expression::empty(ArcEnv::default());
        e.add_assign(&b).unwrap();
        e.add_assign(b).unwrap();
    }

    #[test]
    fn add_vref_to_expr() {
        let mut env = ArcEnv::default();
        let v: VarRef = env.insert("b", Vtype::Binary, None).unwrap();
        let base = Expression::empty(env.clone());
        let base_res = (base.clone() + v.clone()).unwrap();

        {
            let (v, e) = (v.clone(), base.clone());
            let res = e + &v;
            assert_eq!(base_res, res.unwrap());
        }
        {
            let (v, e) = (v.clone(), base.clone());
            let res = (&e) + v;
            assert_eq!(base_res, res.unwrap());
        }
        {
            let (v, e) = (v.clone(), base.clone());
            let res = (&e) + (&v);
            assert_eq!(base_res, res.unwrap());
        }
        {
            let (v, e) = (v.clone(), base.clone());
            let res = v + e;
            assert_eq!(base_res, res.unwrap());
        }
        {
            let (v, e) = (v.clone(), base.clone());
            let res = v + (&e);
            assert_eq!(base_res, res.unwrap());
        }
        {
            let (v, e) = (v.clone(), base.clone());
            let res = (&v) + e;
            assert_eq!(base_res, res.unwrap());
        }
        {
            let (v, e) = (v.clone(), base.clone());
            let res = (&v) + (&e);
            assert_eq!(base_res, res.unwrap());
        }
    }

    #[test]
    fn add_assign_vref_to_expr() {
        let mut env = ArcEnv::default();
        let v: VarRef = env.insert("b", Vtype::Binary, None).unwrap();
        let mut e = Expression::empty(env);
        e.add_assign(&v).unwrap();
        e.add_assign(v).unwrap();
    }

    #[test]
    fn add_product_reduces_like_mul() {
        let mut env = ArcEnv::default();
        let b: VarRef = env.insert("b", Vtype::Binary, None).unwrap();
        let s: VarRef = env.insert("s", Vtype::Spin, None).unwrap();
        let r: VarRef = env.insert("r", Vtype::Real, None).unwrap();
        let nb = (!&b).unwrap();
        for (u, v) in [
            (&b, &b),
            (&s, &s),
            (&r, &r),
            (&nb, &nb),
            (&b, &nb),
            (&b, &r),
        ] {
            let mut e = Expression::empty(env.clone());
            e.add_product(&[u.clone(), v.clone()], 2.0).unwrap();
            assert_eq!(e, ((u * v).unwrap() * 2.0).unwrap());
        }
    }

    #[test]
    fn add_assign_term_empty_slice_adds_bias() {
        let env = ArcEnv::default();
        let mut e = Expression::empty(env);

        e.add_assign((&[][..], 3.5)).unwrap();

        assert_eq!(e.offset, 3.5);
    }

    #[test]
    fn add_assign_term_single_var_adds_linear() {
        let mut env = ArcEnv::default();
        let a: VarRef = env.insert("a", Vtype::Binary, None).unwrap();
        let mut e = Expression::empty(env);

        e.add_assign((&[a.clone()][..], 2.0)).unwrap();

        assert_eq!(e.linear(a.id()), 2.0);
    }

    #[test]
    fn add_assign_term_two_vars_adds_quadratic() {
        let mut env = ArcEnv::default();
        let a: VarRef = env.insert("a", Vtype::Binary, None).unwrap();
        let b: VarRef = env.insert("b", Vtype::Binary, None).unwrap();
        let mut e = Expression::empty(env);

        e.add_assign((&[a.clone(), b.clone()][..], 4.0)).unwrap();
        // Adding a second term for the same pair should accumulate rather than overwrite.
        e.add_assign((&[a.clone(), b.clone()][..], 1.0)).unwrap();

        assert_eq!(e.quadratic(a.id(), b.id()), 5.0);
    }

    #[test]
    fn add_assign_term_many_vars_adds_higher_order() {
        let mut env = ArcEnv::default();
        let a: VarRef = env.insert("a", Vtype::Binary, None).unwrap();
        let b: VarRef = env.insert("b", Vtype::Binary, None).unwrap();
        let c: VarRef = env.insert("c", Vtype::Binary, None).unwrap();
        let mut e = Expression::empty(env);

        e.add_assign((&[a.clone(), b.clone(), c.clone()][..], 6.0))
            .unwrap();
        // Adding a second term for the same tuple should accumulate rather than overwrite.
        e.add_assign((&[a.clone(), b.clone(), c.clone()][..], 1.0))
            .unwrap();

        assert_eq!(e.higher_order(&[a.id(), b.id(), c.id()]), 7.0);
    }
}
