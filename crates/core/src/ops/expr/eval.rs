//! Evaluation helpers for expressions against sample-like data.

use lunamodel_error::{LunaModelError, LunaModelResult};
use lunamodel_types::Bias;

use crate::{
    Solution,
    model::evaluation::{evaluate_expression, values},
    ops::Lookup,
    prelude::Expression,
    traits::TryIndex,
};

impl Expression {
    /// Evaluates the expression for every sample of a solution.
    ///
    /// This gives the values of [`evaluate_sampleset`](Self::evaluate_sampleset)
    /// up to rounding, since the order of the additions differs. It uses the
    /// kernel and the thread rules of
    /// [`Model::evaluate_solution`](crate::Model::evaluate_solution).
    ///
    /// # Errors
    ///
    /// [`LunaModelError::VariableNotExisting`] if the solution has samples but
    /// no column for a variable of the expression. An inverted binary needs the
    /// column of its binary. With the `parallel` Cargo feature,
    /// [`LunaModelError::Computation`] if `LM_THREADS` holds no non-negative
    /// integer.
    pub fn evaluate_solution(&self, sol: &Solution) -> LunaModelResult<Vec<Bias>> {
        let s = sol.len();
        let env = self.env.read_arc();
        // Mark the variables by index: `complete_vars` hashes every term.
        let mut seen = vec![false; env.next_idx() as usize];
        let vars = self
            .var_indices()
            .filter(|&v| !std::mem::replace(&mut seen[v as usize], true));
        let mut lookup = Lookup::new(&env, vars)?;
        drop(env);
        if s == 0 {
            return Ok(Vec::new());
        }

        let mut used = Vec::with_capacity(lookup.vids.len());
        for name in &lookup.vnames {
            let col = sol
                .samples
                .get(name)
                .ok_or_else(|| LunaModelError::VariableNotExisting(name.as_str().into()))?;
            used.push(&values(col)[..s]);
        }
        let flipped: Vec<Option<Vec<Bias>>> = used
            .iter()
            .zip(&lookup.inverted)
            .map(|(col, inv)| inv.then(|| col.iter().map(|x| 1.0 - x).collect()))
            .collect();
        let zeros = vec![0.0; s];
        let mut cols: Vec<&[Bias]> = vec![&zeros; lookup.lu.len()];
        for ((&v, col), flipped) in lookup.vids.iter().zip(&used).zip(&flipped) {
            cols[v as usize] = flipped.as_deref().unwrap_or(col);
        }

        let mut res = evaluate_expression(self, &cols, s)?;

        // A NaN or an infinity can give another result in the row form of the
        // kernel, so these samples go through `evaluate_sample_quick`.
        if !used
            .iter()
            .all(|col| col.iter().fold(true, |ok, x| ok & x.is_finite()))
        {
            for (i, r) in res.iter_mut().enumerate() {
                if used.iter().any(|col| !col[i].is_finite()) {
                    for &v in &lookup.vids {
                        lookup.lu[v as usize] = cols[v as usize][i];
                    }
                    *r = self.evaluate_sample_quick(&lookup.lu)?;
                }
            }
        }
        Ok(res)
    }

    /// Evaluates the expression over an iterator of samples.
    ///
    /// Each sample is converted into a temporary lookup vector keyed by the
    /// expression environment's variable indices, then evaluated with the fast
    /// index-based path.
    pub fn evaluate_sampleset<'s, Sample, S>(&self, sampleset: S) -> LunaModelResult<Vec<Bias>>
    where
        for<'v> Sample: 's + TryIndex<&'v str, Output = Bias, Err = LunaModelError>,
        S: Iterator<Item = Sample>,
    {
        let mut res = Vec::new();

        let mut lookup = Lookup::new(&self.env.read_arc(), self.complete_vars().map(|v| v.id()))?;
        for sample in sampleset {
            lookup.update(&sample)?;
            res.push(self.evaluate_sample_quick(&lookup.lu)?);
        }
        Ok(res)
    }

    /// Evaluates the expression against a single sample accessible by variable name.
    pub fn evaluate_sample<S>(&self, sample: &S) -> LunaModelResult<Bias>
    where
        for<'s> S: TryIndex<&'s str, Output = Bias, Err = LunaModelError>,
    {
        let mut lookup = Lookup::new(&self.env.read_arc(), self.complete_vars().map(|v| v.id()))?;
        lookup.update(sample)?;
        self.evaluate_sample_quick(&lookup.lu)
    }

    /// Evaluates the expression against a pre-built index lookup vector.
    ///
    /// This is the hot path used by bulk evaluation code once name-based lookup
    /// has already been resolved.
    pub fn evaluate_sample_quick(&self, lu: &[Bias]) -> LunaModelResult<Bias> {
        let mut val = self.offset;
        for (v, bias) in self.raw_linear_items() {
            val += lu[v as usize] * bias;
        }
        for (u, v, bias) in self.raw_quadratic_items() {
            val += lu[u as usize] * lu[v as usize] * bias;
        }
        for (vs, bias) in self.raw_higher_order_items() {
            val += vs.iter().fold(bias, |b, v| b * lu[*v as usize]);
        }
        Ok(val)
    }
}

