//! Standalone Python utility functions exposed by the binding crate.
use lunamodel_core::{
    ArcEnv, Expression,
    ops::{LmAddAssign, LmMulAssign},
    prelude::VarRef,
};
use lunamodel_error::{LunaModelResult, py::PyStartCannotBeInferredError};
use numpy::{
    PyArray, PyArrayDyn, PyReadonlyArrayDyn,
    ndarray::{ArrayD, IxDyn},
};
use pyo3::{
    Bound, Py, PyAny, PyResult, Python,
    exceptions::PyValueError,
    intern, pyfunction,
    types::{PyAnyMethods, PyTypeMethods},
};

use crate::{
    PyExpression, PyVariable,
    args::{PyEnvArg, PyExprArg},
    environment::ACTIVE_ENV,
    utils::OpsOther,
};

#[pyfunction]
#[pyo3(signature=(iterable, start=None))]
pub fn quicksum(
    py: Python,
    iterable: &Bound<PyAny>,
    start: Option<PyExprArg>,
) -> PyResult<PyExpression> {
    let items = collect_items(iterable)?;
    let mut acc: PyExpression = match start {
        Some(s) => s.into(),
        None => Expression::empty(infer_env(py, &items)?).into(),
    };

    for item in items.into_iter() {
        let item = item?;
        if let Ok(e) = item.getattr("_expr") {
            acc.__iadd__(OpsOther::Expr(e.extract()?))?;
        } else if let Ok(v) = item.getattr("_v") {
            acc.__iadd__(OpsOther::Var(v.extract()?))?;
        } else {
            let obj = item.extract::<OpsOther>()?;
            acc.__iadd__(obj)?;
        }
        // TODO: return a well error in the else else case.
        // i.e., no Expression, PyExpression, Variable, PyVariable, or number
    }

    Ok(acc)
}

/// Multiplies the items of `iterable` into one expression, in place.
///
/// Without `start`, the empty product is the constant 1.
#[pyfunction]
#[pyo3(signature=(iterable, start=None))]
pub fn quickprod(
    py: Python,
    iterable: &Bound<PyAny>,
    start: Option<PyExprArg>,
) -> PyResult<PyExpression> {
    let items = collect_items(iterable)?;
    let mut acc: PyExpression = match start {
        Some(s) => s.into(),
        None => (Expression::empty(infer_env(py, &items)?) + 1.0)?.into(),
    };
    for item in items {
        acc.__imul__(item?.extract()?)?;
    }
    Ok(acc)
}

/// Collects the items of `iterable`. Arrays are flattened first.
fn collect_items<'py>(iterable: &Bound<'py, PyAny>) -> PyResult<Vec<PyResult<Bound<'py, PyAny>>>> {
    let typestr = iterable.get_type().name()?.to_string().to_uppercase();
    Ok(if typestr.contains("ARRAY") {
        iterable.call_method0("flatten")?.try_iter()?.collect()
    } else {
        iterable.try_iter()?.collect()
    })
}

/// Returns the environment for a missing start value.
///
/// `quicksum` and `quickprod` mirror Python's dynamic calling style, so they
/// take the active environment, else the environment of the first variable or
/// expression in `items`.
fn infer_env(py: Python, items: &[PyResult<Bound<PyAny>>]) -> PyResult<ArcEnv> {
    if let Some(env) = ACTIVE_ENV.with(|current| current.borrow().clone()) {
        return Ok(env.env);
    }
    for item in items.iter() {
        let obj = match item {
            Ok(e) => e,
            Err(err) => return Err(err.clone_ref(py)),
        };
        if let Ok(rhs) = obj.extract::<PyVariable>() {
            return Ok(rhs.v.env.clone());
        } else if let Ok(rhs) = obj.extract::<PyExpression>() {
            return Ok(rhs.environment()?.env);
        } else if let Ok(e) = obj.getattr("_expr") {
            let expr: PyExpression = e.extract()?;
            return Ok(expr.environment()?.env);
        } else if let Ok(v) = obj.getattr("_v") {
            let v: PyVariable = v.extract()?;
            return Ok(v.v.env.clone());
        }
    }
    Err(PyStartCannotBeInferredError::new_err(
        "start cannot be inferred and no active environment found.",
    ))
}

