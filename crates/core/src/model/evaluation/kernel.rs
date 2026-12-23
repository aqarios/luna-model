//! Block kernel of [`Model::evaluate_solution`](crate::Model::evaluate_solution).
//!
//! The kernel evaluates one expression for a block of samples and reads whole
//! sample columns, so there is no copy per sample. It factors the quadratic
//! part by rows, `E[s] = offset + sum_v c_v x_v[s] + sum_u x_u[s] (c_u +
//! sum_v b_uv x_v[s]) + higher order`, and keeps the row sum of a tile of 16
//! or 32 samples in registers. `fearless_simd::dispatch!` compiles the kernel
//! once per SIMD level and picks the best level of the CPU at run time, e.g.,
//! AVX2 or AVX-512 in a generic x86-64 build.
//!
//! Every sample gets the same operations in the same order, whether it lies
//! in a tile of 32, a tile of 16, the scalar tail or another range of samples.
//! The result of a sample therefore does not depend on how the caller splits
//! the samples, e.g., on the number of threads.

use fearless_simd::{Level, Simd, dispatch};
use lunamodel_types::OneVarTerm;

use crate::Expression;

/// An expression in row form. The rows point into the quadratic storage of
/// the expression, so only the row headers are new.
pub(super) struct Rows<'e> {
    offset: f64,
    /// `(u, c_u, row of u)`: the linear bias of `u` and its quadratic
    /// neighbors. Stored zero biases stay in the row and add `0 * x_v`.
    rows: Vec<(u32, f64, &'e [OneVarTerm])>,
    /// Linear terms of variables without a row.
    lin: Vec<(u32, f64)>,
    /// Higher-order terms of degree 3, of degree 4, and of any other degree.
    d3: Vec<([u32; 3], f64)>,
    d4: Vec<([u32; 4], f64)>,
    other: Vec<(&'e [u32], f64)>,
}

impl<'e> Rows<'e> {
    pub(super) fn new(e: &'e Expression) -> Self {
        let mut rows: Vec<_> = match &e.quadratic {
            Some(q) => q.iter().map(|(u, n)| (u, 0.0, n.0.as_slice())).collect(),
            None => Vec::new(),
        };
        // Both lists are sorted by variable index: merge the linear biases into the rows.
        let mut lin = Vec::new();
        let mut r = 0;
        for (v, b) in e.linear.iter() {
            while r < rows.len() && rows[r].0 < v {
                r += 1;
            }
            match rows.get_mut(r) {
                Some(row) if row.0 == v => row.1 = b,
                _ => lin.push((v, b)),
            }
        }
        let (mut d3, mut d4, mut other) = (Vec::new(), Vec::new(), Vec::new());
        for (vs, b) in e.raw_higher_order_items() {
            match *vs {
                [a, c, d] => d3.push(([a, c, d], b)),
                [a, c, d, f] => d4.push(([a, c, d, f], b)),
                _ => other.push((vs, b)),
            }
        }
        Self {
            offset: e.offset,
            rows,
            lin,
            d3,
            d4,
            other,
        }
    }

    /// Number of terms. A row counts its linear bias as one term.
    pub(super) fn n_terms(&self) -> usize {
        let quad: usize = self.rows.iter().map(|r| r.2.len() + 1).sum();
        quad + self.lin.len() + self.d3.len() + self.d4.len() + self.other.len()
    }
}

/// Where a kernel reads the samples of a block.
#[derive(Clone, Copy)]
pub(super) enum Src<'a> {
    /// A packed block: column `v` is `xb[v * stride..(v + 1) * stride]`, and
    /// the output starts at sample 0 of the block.
    Packed { xb: &'a [f64], stride: usize },
    /// The columns by variable index, and the sample where the output starts.
    Cols { cols: &'a [&'a [f64]], s0: usize },
}

