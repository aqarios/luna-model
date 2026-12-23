use fearless_simd::Level;
use indexmap::IndexMap;
use lunamodel_error::{LunaModelError, LunaModelResult};
use lunamodel_types::{Bound, Comparator, Vtype};
use lunamodel_utils::{float_eq, float_ge, float_le, validate_tol};
use std::{collections::HashSet, iter::once};

use super::Model;
use crate::{Bounds, Expression, Solution, solution::Column};

mod kernel;
use kernel::{Rows, Src};

impl Model {
    /// Evaluates a solution against the model.
    ///
    /// This populates derived solution fields such as `obj_values`,
    /// `constraints`, `variable_bounds`, and `feasible` while preserving the
    /// original column-oriented sample data and any raw solver energies.
    ///
    /// Solutions are aligned by variable name rather than environment index.
    ///
    /// For threads and errors, see
    /// [`evaluate_solution_with_tol`](Self::evaluate_solution_with_tol).
    pub fn evaluate_solution(&self, sol: &Solution) -> LunaModelResult<Solution> {
        self.evaluate_solution_with_tol(sol, None)
    }

    /// Evaluates a solution against the model using an optional comparison tolerance.
    ///
    /// `tol` is used when checking constraint comparisons (`==`, `<=`, and
    /// `>=`) so small floating-point drift does not make otherwise feasible
    /// samples fail constraint evaluation. If `tol` is `None`, the default
    /// tolerance is used by the underlying comparator.
    ///
    /// The returned solution has updated objective values, constraint results,
    /// variable-bound results, and feasibility flags.
    ///
    /// With the `parallel` Cargo feature, solutions with at least 64 samples
    /// and a work (terms of the objective and the constraints times samples)
    /// of at least 3,000,000 use up to 4 threads, and all threads from a work
    /// of 20,000,000 on, but no more than `LM_THREADS` allows (all threads if
    /// it is unset or `0`). The result does not depend on the number of
    /// threads.
    ///
    /// # Errors
    ///
    /// [`LunaModelError::Evaluation`] if the solution has no column for a
    /// variable of the model, and [`LunaModelError::Computation`] if
    /// `LM_THREADS` holds no non-negative integer. An error also results from
    /// a column that is not in the environment and from an invalid `tol`.
    pub fn evaluate_solution_with_tol(
        &self,
        sol: &Solution,
        tol: Option<f64>,
    ) -> LunaModelResult<Solution> {
        self.evaluate(sol, tol, None)
    }