/// Sums products of numpy arrays over their last `axes` axes.
///
/// The arrays broadcast like in numpy. Each term multiplies one element of
/// each array, and each output element adds its terms into one accumulator.
/// Each element is read once, and float64 arrays need no Python objects.
/// Returns an object array of expressions with the leading broadcast shape.
#[pyfunction]
#[pyo3(name = "_sum_of_products", signature = (env, operands, axes=1))]
pub fn sum_of_products<'py>(
    py: Python<'py>,
    env: PyEnvArg,
    operands: Vec<Bound<'py, PyAny>>,
    axes: usize,
) -> PyResult<Bound<'py, PyArrayDyn<Py<PyAny>>>> {
    let arrays = operands
        .iter()
        .map(read_factors)
        .collect::<PyResult<Vec<_>>>()?;
    let ndim = arrays.iter().map(|a| a.ndim()).max().unwrap_or(0);
    if arrays.is_empty() || axes > ndim {
        return Err(PyValueError::new_err(format!(
            "expected at least one operand with {axes} axes"
        )));
    }
    let mut shape = vec![1; ndim];
    for a in &arrays {
        for (s, &d) in shape.iter_mut().rev().zip(a.shape().iter().rev()) {
            if *s == 1 {
                *s = d;
            }
        }
    }
    let views = arrays
        .iter()
        .map(|a| a.broadcast(shape.clone()))
        .collect::<Option<Vec<_>>>()
        .ok_or_else(|| {
            let shapes: Vec<_> = arrays.iter().map(|a| a.shape()).collect();
            PyValueError::new_err(format!(
                "operands could not be broadcast together with shapes {shapes:?}"
            ))
        })?;

    let (out_shape, sum_shape) = shape.split_at(ndim - axes);
    let (outputs, terms) = (out_shape.iter().product(), sum_shape.iter().product());
    // The views share one shape, so their iterators run in step, term by term.
    let mut iters: Vec<_> = views.iter().map(|v| v.iter()).collect();
    let (mut factors, mut vars) = (Vec::new(), Vec::new());
    let mut out = Vec::with_capacity(outputs);
    for _ in 0..outputs {
        let mut acc = Expression::empty(env.env.clone());
        for _ in 0..terms {
            factors.clear();
            factors.extend(iters.iter_mut().filter_map(Iterator::next));
            add_term(&mut acc, &factors, &mut vars)?;
        }
        out.push(Py::new(py, PyExpression::new(acc))?);
    }
    let out = ArrayD::from_shape_vec(IxDyn(out_shape), out).expect("one result per output");
    Ok(PyArray::from_owned_object_array(py, out))
}

/// Reads each element of a numpy array once. Float64 arrays need no Python objects.
fn read_factors(array: &Bound<PyAny>) -> PyResult<ArrayD<OpsOther>> {
    if let Ok(nums) = array.extract::<PyReadonlyArrayDyn<f64>>() {
        return Ok(nums.as_array().mapv(OpsOther::Num));
    }
    let objs: PyReadonlyArrayDyn<Py<PyAny>> = match array.extract() {
        Ok(objs) => objs,
        // Other dtypes, such as int or bool, as Python numbers.
        Err(_) => array.call_method1("astype", ("O",))?.extract()?,
    };
    let objs = objs.as_array();
    let items = objs
        .iter()
        .map(|o| read_factor(o.bind(array.py())))
        .collect::<PyResult<Vec<_>>>()?;
    Ok(ArrayD::from_shape_vec(objs.raw_dim(), items).expect("one factor per element"))
}

/// Reads a number, variable or expression.
fn read_factor(obj: &Bound<PyAny>) -> PyResult<OpsOther> {
    // `OpsOther::extract` raises and formats an error for each variant it skips,
    // which costs more than the whole term.
    if let Some(v) = obj.getattr_opt(intern!(obj.py(), "_v"))? {
        return Ok(OpsOther::Var(v.extract()?));
    }
    if let Some(e) = obj.getattr_opt(intern!(obj.py(), "_expr"))? {
        return Ok(OpsOther::Expr(e.extract()?));
    }
    obj.extract()
}

/// Adds the product of `factors` to `acc` in place.
fn add_term(
    acc: &mut Expression,
    factors: &[&OpsOther],
    vars: &mut Vec<VarRef>,
) -> LunaModelResult<()> {
    // A plain sum, as in `np.sum`, adds the expression without a copy.
    if let [OpsOther::Expr(e)] = factors {
        return acc.add_assign(&e.expr);
    }
    let mut bias = 1.0;
    let mut prod: Option<Expression> = None;
    vars.clear();
    for factor in factors {
        match factor {
            OpsOther::Num(b) => bias *= b,
            OpsOther::Var(v) => vars.push(v.v.clone()),
            OpsOther::Expr(e) => match prod.as_mut() {
                Some(p) => p.mul_assign(&e.expr)?,
                None => prod = Some(e.expr.clone().into()),
            },
        }
    }
    let Some(mut prod) = prod else {
        return acc.add_product(vars, bias);
    };
    for v in vars.iter() {
        prod.mul_assign(v)?;
    }
    prod.mul_assign(bias)?;
    acc.add_assign(&prod)
}
