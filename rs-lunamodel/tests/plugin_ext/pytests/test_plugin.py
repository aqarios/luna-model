"""End-to-end test of a Python-wrapped plugin extension, driven entirely from Python.

The user imports the plugin, registers it, and builds a ``PassManager`` mixing the plugin pass with
a built-in pass — never touching Rust, C, or the descriptor. Reversal is exercised too.
"""

import importlib

import pytest

import luna_model
from luna_model import Model, Sense, Solution, Vtype
from luna_model.transformation import AnalysisPass, PassManager
from luna_model.transformation.key import AnalysisKey
from luna_model.transformation.passes import ChangeSensePass, MinValueForConstraintAnalysis

# Typed protobuf class generated from `protos/variable_count.proto` by conftest (via `protoc`),
# exactly as a real plugin author would generate + import theirs.
from variable_count_pb2 import VariableCount


@pytest.fixture(scope="session")
def plugin():
    module = importlib.import_module("luna_plugin_ext")
    # The one registration call the user makes; installs the plugin's reversal handlers.
    luna_model.register(module)
    return module


class PyVariableCount(AnalysisPass[VariableCount]):
    """A pure-Python analysis whose result is a shareable protobuf payload, so a plugin can consume
    it. Provides the same name/type-tag the Rust plugin transform decodes into."""

    PROVIDES = "luna_plugin_ext::variable-count"

    def name(self) -> str:
        return "py-variable-count"

    @classmethod
    def result_type_tag(cls) -> str:
        return "luna_plugin_ext::variable-count"

    def run(self, model, ctx) -> VariableCount:
        return VariableCount(count=model.num_variables)


def test_plugin_forward_and_reverse_from_python(plugin):
    model = Model("original")

    # A C-boundary plugin pass and a built-in pass, mixed in one manager.
    pm = PassManager([plugin.RenamePass(), ChangeSensePass(Sense.MAX)])
    out = pm.run(model)

    # The plugin's `forward` renamed the model; the built-in flipped the sense.
    assert out.model.name == "renamed-by-py-plugin"
    assert out.model.sense == Sense.MAX

    # Reversal dispatches back through both passes, including the plugin's C `backward`.
    solution = Solution([{}], counts=[1], obj_values=[0.0], env=out.model.environment)
    reversed_solution = out.record.backward(solution)
    assert reversed_solution is not None


def test_plugin_artifacts_restore_from_a_record(plugin):
    """``restore()`` rebuilds a plugin pass's typed artifact class from a ``PassManager`` record."""
    out = PassManager([plugin.RenamePass(), plugin.RenameAndCount()]).run(Model("original"))

    transform = out.record.find("py-rename").artifact
    assert transform.type_tag == "luna_model::CPluginArtifact"
    assert type(transform.restore()).__name__ == "RenameArtifact"
    composite = out.record.find("rename-and-count").artifact
    assert type(composite.restore()).__name__ == "RenameAndCountArtifact"


def test_plugin_analysis_feeds_plugin_transform(plugin):
    """plugin A's analysis result is consumed by plugin B's transform, mediated by luna_model.

    Both are C-boundary (Rust-backed) plugin passes mixed in one ``PassManager``: the analysis runs
    first and deposits its result; the transform ``require_analysis``-es it back across the C-ABI.
    """
    model = Model("m")
    vs = model.add_variables("x", 3)
    model.objective = vs.sum()

    pm = PassManager([plugin.CountVariablesAnalysis(), plugin.TagWithVariableCount()])
    out = pm.run(model)

    # The transform tagged the model with the count plugin A computed (3 variables).
    assert out.model.name == "vars=3"


def test_plugin_analysis_dependency_is_enforced(plugin):
    """Without plugin A's analysis, plugin B's required analysis is missing, so the run fails."""
    model = Model("m")
    vs = model.add_variables("x", 2)
    model.objective = vs.sum()

    pm = PassManager([plugin.TagWithVariableCount()])
    with pytest.raises(Exception):
        pm.run(model)


def test_pure_python_analysis_consumed_by_plugin(plugin):
    """A *pure-Python* analysis produces a protobuf result that a Rust plugin transform consumes.

    Proves the producer side is language-agnostic: the pure-Python result is serialized via
    ``SerializeToString`` and read back across the C-ABI by the plugin's ``require_analysis``.
    """
    model = Model("m")
    vs = model.add_variables("x", 3)
    model.objective = vs.sum()

    pm = PassManager([PyVariableCount(), plugin.TagWithVariableCount()])
    out = pm.run(model)

    assert out.model.name == "vars=3"