    /// `evaluate_solution_with_tol`. With `threads` set, the samples are split
    /// as for that many threads on the current rayon pool, whatever their
    /// number; without it, the work decides (see `threads_for`).
    fn evaluate(
        &self,
        sol: &Solution,
        tol: Option<f64>,
        threads: Option<usize>,
    ) -> LunaModelResult<Solution> {
        let s = sol.len();

        // One pass over the columns finds the variable of each column. `true` marks a
        // variable that reads `1 - x` of its column.
        let env = self.environment.read_arc();
        let mut col_of: Vec<Option<(usize, bool)>> = vec![None; env.next_idx() as usize];
        let mut bounds = Vec::with_capacity(sol.samples.len());
        let mut missing = None;
        for (pos, name) in sol.samples.keys().enumerate() {
            match env.lookup(name).and_then(|vid| Ok((vid, env.get(vid)?))) {
                Ok((vid, var)) => {
                    col_of[vid as usize] = Some((pos, var.vtype() == Vtype::InvertedBinary));
                    bounds.push(*var.bounds());
                }
                Err(e) => {
                    missing = Some((pos, e));
                    break;
                }
            }
        }
        // An inverted binary without a column reads the column of its binary.
        for (&vid, var) in &env.variables {
            if let (Vtype::InvertedBinary, None, Some(x)) =
                (var.vtype(), col_of[vid as usize], var.inverted)
            {
                col_of[vid as usize] = col_of[x as usize].map(|(pos, _)| (pos, true));
            }
        }
        // Compare indices first: `check_alignment` builds a name per variable.
        let aligned = missing.is_none()
            && (col_of.iter().flatten().count() == env.len()
                || once(&self.objective)
                    .chain(self.constraints.iter().map(|(_, c)| &c.lhs))
                    .flat_map(Expression::var_indices)
                    .all(|v| col_of[v as usize].is_some()));
        drop(env);
        if !aligned {
            check_alignment(&self.required_columns(sol), &sol.variable_names())?;
        }
        // The first error in column order: a column without a variable, or an
        // invalid tolerance once a value is checked.
        if let Some((pos, e)) = missing {
            if pos > 0 && s > 0 {
                validate_tol(tol)?;
            }
            return Err(e);
        }
        let tol = match validate_tol(tol) {
            Ok(tol) => tol,
            Err(e) if s > 0 && !(sol.samples.is_empty() && self.constraints.is_empty()) => {
                return Err(e);
            }
            // No value and no constraint is checked, so the tolerance is not used.
            Err(_) => 0.0,
        };

        let mut feasible = vec![true; s];
        let mut nonfinite = None;
        let variable_bounds: IndexMap<String, Vec<bool>> = sol
            .samples
            .iter()
            .zip(&bounds)
            .map(|((name, col), b)| {
                let ok = check_bounds(&values(col)[..s], b, tol, &mut feasible, &mut nonfinite);
                (name.clone(), ok)
            })
            .collect();

        // The columns by variable index, as `SolutionLookup` reads them:
        // `1 - x` for an inverted binary, and zeros for a variable without a column.
        let zeros = vec![0.0; s];
        let column = |pos: usize| &values(&sol.samples[pos])[..s];
        let flipped: Vec<Option<Vec<f64>>> = col_of
            .iter()
            .map(|c| match *c {
                Some((pos, true)) => Some(column(pos).iter().map(|v| 1.0 - v).collect()),
                _ => None,
            })
            .collect();
        let cols: Vec<&[f64]> = col_of
            .iter()
            .zip(&flipped)
            .map(|(c, flipped)| match (c, flipped) {
                (_, Some(f)) => f.as_slice(),
                (Some((pos, _)), None) => column(*pos),
                (None, None) => &zeros,
            })
            .collect();

        let obj = Rows::new(&self.objective);
        let cons: Vec<_> = self
            .constraints
            .iter()
            .map(|(_, c)| (Rows::new(&c.lhs), c.comparator, c.rhs))
            .collect();
        let terms = obj.n_terms() + cons.iter().map(|c| c.0.n_terms()).sum::<usize>();
        let ctx = Ctx {
            cols: &cols,
            obj,
            cons,
            tol,
            pack: terms >= PACK_MIN_TERMS * cols.len(),
            level: Level::new(),
        };
        let mut obj_values = vec![0.0; s];
        let mut cres = vec![vec![false; s]; ctx.cons.len()];
        #[cfg(feature = "parallel")]
        {
            let split = match threads {
                Some(t) => Some((t, None)),
                // Read on every call, so that an invalid value fails on small inputs too.
                None => match threads_for(crate::threads::max_threads()?, s, terms) {
                    1 => None,
                    t => Some((t, Some(crate::threads::pool(t)?))),
                },
            };
            match split {
                Some((t, Some(pool))) => pool
                    .install(|| split_ranges(&ctx, t, &mut obj_values, &mut cres, &mut feasible)),
                Some((t, None)) => split_ranges(&ctx, t, &mut obj_values, &mut cres, &mut feasible),
                None => eval_all(&ctx, &mut obj_values, &mut cres, &mut feasible),
            }
        }
        #[cfg(not(feature = "parallel"))]
        {
            let _ = threads;
            eval_all(&ctx, &mut obj_values, &mut cres, &mut feasible);
        }
        drop(ctx);

        // A NaN or an infinity can give another result in the row form, e.g.,
        // `inf * (2 + 3 * 0)` is `inf`, but `inf * 2 + inf * 0 * 3` is NaN. Such
        // samples therefore go through `evaluate_sample_quick`, one at a time.
        if let Some(bad) = nonfinite {
            for i in (0..s).filter(|&i| bad[i]) {
                let lu: Vec<f64> = cols.iter().map(|c| c[i]).collect();
                obj_values[i] = self.objective.evaluate_sample_quick(&lu)?;
                let mut ok = variable_bounds.values().all(|b| b[i]);
                for ((_, c), r) in self.constraints.iter().zip(&mut cres) {
                    r[i] = c.evaluate_sample_quick(&lu, Some(tol))?;
                    ok &= r[i];
                }
                feasible[i] = ok;
            }
        }

        Ok(Solution {
            samples: sol.samples.clone(),
            counts: sol.counts.clone(),
            raw_energies: sol.raw_energies.clone(),
            timing: sol.timing.clone(),
            sense: sol.sense,
            obj_values: Some(obj_values),
            feasible: Some(feasible),
            constraints: self
                .constraints
                .iter()
                .map(|(n, _)| n.clone())
                .zip(cres)
                .collect(),
            variable_bounds,
        })
    }

    /// Names of the columns that `sol` needs: the variables of the model, and the
    /// binary of each inverted binary that has no column of its own.
    fn required_columns(&self, sol: &Solution) -> Vec<String> {
        let mut names: Vec<String> = self.vars().map(|v| v.name().unwrap()).collect();
        let env = self.environment.read_arc();
        let used = once(&self.objective)
            .chain(self.constraints.iter().map(|(_, c)| &c.lhs))
            .flat_map(Expression::var_indices);
        for v in used.filter_map(|v| env.get(v).ok()) {
            if v.vtype() == Vtype::InvertedBinary && !sol.samples.contains_key(&v.name.0) {
                let x = v.inverted.and_then(|x| env.get(x).ok());
                names.push(x.unwrap_or(v).name.0.to_string());
            }
        }
        names
    }
}

/// Terms per column from which the kernel packs blocks of samples. Packing
/// copies every column once per block, which costs more than it saves on
/// Max-Cut (2.5 terms per column) and knapsack (2 terms per column) models.
const PACK_MIN_TERMS: usize = 8;

/// The model in row form, the columns and the settings of one call.
struct Ctx<'a> {
    cols: &'a [&'a [f64]],
    obj: Rows<'a>,
    cons: Vec<(Rows<'a>, Comparator, f64)>,
    tol: f64,
    /// Copy each block of samples into one buffer, see [`PACK_MIN_TERMS`].
    pack: bool,
    level: Level,
}