#[cfg(test)]
mod tests {
    use indexmap::IndexMap;
    use lunamodel_types::Vtype;

    use super::*;
    use crate::{ArcEnv, solution::Column};

    /// `s` samples of a binary, a spin, an integer, and a real variable, and an
    /// expression with terms of degree 0 to 4 and an inverted binary. The
    /// solution also has a column `z`, which the expression does not use.
    fn setup(s: usize) -> (Expression, Solution) {
        let mut env = ArcEnv::default();
        let mut shared = env.clone();
        let mut id = |name: &str, vtype| shared.insert(name, vtype, None).unwrap().id();
        let b = env.insert("b", Vtype::Binary, None).unwrap();
        let nb = env.insert_inverted(&b).unwrap().id();
        let b = b.id();
        let (p, i, r) = (
            id("p", Vtype::Spin),
            id("i", Vtype::Integer),
            id("r", Vtype::Real),
        );
        id("z", Vtype::Real);
        id("unused", Vtype::Binary);
        let mut e = Expression::new(env);
        e.offset = 0.5;
        e.linear += (b, 1.5);
        e.linear += (nb, -2.0);
        *e.quadratic.get_or_insert_default() += (b, p, 3.0);
        *e.quadratic.get_or_insert_default() += (nb, i, 0.25);
        *e.quadratic.get_or_insert_default() += (i, i, -1.0);
        *e.higher_order.get_or_insert_default() += ([b, p, r].as_slice(), 0.7);
        *e.higher_order.get_or_insert_default() += ([nb, p, i, r].as_slice(), -1.3);

        let col = |f: fn(usize) -> f64| (0..s).map(f).collect::<Vec<_>>();
        let sol = Solution {
            samples: IndexMap::from([
                ("z".into(), Column::real(col(|k| k as f64))),
                ("r".into(), Column::real(col(|k| k as f64 * 0.37 - 5.0))),
                ("i".into(), Column::integer(col(|k| (k % 7) as f64 - 3.0))),
                (
                    "p".into(),
                    Column::spin(col(|k| if k % 3 == 0 { 1.0 } else { -1.0 })),
                ),
                ("b".into(), Column::binary(col(|k| (k % 2) as f64))),
            ]),
            counts: vec![1; s],
            ..Default::default()
        };
        (e, sol)
    }

    fn assert_close(got: &[f64], want: &[f64]) {
        assert_eq!(got.len(), want.len());
        for (k, (g, w)) in got.iter().zip(want).enumerate() {
            let same = g == w || (g.is_nan() && w.is_nan());
            assert!(
                same || (g - w).abs() <= 1e-12 * w.abs().max(1.0),
                "{k}: {g} vs {w}"
            );
        }
    }

    #[test]
    fn evaluate_solution_equals_evaluate_sampleset() {
        for s in [0, 1, 15, 16, 47, 200] {
            let (e, sol) = setup(s);
            let want = e.evaluate_sampleset(sol.samples()).unwrap();
            assert_close(&e.evaluate_solution(&sol).unwrap(), &want);
        }
    }

    #[test]
    fn evaluate_solution_with_non_finite_values() {
        let (e, mut sol) = setup(40);
        let Column::Real(r) = &mut sol.samples["r"] else {
            unreachable!()
        };
        (r.0[3], r.0[4], r.0[33]) = (f64::NAN, f64::INFINITY, f64::NEG_INFINITY);
        let want = e.evaluate_sampleset(sol.samples()).unwrap();
        assert!(want[3].is_nan());
        assert_close(&e.evaluate_solution(&sol).unwrap(), &want);
    }

    #[test]
    fn an_inverted_binary_ignores_its_own_column() {
        let (e, mut sol) = setup(5);
        let name = e
            .complete_vars()
            .find(|v| v.vtype().unwrap() == Vtype::InvertedBinary)
            .unwrap()
            .name()
            .unwrap();
        let want = e.evaluate_solution(&sol).unwrap();
        sol.samples.insert(name, Column::binary(vec![1.0; 5]));
        assert_close(&e.evaluate_sampleset(sol.samples()).unwrap(), &want);
        assert_close(&e.evaluate_solution(&sol).unwrap(), &want);
    }

    #[test]
    fn evaluate_solution_without_a_column() {
        for name in ["b", "p", "r"] {
            let (e, mut sol) = setup(3);
            sol.samples.shift_remove(name);
            let want = e.evaluate_sampleset(sol.samples()).unwrap_err();
            let got = e.evaluate_solution(&sol).unwrap_err();
            assert!(matches!(got, LunaModelError::VariableNotExisting(_)));
            assert_eq!(got.to_string(), want.to_string());
        }
        // Without samples, no column is read.
        let (e, mut sol) = setup(0);
        sol.samples.shift_remove("r");
        assert!(e.evaluate_solution(&sol).unwrap().is_empty());
    }

    #[test]
    fn evaluate_solution_of_a_constant_without_columns() {
        let mut e = Expression::new(ArcEnv::default());
        e.offset = 2.5;
        let sol = Solution {
            counts: vec![1; 3],
            ..Default::default()
        };
        assert_eq!(e.evaluate_solution(&sol).unwrap(), [2.5; 3]);
    }
}
