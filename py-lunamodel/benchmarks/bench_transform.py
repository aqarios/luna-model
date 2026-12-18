"""Transformation passes on the fixture models."""

from collections.abc import Callable
from typing import Any, ClassVar

import luna_model as lm

from ._models import (
    ALL_MODELS,
    HIGHER_ORDER,
    MODELS,
    SIZES,
    canonical_passes,
    make_pass,
    model_cache,
    require,
    run_passes,
    skip_dense_penalty,
    unconstrained_binary_passes,
)


def _flip_sense(model: lm.Model) -> lm.Sense:
    return lm.Sense.MAX if model.sense == lm.Sense.MIN else lm.Sense.MIN


def _flip_vtype(model: lm.Model) -> lm.Vtype:
    return lm.Vtype.BINARY if model.name == "labs" else lm.Vtype.SPIN  # LABS is the only spin model


# Each case gives (passes that prepare the input, untimed; passes that are timed).
_CASES: dict[str, Callable[[lm.Model], tuple[list[Any], list[Any]]]] = {
    "binary_spin": lambda m: ([], [make_pass("BinarySpinPass", _flip_vtype(m), None)]),
    "change_sense": lambda m: ([], [make_pass("ChangeSensePass", _flip_sense(m))]),
    "ge_to_le": lambda _m: ([], [make_pass("GeToLeConstraintsPass")]),
    "integer_to_binary": lambda _m: ([], [make_pass("IntegerToBinaryPass")]),
    "le_to_eq": lambda _m: (
        [make_pass("GeToLeConstraintsPass")],
        [make_pass("MinValueForConstraintAnalysis"), make_pass("LeToEqConstraintsPass")],
    ),
    "reduce_inverted_binary": lambda _m: ([], [make_pass("ReduceInvertedBinaryPass")]),
    "eq_to_penalty": lambda _m: (
        canonical_passes(),
        [make_pass("MaxBiasAnalysis"), make_pass("EqualityConstraintsToQuadraticPenaltyPass")],
    ),
}


class Passes:
    """One pass at a time on the large models. setup prepares the input, so only the pass is timed."""

    params: ClassVar = [list(_CASES), ALL_MODELS]
    param_names: ClassVar = ["case", "model"]
    setup_cache = staticmethod(model_cache)
    timeout = 600  # binary_spin on labs: 3.7 s in 0.8.2, and releases before its rewrite are slower

    def setup(self, cache: dict, case: str, model: str) -> None:
        """Load the model, run the preparing passes and create the pass manager."""
        if model in HIGHER_ORDER and case not in ("binary_spin", "change_sense"):
            msg = f"{model} has no constraints and no integers, so {case} has nothing to do"
            raise NotImplementedError(msg)
        if case == "eq_to_penalty":
            skip_dense_penalty(model, "large")
        loaded = lm.Model.deserialize(cache[model, "large"])
        prepare, passes = _CASES[case](loaded)
        self.model = run_passes(loaded, prepare) if prepare else loaded
        self.manager = require("luna_model.transformation.PassManager")(passes)

    def time_pass(self, _cache: dict, _case: str, _model: str) -> None:
        """Run the pass."""
        self.manager.run(self.model)


class Pipeline:
    """The full pipeline from a constrained model to an unconstrained binary minimization."""

    params: ClassVar = [MODELS, SIZES]
    param_names: ClassVar = ["model", "size"]
    setup_cache = staticmethod(model_cache)
    timeout = 300  # 0.6 releases need about 55 s for graph_coloring/large

    def setup(self, cache: dict, model: str, size: str) -> None:
        """Load the model and create the pass manager."""
        skip_dense_penalty(model, size)
        self.model = lm.Model.deserialize(cache[model, size])
        self.manager = require("luna_model.transformation.PassManager")(unconstrained_binary_passes(self.model))

    def time_full_pipeline(self, _cache: dict, _model: str, _size: str) -> None:
        """Run all passes."""
        self.manager.run(self.model)