/// Evaluates all samples on the current thread.
fn eval_all(ctx: &Ctx, obj: &mut [f64], cres: &mut [Vec<bool>], feas: &mut [bool]) {
    let mut cres: Vec<&mut [bool]> = cres.iter_mut().map(|v| v.as_mut_slice()).collect();
    eval_range(ctx, 0, obj, &mut cres, feas);
}

/// Evaluates the samples in ranges on the current rayon pool: about 4
/// ranges per thread with packing, else one, since the unpacked kernel
/// gains from long column streams. Each range is a multiple of 16 samples
/// and at least 32.
#[cfg(feature = "parallel")]
fn split_ranges(
    ctx: &Ctx,
    threads: usize,
    obj: &mut [f64],
    cres: &mut [Vec<bool>],
    feas: &mut [bool],
) {
    use rayon::prelude::*;
    let per_thread = if ctx.pack { 4 } else { 1 };
    let per = obj
        .len()
        .div_ceil(per_thread * threads)
        .next_multiple_of(16)
        .max(32);
    let mut ranges: Vec<Vec<&mut [bool]>> =
        (0..obj.len().div_ceil(per)).map(|_| Vec::new()).collect();
    for v in cres.iter_mut() {
        for (k, piece) in v.chunks_mut(per).enumerate() {
            ranges[k].push(piece);
        }
    }
    obj.par_chunks_mut(per)
        .zip(feas.par_chunks_mut(per))
        .zip(ranges)
        .enumerate()
        .for_each(|(k, ((o, f), mut c))| eval_range(ctx, k * per, o, &mut c, f));
}

/// Evaluates the samples `s0..s0 + obj.len()` block by block. With packing,
/// a block takes about 128 KB and is zero-padded to whole tiles of 16
/// samples; without, all samples form one block.
fn eval_range(ctx: &Ctx, s0: usize, obj: &mut [f64], cres: &mut [&mut [bool]], feas: &mut [bool]) {
    let n = obj.len();
    let block = match ctx.pack {
        true => auto_block(ctx.cols.len()).min(n),
        false => n,
    };
    if block == 0 {
        return;
    }
    let (mut xb, mut ob, mut lb) = (Vec::new(), Vec::new(), Vec::new());
    let width = |len: usize| {
        if ctx.pack {
            len.next_multiple_of(16)
        } else {
            len
        }
    };
    let (out, lhs) = (
        aligned(&mut ob, width(block)),
        aligned(&mut lb, width(block)),
    );
    for b0 in (0..n).step_by(block) {
        let len = block.min(n - b0);
        let w = width(len);
        let src = match ctx.pack {
            true => {
                let xb = aligned(&mut xb, ctx.cols.len() * w);
                pack(ctx.cols, s0 + b0, len, w, xb);
                Src::Packed { xb, stride: w }
            }
            false => Src::Cols {
                cols: ctx.cols,
                s0: s0 + b0,
            },
        };
        kernel::eval(ctx.level, &ctx.obj, src, &mut out[..w]);
        obj[b0..b0 + len].copy_from_slice(&out[..len]);
        for ((e, cmp, rhs), res) in ctx.cons.iter().zip(cres.iter_mut()) {
            kernel::eval(ctx.level, e, src, &mut lhs[..w]);
            let (res, feas) = (&mut res[b0..b0 + len], &mut feas[b0..b0 + len]);
            for ((r, f), &v) in res.iter_mut().zip(feas).zip(&lhs[..len]) {
                *r = compare(*cmp, v, *rhs, ctx.tol);
                *f &= *r;
            }
        }
    }
}

/// Samples per packed block, so that a block of `n_cols` columns takes about
/// 128 KB: a multiple of 32 between 32 and 512.
// shortcut: 128 KB is the L1 data cache of an Apple M5 performance core (48 KB
// on AMD Zen 5, where it also works); measure on other CPUs before tuning it.
fn auto_block(n_cols: usize) -> usize {
    (128 * 1024 / (8 * n_cols.max(1))).clamp(32, 512) / 32 * 32
}

/// Copies the samples `s0..s0 + len` of every column into `xb`, `stride`
/// values per column, zero-padded.
fn pack(cols: &[&[f64]], s0: usize, len: usize, stride: usize, xb: &mut [f64]) {
    for (dst, src) in xb.chunks_exact_mut(stride).zip(cols) {
        dst[..len].copy_from_slice(&src[s0..s0 + len]);
        dst[len..].fill(0.0);
    }
}

/// `len` values of `buf` from a 64-byte boundary on. A load of a tile then
/// never crosses a cache line, which makes the AVX2 and AVX-512 kernels 7% to
/// 29% faster on AMD Zen 5. The values are left as they are.
fn aligned(buf: &mut Vec<f64>, len: usize) -> &mut [f64] {
    if buf.len() < len + 8 {
        buf.resize(len + 8, 0.0);
    }
    let off = buf.as_ptr().align_offset(64).min(8);
    &mut buf[off..off + len]
}

/// `Comparator::evaluate` with the tolerance validated by the caller.
fn compare(cmp: Comparator, lhs: f64, rhs: f64, tol: f64) -> bool {
    match cmp {
        Comparator::Eq => float_eq(lhs, rhs, tol),
        Comparator::Le => float_le(lhs, rhs, tol),
        Comparator::Ge => float_ge(lhs, rhs, tol),
    }
}