def test_plugin_transform_consumes_builtin_analysis(plugin):
    """A Rust plugin transform consumes a BUILT-IN luna-model analysis via the shared .proto.

    The twin of the C++ test: luna-model's own ``MinValueForConstraintAnalysis`` produces a
    ``MinConstraintValues`` result, which the plugin's ``TagWithMinConstraint`` reads back across the
    C-ABI *by type* (the tag is derived from the result type, not passed) and tags the model with the
    number of constraint entries.
    """
    model = Model("m")
    x = model.add_variable("x", vtype=Vtype.BINARY)
    y = model.add_variable("y", vtype=Vtype.BINARY)
    model.objective = x + y
    model.add_constraint(x + y <= 1, "c1")
    model.add_constraint(x <= 1, "c2")

    pm = PassManager([MinValueForConstraintAnalysis(), plugin.TagWithMinConstraint()])
    out = pm.run(model)

    assert out.model.name == "min-constraints:2"


def test_composite_transforms_and_provides(plugin):
    """A composite pass's transform half runs: one ``forward`` renames the model.

    ``RenameAndCount`` is the fused kind — a single pass that both mutates the model and produces an
    analysis result. Here we exercise the transform half in isolation.
    """
    model = Model("m")
    vs = model.add_variables("x", 3)
    model.objective = vs.sum()

    pm = PassManager([plugin.RenameAndCount()])
    out = pm.run(model)

    # The composite's `forward` renamed the model.
    assert out.model.name == "renamed-and-counted"


def test_composite_result_feeds_consumer(plugin):
    """A composite's *analysis* half feeds an existing consumer, mediated by luna_model.

    ``RenameAndCount`` publishes its variable count under the same slot plugin A's analysis uses, so
    ``TagWithVariableCount`` reads it back across the C-ABI exactly as before — proving the composite
    is a drop-in producer of the shared contract.
    """
    model = Model("m")
    vs = model.add_variables("x", 3)
    model.objective = vs.sum()

    pm = PassManager([plugin.RenameAndCount(), plugin.TagWithVariableCount()])
    out = pm.run(model)

    # The composite renamed the model, then the consumer overwrote the name with the count the
    # composite's analysis half published (3 variables).
    assert out.model.name == "vars=3"


def test_meta_analysis_feeds_consumer(plugin):
    """A meta-analysis introspects the following steps; its count feeds a consumer transform.

    ``CountFollowing`` reads no model — it counts the pipeline steps that follow it (the view starts
    at the meta pass's OWN position, so index 0 is the meta pass itself) and publishes the count,
    which ``TagWithFollowingCount`` reads back across the C-ABI. The view here is
    ``[CountFollowing, TagWithFollowingCount]`` — two steps, the first being the meta pass — so the
    consumer sees ``count == 2``.
    """
    model = Model("m")
    vs = model.add_variables("x", 3)
    model.objective = vs.sum()

    pm = PassManager([plugin.CountFollowing(), plugin.TagWithFollowingCount()])
    out = pm.run(model)

    assert out.model.name == "meta-steps=2"


def test_control_flow_plan_runs_chosen_steps(plugin):
    """A control-flow pass builds a plan of steps at run time, which the engine then runs.

    ``PickBranch`` reads the model/context and returns a ``ControlFlowPlan`` holding one transform
    step — the standalone rename. The engine executes that plan, so the model ends up renamed exactly
    as if ``RenamePass`` had run directly, proving the plan is built and its steps are driven.
    """
    model = Model("original")

    pm = PassManager([plugin.PickBranch()])
    out = pm.run(model)

    # The plan's single transform step renamed the model, just like RenamePass.forward does.
    assert out.model.name == "renamed-by-py-plugin"


def _three_variables() -> Model:
    model = Model("m")
    vs = model.add_variables("x", 3)
    model.objective = vs.sum()
    return model


def test_python_reads_plugin_analysis_result(plugin):
    """Python reads a plugin analysis result from the run's context.

    The result crosses the C ABI as bytes; ``require_analysis`` rebuilds it with the result class
    the plugin registered for its type tag.
    """
    out = PassManager([plugin.CountVariablesAnalysis()]).run(_three_variables())

    result = out.context.require_analysis(AnalysisKey("luna_plugin_ext::variable-count"))

    assert isinstance(result, plugin.VariableCountResult)
    assert VariableCount.FromString(bytes(result.serialize())).count == 3


def test_python_reads_composite_and_meta_analysis_results(plugin):
    """Composite and meta-analysis results are read back the same way."""
    out = PassManager([plugin.CountFollowing(), plugin.RenameAndCount()]).run(_three_variables())

    count = out.context.require_analysis(AnalysisKey("luna_plugin_ext::variable-count"))
    assert VariableCount.FromString(bytes(count.serialize())).count == 3
    following = out.context.require_analysis(AnalysisKey("luna_plugin_ext::following-count"))
    assert isinstance(following, plugin.FollowingCountResult)


def test_python_reads_missing_plugin_analysis_result(plugin):
    """An analysis that never ran still raises, and the default still applies."""
    out = PassManager([plugin.RenamePass()]).run(_three_variables())
    key = AnalysisKey("luna_plugin_ext::variable-count")

    with pytest.raises(Exception):
        out.context.require_analysis(key)
    assert out.context.require_analysis(key, default=7) == 7
