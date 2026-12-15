//! The `register_plugins!` macro.

/// Wires up the `__luna_register__` module hook that `luna_model.register(module)` invokes,
/// registering the reversal handlers for every listed reversible pass type (transforms), and
/// handing the host each pass's artifact class so `ErasedArtifact.restore()` can rebuild it. Every
/// listed type must be wrapped by `py_transform_plugin!` or `py_composite_plugin!`. Invoke
/// inside your `#[pymodule]` function, passing the module.
///
/// It also adds the `__luna_analysis_results__` hook, which hands the host the result class of
/// every composite and of every pass in the optional `analysis:` group (analysis and
/// meta-analysis passes wrapped by `py_analysis_plugin!` or `py_meta_analysis_plugin!`), keyed by
/// result type tag. With it, Python reads a plugin's result from a `PassContext` with
/// `require_analysis` like any other analysis result. Analysis passes are not reversible, so they
/// get no reversal handler.
///
/// ```ignore
/// #[pymodule]
/// fn my_ext(m: &Bound<'_, PyModule>) -> PyResult<()> {
///     m.add_class::<RelabelPass>()?;
///     luna_model_ffi::py::register_plugins!(m, Relabel)?;
///     Ok(())
/// }
/// ```
#[macro_export]
macro_rules! register_plugins {
    // Explicit kind groups. Transformation and composite passes are the reversible kinds; analyses
    // and meta-analyses only hand over their result class.
    (
        $module:expr,
        transform: [$($t:ty),* $(,)?],
        composite: [$($c:ty),* $(,)?],
        analysis: [$($a:ty),* $(,)?] $(,)?
    ) => {{
        /// Registers the reversal handlers and returns `{pass id: artifact class}`.
        #[::pyo3::pyfunction]
        fn __luna_register__(
            py: ::pyo3::Python<'_>,
        ) -> ::pyo3::PyResult<::pyo3::Bound<'_, ::pyo3::types::PyDict>> {
            use ::pyo3::types::PyDictMethods;
            $crate::py::ensure_c_api(py)?;
            let types = ::pyo3::types::PyDict::new(py);
            $(
                $crate::plugin::register_backward::<$t>()
                    .map_err($crate::py::error::into_pyerr)?;
                let (id, cls) = $crate::py::plugin_artifact_type::<$t, _>(py);
                types.set_item(id, cls)?;
            )*
            $(
                $crate::plugin::register_composite_backward::<$c>()
                    .map_err($crate::py::error::into_pyerr)?;
                let (id, cls) = $crate::py::plugin_artifact_type::<$c, _>(py);
                types.set_item(id, cls)?;
            )*
            ::core::result::Result::Ok(types)
        }
        /// Returns `{result type tag: result class}` for the passes that produce a result.
        #[::pyo3::pyfunction]
        fn __luna_analysis_results__(
            py: ::pyo3::Python<'_>,
        ) -> ::pyo3::PyResult<::pyo3::Bound<'_, ::pyo3::types::PyDict>> {
            use ::pyo3::types::PyDictMethods;
            let types = ::pyo3::types::PyDict::new(py);
            $(
                let (tag, cls) = $crate::py::plugin_result_type::<$c, _>(py);
                types.set_item(tag, cls)?;
            )*
            $(
                let (tag, cls) = $crate::py::plugin_result_type::<$a, _>(py);
                types.set_item(tag, cls)?;
            )*
            ::core::result::Result::Ok(types)
        }
        $module.add_function(::pyo3::wrap_pyfunction!(__luna_analysis_results__, $module)?)?;
        $module.add_function(::pyo3::wrap_pyfunction!(__luna_register__, $module)?)
    }};
    ($module:expr, transform: [$($t:ty),* $(,)?], composite: [$($c:ty),* $(,)?] $(,)?) => {
        $crate::register_plugins!(
            $module,
            transform: [$($t),*],
            composite: [$($c),*],
            analysis: []
        )
    };
    // Back-compat shorthand: a bare list is all transformation passes.
    ($module:expr, $($logic:ty),+ $(,)?) => {
        $crate::register_plugins!($module, transform: [$($logic),+], composite: [], analysis: [])
    };
}