/// The values of a column.
fn values(c: &Column) -> &[f64] {
    match c {
        Column::Binary(x) => &x.0,
        Column::Spin(x) => &x.0,
        Column::Integer(x) => &x.0,
        Column::Real(x) => &x.0,
    }
}

/// The results of `Bounds::evaluate` for the values `x` of one column. Also
/// clears `feasible` where a bound fails, and marks NaN and infinite values
/// in `nonfinite`.
fn check_bounds(
    x: &[f64],
    b: &Bounds,
    tol: f64,
    feasible: &mut [bool],
    nonfinite: &mut Option<Vec<bool>>,
) -> Vec<bool> {
    let side = |bound: Bound, free: f64| match bound {
        Bound::Bounded(v) => (false, v),
        Bound::Unbounded => (true, free),
    };
    let ((lo_free, lo), (hi_free, hi)) = (
        side(b.lower, f64::NEG_INFINITY),
        side(b.upper, f64::INFINITY),
    );
    // One pass without tolerance, which a NaN or an infinity fails.
    if x.iter()
        .fold(true, |ok, &v| ok & (v >= lo) & (v <= hi) & v.is_finite())
    {
        return vec![true; x.len()];
    }
    let bad = nonfinite.get_or_insert_with(|| vec![false; x.len()]);
    for (m, v) in bad.iter_mut().zip(x) {
        *m |= !v.is_finite();
    }
    x.iter()
        .zip(feasible)
        .map(|(&v, f)| {
            let ok = (lo_free | ge(v, lo, tol)) & (hi_free | ge(hi, v, tol));
            *f &= ok;
            ok
        })
        .collect()
}

/// `float_ge(a, b, tol)` without branches, so that the loop over a column vectorizes.
#[inline(always)]
fn ge(a: f64, b: f64, tol: f64) -> bool {
    let tol = tol + f64::EPSILON * a.abs().max(b.abs()).max(1.0);
    (a >= b) | (a.is_finite() & b.is_finite() & (b - a <= tol))
}

/// Threads for `s` samples of a model with `terms` terms in all, at most `max`.
#[cfg(feature = "parallel")]
fn threads_for(max: usize, s: usize, terms: usize) -> usize {
    let work = s.saturating_mul(terms);
    if s < PAR_MIN_SAMPLES || work < PAR_MIN_WORK {
        1
    } else if work < PAR_ALL_WORK {
        max.min(PAR_FEW_THREADS)
    } else {
        max
    }
}

/// Samples from which `evaluate_solution` uses threads. The smallest range has
/// 32 samples, so fewer than 64 samples do not make two full ranges.
#[cfg(feature = "parallel")]
const PAR_MIN_SAMPLES: usize = 64;

/// Work (terms times samples) from which `evaluate_solution` uses threads.
/// From here on, 4 awake threads are faster than one on all 23 inputs on an
/// Apple M5 (2.0 times as fast in the median) and on all 36 inputs on an AMD
/// Threadripper 9960X (1.95 times).
// shortcut: the value favors calls after an idle pause. From 1,000,000 on, 4
// threads are 1.2 to 1.5 times as fast in the median if the pool is awake, but
// on the Threadripper it takes 100 to 200 µs to wake it after 50 ms, and one
// thread is then faster on 15 of 18 inputs below 3,000,000. Lower the value if
// most callers evaluate small solutions in a tight loop.
#[cfg(feature = "parallel")]
const PAR_MIN_WORK: usize = 3_000_000;

/// Work from which `evaluate_solution` uses all threads.
// shortcut: from here on, all threads are faster than 4 on 8 of 11 inputs on
// the Apple M5 (10 threads) and on 23 of 24 on the Threadripper (48 threads on
// 24 cores), where they lose 14% on the other. Below, they are slower on most
// inputs. On the Threadripper, 24 threads take up to 24% less time than 48
// below 200,000,000 but up to 31% more above; measure a cap per core count if
// calls between these values matter.
#[cfg(feature = "parallel")]
const PAR_ALL_WORK: usize = 20_000_000;

/// Most threads below [`PAR_ALL_WORK`].
#[cfg(feature = "parallel")]
const PAR_FEW_THREADS: usize = 4;