/// Evaluates `e` for the samples of `src` into `out`: tiles of 32 samples,
/// then one tile of 16, then single samples.
pub(super) fn eval(level: Level, e: &Rows, src: Src, out: &mut [f64]) {
    let n32 = out.len() / 32 * 32;
    let (a, b) = out.split_at_mut(n32);
    match src {
        Src::Packed { xb, stride } => {
            if !a.is_empty() {
                dispatch!(level, simd => kernel::<_, 32>(
                    simd,
                    e,
                    #[inline(always)]
                    |v| &xb[v as usize * stride..(v as usize + 1) * stride],
                    a,
                ));
            }
            if !b.is_empty() {
                dispatch!(level, simd => kernel::<_, 16>(
                    simd,
                    e,
                    #[inline(always)]
                    |v| &xb[v as usize * stride + n32..(v as usize + 1) * stride],
                    b,
                ));
            }
        }
        Src::Cols { cols, s0 } => {
            if !a.is_empty() {
                dispatch!(level, simd => kernel::<_, 32>(
                    simd,
                    e,
                    #[inline(always)]
                    |v| &cols[v as usize][s0..],
                    a,
                ));
            }
            if !b.is_empty() {
                dispatch!(level, simd => kernel::<_, 16>(
                    simd,
                    e,
                    #[inline(always)]
                    |v| &cols[v as usize][s0 + n32..],
                    b,
                ));
            }
        }
    }
}

/// Whether `a.mul_add(b, c)` is one instruction at `level`. Without an FMA
/// instruction (generic x86-64 below AVX2, wasm32), `mul_add` is a slow libm
/// call per value, so the kernel computes `a * b + c` there.
#[inline(always)]
fn has_fma(level: Level) -> bool {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    return cfg!(target_feature = "fma") || level.as_avx2().is_some();
    #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
    {
        let _ = level;
        cfg!(any(target_arch = "aarch64", target_feature = "fma"))
    }
}

/// `a * b + c`, rounded once if `fused`.
#[inline(always)]
fn fmadd(fused: bool, a: f64, b: f64, c: f64) -> f64 {
    if fused { a.mul_add(b, c) } else { a * b + c }
}

/// `out[i] = E` for the samples `col(v)[i]`, with tiles of `W` samples and
/// single samples after the last full tile.
///
/// `dispatch!` compiles this function for one SIMD level, and code reaches
/// that level only if it is inlined, so this function and the closure `col`
/// must be `#[inline(always)]`.
#[inline(always)]
fn kernel<'a, S: Simd, const W: usize>(
    simd: S,
    e: &Rows,
    col: impl Fn(u32) -> &'a [f64],
    out: &mut [f64],
) {
    let f = has_fma(simd.level());
    let n = out.len();
    out.fill(e.offset);
    for &(v, b) in &e.lin {
        for (o, &xv) in out.iter_mut().zip(&col(v)[..n]) {
            *o = fmadd(f, b, xv, *o);
        }
    }
    let full = n - n % W;
    for &(u, cu, row) in &e.rows {
        let xu = &col(u)[..n];
        for c in (0..full).step_by(W) {
            let mut acc = [cu; W];
            for t in row {
                let xv: &[f64; W] = col(t.idx())[c..c + W].try_into().unwrap();
                for i in 0..W {
                    acc[i] = fmadd(f, t.bias(), xv[i], acc[i]);
                }
            }
            // Load both tiles before the first store: LLVM does not know that `out`
            // and the columns are disjoint, and would leave the whole tile scalar.
            let xuc: [f64; W] = xu[c..c + W].try_into().unwrap();
            let mut o: [f64; W] = out[c..c + W].try_into().unwrap();
            for i in 0..W {
                o[i] = fmadd(f, xuc[i], acc[i], o[i]);
            }
            out[c..c + W].copy_from_slice(&o);
        }
        for i in full..n {
            let mut acc = cu;
            for t in row {
                acc = fmadd(f, t.bias(), col(t.idx())[i], acc);
            }
            out[i] = fmadd(f, xu[i], acc, out[i]);
        }
    }
    // The higher-order terms multiply in the order of `Expression::evaluate_sample_quick`.
    for &(t, b) in &e.d3 {
        let (x0, x1, x2) = (&col(t[0])[..n], &col(t[1])[..n], &col(t[2])[..n]);
        for (((o, &a), &c), &d) in out.iter_mut().zip(x0).zip(x1).zip(x2) {
            *o += b * a * c * d;
        }
    }
    for &(t, b) in &e.d4 {
        let (x0, x1, x2, x3) = (
            &col(t[0])[..n],
            &col(t[1])[..n],
            &col(t[2])[..n],
            &col(t[3])[..n],
        );
        for ((((o, &a), &c), &d), &g) in out.iter_mut().zip(x0).zip(x1).zip(x2).zip(x3) {
            *o += b * a * c * d * g;
        }
    }
    for &(vs, b) in &e.other {
        for (i, o) in out.iter_mut().enumerate() {
            *o += vs.iter().fold(b, |acc, &v| acc * col(v)[i]);
        }
    }
}
