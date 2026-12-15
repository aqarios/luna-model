#[macro_use]
mod macros;

mod bounds;
mod constraint;
mod constraint_collection;
mod environment;
pub mod error;
mod expression;
mod model;
mod pass_context;
mod plugin;
mod sol;
mod types;
mod utils;
mod variable;

pub mod prelude;

// Re-exported so the plugin-authoring macros below can reference these crates through `$crate`,
// keeping extension authors' dependency list to just `pyo3` + `luna-model-ffi/py`.
pub use lunamodel_capi_pyffi;

// The plugin-authoring macros are `#[macro_export]`, so they live at the crate root
// (`luna_model_ffi::py_transform_plugin!`). Re-export them here so authors can also reach them under
// the `py` module — `luna_model_ffi::py::py_transform_plugin!(...)` — matching the single-package
// layout (the macros' own `$crate::…` paths still resolve against the crate root either way).
pub use crate::{
    py_analysis_plugin, py_composite_plugin, py_control_flow_plugin, py_meta_analysis_plugin,
    py_transform_plugin, register_plugins,
};

use crate::LunaModelCApi;
use crate::types::{EnumSet, ModelPart};
use lunamodel_capi_pyffi::C_API_CAPSULE_NAME;
use pyo3::PyTypeInfo;
use pyo3::exceptions::PyImportError;
use pyo3::prelude::{Bound, Py, PyAnyMethods, PyModule, PyResult, Python};
use pyo3::types::{PyCapsule, PyCapsuleMethods, PySet, PyType};
use std::sync::LazyLock;

static LUNA_MODEL: LazyLock<PyResult<Py<PyModule>>> =
    LazyLock::new(|| Python::attach(|py| PyModule::import(py, "luna_model").map(Bound::unbind)));

pub(crate) fn luna_model(py: Python<'_>) -> PyResult<Bound<'_, PyModule>> {
    LUNA_MODEL
        .as_ref()
        .map(|m| m.bind(py).clone())
        .map_err(|e| e.clone_ref(py))
}

/// Links a reversible plugin pass to the Python artifact class `A` that its `py_transform_plugin!`
/// or `py_composite_plugin!` generated, so `register_plugins!` can hand that class to the host,
/// which uses it in `ErasedArtifact.restore()`. Generic over `A` so the macros may implement it for
/// a pass type from another crate.
#[doc(hidden)]
pub trait PluginArtifactType<A: PyTypeInfo> {}

/// Returns `(P::ID, A)` for a pass `P` linked to its artifact class `A` by [`PluginArtifactType`].
/// Used by `register_plugins!`.
#[doc(hidden)]
pub fn plugin_artifact_type<P, A>(py: Python<'_>) -> (&'static str, Bound<'_, PyType>)
where
    P: crate::plugin::Reversible + PluginArtifactType<A>,
    A: PyTypeInfo,
{
    (P::ID, py.get_type::<A>())
}

/// Links a plugin pass that produces an analysis result (an analysis, composite or meta-analysis
/// pass) to the Python result class `R` its macro generated, so `register_plugins!` can hand that
/// class to the host, which rebuilds the result with it when Python reads it from a `PassContext`.
#[doc(hidden)]
pub trait PluginResultType<R: PyTypeInfo> {
    /// The [`AnalysisResult::static_type_tag`](crate::plugin::AnalysisResult::static_type_tag) of
    /// the pass's result.
    fn result_type_tag() -> &'static str;
}

/// Returns `(result type tag, R)` for a pass `P` linked to its result class `R` by
/// [`PluginResultType`]. Used by `register_plugins!`.
#[doc(hidden)]
pub fn plugin_result_type<P, R>(py: Python<'_>) -> (&'static str, Bound<'_, PyType>)
where
    P: PluginResultType<R>,
    R: PyTypeInfo,
{
    (P::result_type_tag(), py.get_type::<R>())
}

/// Converts a model-part set into a Python `set[luna_model.ModelPart]`. Used by the
/// plugin-authoring macros.
pub fn model_parts_to_py(py: Python<'_>, parts: EnumSet<ModelPart>) -> PyResult<Bound<'_, PySet>> {
    PySet::new(py, parts.iter().map(types::PyModelPart))
}

/// Ensures the host LunaModel C API table is installed for this extension.
///
/// Reads the `luna_model._lm._C_API` capsule and hands it to [`luna_model_ffi::init`] (idempotent).
/// Extension authors call this before any raw ABI use — e.g. before registering a plugin pass's
/// reversal handler, or before returning a plugin descriptor whose trampolines dispatch through
/// the table. The conversion wrappers call it automatically, so most code never needs to.
pub fn ensure_c_api(py: Python<'_>) -> PyResult<()> {
    if crate::is_initialized() {
        return Ok(());
    }

    let module = PyModule::import(py, "luna_model._lm")?;
    let capsule = module.getattr("_C_API")?.cast_into::<PyCapsule>()?;

    let pointer = capsule.pointer_checked(Some(C_API_CAPSULE_NAME))?;
    let table = pointer.cast::<LunaModelCApi>().as_ptr();

    match unsafe { crate::init(table) } {
        Ok(()) | Err(crate::InitError::AlreadyInitialized) => Ok(()),
        Err(error) => Err(PyImportError::new_err(error.to_string())),
    }
}