/// Verifies that the solution contains every variable needed by the model.
///
/// Extra variables in the solution are currently tolerated; missing variables
/// are not.
fn check_alignment(expr_vars: &[String], sample_vars: &[String]) -> LunaModelResult<()> {
    let sample_set: HashSet<&str> = sample_vars.iter().map(String::as_str).collect();
    for ev in expr_vars {
        if !sample_set.contains(ev.as_str()) {
            return Err(LunaModelError::Evaluation(
                format!("variable '{ev}' is not contained in sample").into(),
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::SolutionLookup;
    use crate::{Constraint, bounds::LazyBounds};
    use lunamodel_types::{Sense, VarIdx};
    use rand::{RngExt, SeedableRng, rngs::StdRng, seq::SliceRandom};

    /// The former evaluation, one sample at a time, as the reference.
    fn reference(m: &Model, sol: &Solution, tol: Option<f64>) -> LunaModelResult<Solution> {
        check_alignment(&m.required_columns(sol), &sol.variable_names())?;

        let num_samples = sol.len();

        let mut newsol = Solution {
            samples: sol.samples.clone(),
            counts: sol.counts.clone(),
            raw_energies: sol.raw_energies.clone(),
            timing: sol.timing.clone(),
            sense: sol.sense,
            ..Default::default()
        };

        let mut obj_vals = Vec::with_capacity(num_samples);
        let mut feasible = Vec::with_capacity(num_samples);

        let mut constrs_results: Vec<Vec<bool>> = m
            .constraints
            .iter()
            .map(|_| Vec::with_capacity(num_samples))
            .collect();

        let cols: Vec<&Column> = sol.samples.values().collect();

        let sol_var_names = sol.variable_names();
        let mut vbounds: IndexMap<String, Vec<bool>> = IndexMap::with_capacity(sol_var_names.len());
        let mut all_vars_ok: Vec<bool> = vec![true; num_samples];

        for name in &sol_var_names {
            if let Some(col_idx) = sol.samples.get_index_of(name) {
                let v = m.environment.lookup(name)?;
                let b = v.bounds()?;
                let col = cols[col_idx];
                let bool_vec = (0..num_samples)
                    .map(|s_idx| {
                        let vok = b.evaluate(col[s_idx], tol)?;
                        if !vok {
                            all_vars_ok[s_idx] = false;
                        }
                        Ok(vok)
                    })
                    .collect::<LunaModelResult<Vec<bool>>>()?;
                vbounds.insert(name.clone(), bool_vec);
            }
        }

        let mut lookup = SolutionLookup::new(&m.environment.read_arc(), sol)?;

        for (sample, v_ok) in sol.samples().zip(all_vars_ok) {
            lookup.update(&sample)?;
            obj_vals.push(m.objective.evaluate_sample_quick(&lookup.lu)?);
            let mut all_constr_ok = true;
            for (val_res, c_res) in m
                .constraints
                .iter()
                .map(|(_, c)| c.evaluate_sample_quick(&lookup.lu, tol))
                .zip(constrs_results.iter_mut())
            {
                let val = val_res?;
                c_res.push(val);
                all_constr_ok = all_constr_ok && val;
            }
            feasible.push(v_ok && all_constr_ok);
        }

        newsol.obj_values = Some(obj_vals);
        newsol.feasible = Some(feasible);
        newsol.constraints = m
            .constraints
            .iter()
            .map(|(n, _)| n.clone())
            .zip(constrs_results)
            .collect();
        newsol.variable_bounds = vbounds;
        Ok(newsol)
    }

    /// Checks that `new` equals `old`, with objective values within a
    /// relative difference of 1e-9 (or equal bits, for NaN and infinities).
    fn check(new: &Solution, old: &Solution) {
        let (a, b) = (
            new.obj_values.as_ref().unwrap(),
            old.obj_values.as_ref().unwrap(),
        );
        assert_eq!(a.len(), b.len());
        for (i, (&x, &y)) in a.iter().zip(b).enumerate() {
            let close = (x - y).abs() <= 1e-9 * x.abs().max(y.abs()).max(1.0);
            assert!(
                close || x.to_bits() == y.to_bits(),
                "sample {i}: {x} against {y}"
            );
        }
        assert_eq!(new.feasible, old.feasible);
        assert_eq!(new.constraints, old.constraints);
        assert_eq!(new.variable_bounds, old.variable_bounds);
        assert_eq!(
            (&new.counts, &new.raw_energies, new.sense, &new.timing),
            (&old.counts, &old.raw_energies, old.sense, &old.timing)
        );
        let bits = |s: &Solution| -> Vec<(String, Vec<u64>)> {
            let v = |c: &Column| values(c).iter().map(|x| x.to_bits()).collect();
            s.samples.iter().map(|(n, c)| (n.clone(), v(c))).collect()
        };
        assert_eq!(bits(new), bits(old));
    }

    /// The size of a random model.
    struct Shape {
        vars: usize,
        /// Probability of each quadratic pair in the objective.
        quad: f64,
        /// Higher-order terms in the objective.
        ho: usize,
        constraints: usize,
        /// Use the inverted binaries of two variables in the terms.
        inverted: bool,
    }

    /// Random terms over `x` in `e`, including a cancelled quadratic term
    /// that stays in the storage with a zero bias.
    fn fill(rng: &mut StdRng, e: &mut Expression, x: &[VarIdx], quad: f64, ho: usize) {
        let coef = |rng: &mut StdRng| match rng.random_range(0..3) {
            0 => rng.random_range(-3..4) as f64,
            _ => rng.random_range(-2.0..2.0),
        };
        e.offset = coef(rng);
        for &v in x {
            if rng.random::<f64>() < 0.7 {
                e.linear += (v, coef(rng));
            }
        }
        for (i, &u) in x.iter().enumerate() {
            for &v in &x[i + 1..] {
                if rng.random::<f64>() < quad {
                    *e.quadratic.get_or_insert_default() += (u, v, coef(rng));
                }
            }
        }
        if x.len() >= 2 {
            let (u, v) = (x[0], x[x.len() - 1]);
            *e.quadratic.get_or_insert_default() += (u, v, 1.5);
            *e.quadratic.get_or_insert_default() += (u, v, -1.5);
        }
        for _ in 0..ho {
            let mut vs: Vec<VarIdx> = x.to_vec();
            vs.shuffle(rng);
            vs.truncate(rng.random_range(3..=5).min(x.len()));
            *e.higher_order.get_or_insert_default() += (vs.as_slice(), coef(rng));
        }
    }

    fn random_model(rng: &mut StdRng, sh: &Shape) -> Model {
        let mut m = Model::new(None, Some(Sense::Min));
        let mut x = Vec::new();
        for i in 0..sh.vars {
            let (vtype, b) = match i % 4 {
                0 => (Vtype::Binary, None),
                1 => (Vtype::Spin, None),
                2 => (Vtype::Integer, Some((-3.0, 4.0))),
                _ => (Vtype::Real, Some((-2.5, 3.5))),
            };
            let bounds = b.map(|(l, u)| {
                let upper = match rng.random::<f64>() < 0.3 {
                    true => Bound::Unbounded,
                    false => Bound::Bounded(u),
                };
                LazyBounds::new(Some(Bound::Bounded(l)), Some(upper))
            });
            x.push(m.add_var(&format!("x{i}"), vtype, bounds).unwrap().id());
        }
        if sh.inverted {
            for i in [0, 4].into_iter().filter(|&i| i < sh.vars) {
                let v = m.environment.get(x[i]);
                x.push(m.environment.insert_inverted(&v).unwrap().id());
            }
        }
        let mut obj = Expression::new(m.environment.clone());
        fill(rng, &mut obj, &x, sh.quad, sh.ho);
        m.set_objective(obj, None).unwrap();
        for k in 0..sh.constraints {
            let mut lhs = Expression::new(m.environment.clone());
            let (cmp, rhs) = match k % 3 {
                0 => (Comparator::Le, 1.0),
                1 => (Comparator::Ge, -1.0),
                _ => (Comparator::Eq, 1.0),
            };
            match cmp {
                // One-hot over three variables, which samples often satisfy.
                Comparator::Eq => {
                    for _ in 0..3 {
                        lhs.linear += (x[rng.random_range(0..x.len())], 1.0);
                    }
                }
                _ => {
                    let mut vs = x.clone();
                    vs.shuffle(rng);
                    vs.truncate(6);
                    fill(rng, &mut lhs, &vs, 0.3, k % 2);
                }
            }
            let c = Constraint::new(lhs, rhs, cmp, None).unwrap();
            m.add_constraint(c, Some(format!("c{k}"))).unwrap();
        }
        m
    }

    /// `s` random samples of every variable of the environment, in random
    /// column order. A fraction `nonfinite` of the values is NaN or infinite.
    fn random_solution(rng: &mut StdRng, m: &Model, s: usize, nonfinite: f64) -> Solution {
        let mut vars = m.environment.vars();
        vars.shuffle(rng);
        let mut samples = IndexMap::new();
        for v in vars {
            let vtype = v.vtype().unwrap();
            let mut x: Vec<f64> = (0..s)
                .map(|_| match vtype {
                    Vtype::Binary | Vtype::InvertedBinary => rng.random_range(0..2) as f64,
                    Vtype::Spin => [-1.0, 1.0][rng.random_range(0..2)],
                    Vtype::Integer => rng.random_range(-4..6) as f64,
                    // Values outside the bounds by more and by less than the default tolerance.
                    Vtype::Real => match rng.random_range(0..8) {
                        0 => 3.5 + 5e-7,
                        1 => -2.5 - 2e-6,
                        _ => rng.random_range(-3.0..4.5),
                    },
                })
                .collect();
            for xi in &mut x {
                if rng.random::<f64>() < nonfinite {
                    *xi = [f64::NAN, f64::INFINITY, f64::NEG_INFINITY][rng.random_range(0..3)];
                }
            }
            let col = match vtype {
                Vtype::Binary | Vtype::InvertedBinary => Column::binary(x),
                Vtype::Spin => Column::spin(x),
                Vtype::Integer => Column::integer(x),
                Vtype::Real => Column::real(x),
            };
            samples.insert(v.name().unwrap(), col);
        }
        Solution {
            samples,
            counts: vec![1; s],
            raw_energies: Some((0..s).map(|i| i as f64).collect()),
            sense: m.sense,
            ..Default::default()
        }
    }

    /// Linear, quadratic and higher-order models with constraints. With 30
    /// variables and all pairs the kernel packs blocks (at least 8 terms per
    /// column); the sparse ones read the columns in place.
    fn shapes() -> Vec<Shape> {
        let sh = |vars, quad, ho, constraints, inverted| Shape {
            vars,
            quad,
            ho,
            constraints,
            inverted,
        };
        vec![
            sh(9, 0.0, 0, 3, false),
            sh(30, 1.0, 0, 0, false),
            sh(30, 1.0, 5, 4, true),
            sh(40, 0.05, 0, 5, true),
            sh(12, 0.2, 40, 3, false),
            sh(6, 0.5, 0, 0, false),
        ]
    }

    const SAMPLE_COUNTS: [usize; 11] = [0, 1, 2, 15, 16, 17, 31, 33, 100, 257, 600];

    #[test]
    fn random_models_match_old() {
        let mut rng = StdRng::seed_from_u64(1);
        for sh in shapes() {
            for _ in 0..3 {
                let m = random_model(&mut rng, &sh);
                for s in SAMPLE_COUNTS {
                    let sol = random_solution(&mut rng, &m, s, 0.0);
                    for tol in [None, Some(1e-3), Some(0.0)] {
                        let new = m.evaluate_solution_with_tol(&sol, tol).unwrap();
                        check(&new, &reference(&m, &sol, tol).unwrap());
                    }
                }
            }
        }
    }

    #[test]
    fn nan_and_infinities_match_old() {
        let mut rng = StdRng::seed_from_u64(2);
        for sh in shapes() {
            let m = random_model(&mut rng, &sh);
            for s in SAMPLE_COUNTS {
                for nonfinite in [0.002, 0.05] {
                    let sol = random_solution(&mut rng, &m, s, nonfinite);
                    let new = m.evaluate_solution(&sol).unwrap();
                    check(&new, &reference(&m, &sol, None).unwrap());
                }
            }
        }
    }

    #[test]
    fn many_blocks_match_old() {
        // 60 variables: blocks of 256 samples; 1000 samples end in a block of 232.
        // 2000 samples are enough work for the thread pool, see `PAR_MIN_WORK`.
        let mut rng = StdRng::seed_from_u64(3);
        let sh = Shape {
            vars: 60,
            quad: 1.0,
            ho: 3,
            constraints: 6,
            inverted: true,
        };
        let m = random_model(&mut rng, &sh);
        for s in [255, 256, 257, 1000, 2000] {
            let sol = random_solution(&mut rng, &m, s, 0.001);
            check(
                &m.evaluate_solution(&sol).unwrap(),
                &reference(&m, &sol, None).unwrap(),
            );
        }
    }

    /// Bits of the objective values.
    #[cfg(feature = "parallel")]
    fn obj_bits(s: &Solution) -> Vec<u64> {
        let obj = s.obj_values.as_ref().unwrap();
        obj.iter().map(|x| x.to_bits()).collect()
    }

    #[cfg(feature = "parallel")]
    #[test]
    fn same_bits_on_any_pool() {
        let mut rng = StdRng::seed_from_u64(4);
        for sh in shapes() {
            let m = random_model(&mut rng, &sh);
            for s in [33, 100, 1000, 1037] {
                let sol = random_solution(&mut rng, &m, s, 0.001);
                let serial = m.evaluate(&sol, None, None).unwrap();
                check(&serial, &reference(&m, &sol, None).unwrap());
                for threads in [1, 2, 3, 8] {
                    let pool = crate::threads::pool(threads).unwrap();
                    let got = pool
                        .install(|| m.evaluate(&sol, None, Some(threads)))
                        .unwrap();
                    assert_eq!(
                        obj_bits(&got),
                        obj_bits(&serial),
                        "{threads} threads, {s} samples"
                    );
                    assert_eq!(got.feasible, serial.feasible);
                    assert_eq!(got.constraints, serial.constraints);
                    assert_eq!(got.variable_bounds, serial.variable_bounds);
                }
            }
        }
    }

    /// Shifting the first sample moves every sample through each position of a
    /// tile of 32, a tile of 16 and the scalar tail.
    #[test]
    fn same_bits_at_any_position() {
        let mut rng = StdRng::seed_from_u64(6);
        for sh in shapes() {
            let m = random_model(&mut rng, &sh);
            let sol = random_solution(&mut rng, &m, 100, 0.0);
            let cols: Vec<&[f64]> = sol.samples.values().map(values).collect();
            let rows = Rows::new(&m.objective);
            let eval = |s0: usize| {
                let mut out = vec![0.0; 100 - s0];
                kernel::eval(Level::new(), &rows, Src::Cols { cols: &cols, s0 }, &mut out);
                out.iter().map(|x| x.to_bits()).collect::<Vec<_>>()
            };
            let all = eval(0);
            for s0 in 1..100 {
                assert_eq!(eval(s0), all[s0..], "from sample {s0}");
            }
        }
    }

    #[test]
    fn errors_match_old() {
        let mut rng = StdRng::seed_from_u64(5);
        let sh = Shape {
            vars: 8,
            quad: 0.5,
            ho: 0,
            constraints: 2,
            inverted: false,
        };
        let m = random_model(&mut rng, &sh);
        let other = random_model(&mut rng, &sh);
        let err = |r: LunaModelResult<Solution>| format!("{:?}", r.err());
        let same = |sol: &Solution, tol: Option<f64>| {
            let (new, old) = (
                m.evaluate_solution_with_tol(sol, tol),
                reference(&m, sol, tol),
            );
            assert_eq!(
                new.is_ok(),
                old.is_ok(),
                "{:?} against {:?}",
                new.err(),
                old.err()
            );
            match (new, old) {
                (Ok(new), Ok(old)) => check(&new, &old),
                (new, old) => assert_eq!(err(new), err(old)),
            }
        };
        let full = random_solution(&mut rng, &m, 20, 0.0);
        let empty = random_solution(&mut rng, &m, 0, 0.0);
        let foreign = random_solution(&mut rng, &other, 20, 0.0).samples;
        let without = |sol: &Solution, name: &str| {
            let mut sol = sol.clone();
            sol.samples.shift_remove(name);
            sol
        };
        let with_foreign = |sol: &Solution, at: usize| {
            let mut sol = sol.clone();
            sol.samples
                .shift_insert(at, "foreign".into(), foreign[0].clone());
            sol
        };
        for tol in [None, Some(2.0), Some(-1.0), Some(f64::NAN)] {
            same(&full, tol);
            same(&empty, tol);
            // A missing variable of the model.
            same(&without(&full, "x1"), tol);
            // A column without a variable, first or later, with and without samples.
            for at in [0, 3] {
                same(&with_foreign(&full, at), tol);
                same(&with_foreign(&empty, at), tol);
                same(&with_foreign(&without(&full, "x2"), at), tol);
            }
        }
        // A variable of the environment that the model does not use.
        let mut unused = m.clone();
        unused.add_var("unused", Vtype::Real, None).unwrap();
        for tol in [None, Some(2.0)] {
            let (new, old) = (
                unused.evaluate_solution_with_tol(&full, tol),
                reference(&unused, &full, tol),
            );
            assert_eq!(err(new), err(old));
        }
        check(
            &unused.evaluate_solution(&full).unwrap(),
            &reference(&unused, &full, None).unwrap(),
        );
    }

    #[test]
    fn missing_columns_match_old() {
        // A solution needs no column for an inverted binary, but one for `x1`,
        // which the model uses. The variable `unused` is in no term.
        let mut rng = StdRng::seed_from_u64(7);
        let sh = Shape {
            vars: 12,
            quad: 1.0,
            ho: 8,
            constraints: 3,
            inverted: true,
        };
        let mut m = random_model(&mut rng, &sh);
        m.add_var("unused", Vtype::Real, None).unwrap();
        let mut sol = random_solution(&mut rng, &m, 40, 0.0);
        for v in m.environment.vars() {
            if v.vtype().unwrap() == Vtype::InvertedBinary {
                sol.samples.shift_remove(&v.name().unwrap());
            }
        }
        sol.samples.shift_remove("unused");
        assert_eq!(sol.samples.len(), 12);
        check(
            &m.evaluate_solution(&sol).unwrap(),
            &reference(&m, &sol, None).unwrap(),
        );
        sol.samples.shift_remove("x1");
        let (new, old) = (m.evaluate_solution(&sol), reference(&m, &sol, None));
        assert_eq!(
            format!("{:?}", new.unwrap_err()),
            format!("{:?}", old.unwrap_err())
        );
    }

    #[test]
    fn inverted_binary_without_a_column_reads_one_minus_x() {
        let mut m = Model::new(None, None);
        let x = m.add_var("x", Vtype::Binary, None).unwrap();
        let nx = m.environment.insert_inverted(&x).unwrap().id();
        let mut obj = Expression::new(m.environment.clone());
        obj.linear += (nx, 2.0);
        m.set_objective(obj, None).unwrap();
        let mut lhs = Expression::new(m.environment.clone());
        lhs.linear += (nx, 1.0);
        m.add_constraint(
            Constraint::new(lhs, 0.0, Comparator::Le, None).unwrap(),
            Some("c".into()),
        )
        .unwrap();
        let mut sol = Solution {
            samples: IndexMap::from([("x".to_string(), Column::binary(vec![1.0, 0.0]))]),
            counts: vec![1; 2],
            ..Default::default()
        };

        let res = m.evaluate_solution(&sol).unwrap();
        assert_eq!(res.obj_values, Some(vec![0.0, 2.0]));
        assert_eq!(res.constraints["c"], [true, false]);
        assert_eq!(res.feasible, Some(vec![true, false]));

        let mut lookup = SolutionLookup::new(&m.environment.read_arc(), &sol).unwrap();
        for (sample, want) in sol.samples().zip([[1.0, 0.0], [0.0, 1.0]]) {
            lookup.update(&sample).unwrap();
            assert_eq!(lookup.lu, want);
        }

        // Without a column for `x`, the value of `~x` is unknown.
        sol.samples.shift_remove("x");
        let err = m.evaluate_solution(&sol).unwrap_err().to_string();
        assert!(err.contains("variable 'x' is not contained"), "{err}");
    }

    #[test]
    fn no_columns() {
        // Without columns, `len` is the number of counts and every variable reads 0.
        let mut m = Model::new(None, None);
        let mut obj = Expression::new(m.environment.clone());
        obj.offset = 2.5;
        m.set_objective(obj, None).unwrap();
        let sol = Solution {
            counts: vec![1; 5],
            ..Default::default()
        };
        for tol in [None, Some(2.0)] {
            let (new, old) = (
                m.evaluate_solution_with_tol(&sol, tol),
                reference(&m, &sol, tol),
            );
            check(&new.unwrap(), &old.unwrap());
        }
        let lhs = Expression::new(m.environment.clone());
        m.add_constraint(
            Constraint::new(lhs, 1.0, Comparator::Le, None).unwrap(),
            None,
        )
        .unwrap();
        for tol in [None, Some(2.0)] {
            let (new, old) = (
                m.evaluate_solution_with_tol(&sol, tol),
                reference(&m, &sol, tol),
            );
            match (new, old) {
                (Ok(new), Ok(old)) => check(&new, &old),
                (new, old) => assert_eq!(format!("{:?}", new.err()), format!("{:?}", old.err())),
            }
        }
    }
}
