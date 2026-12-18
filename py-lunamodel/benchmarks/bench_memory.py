"""Peak heap of single operations, measured with memray.

memray intercepts ``malloc``, so it also counts the Rust allocations that Python
tools such as ``tracemalloc`` and ``pympler`` cannot see. It counts only what an
operation allocates while it runs, not the fixtures from ``setup``.
"""

import tempfile
from collections.abc import Callable
from pathlib import Path
from typing import ClassVar

import luna_model as lm

from ._models import HIGHER_ORDER, build, model_cache, needs, require, run_passes, unconstrained_binary_passes


def _peak_heap(op: Callable[[], object]) -> int:
    """Return the peak heap in bytes while ``op`` runs."""
    tracker = require("memray.Tracker")
    reader = require("memray.FileReader")
    with tempfile.TemporaryDirectory() as tmp:
        trace = Path(tmp) / "trace.bin"
        with tracker(trace):
            op()
        return reader(trace).metadata.peak_memory


class PeakHeap:
    """Large models: many constraints (graph_coloring), a dense objective (portfolio), degree 4 (labs)."""

    params: ClassVar = ["graph_coloring", "portfolio", "labs"]
    param_names: ClassVar = ["model"]
    unit = "bytes"
    setup_cache = staticmethod(model_cache)
    timeout = 600  # memray slows the 0.6 pipeline on graph_coloring to several minutes

    def setup(self, cache: dict, model: str) -> None:
        """Skip without memray; load the model."""
        require("memray")
        self.data = cache[model, "large"]
        self.model = lm.Model.deserialize(self.data)

    def track_build(self, _cache: dict, model: str) -> int:
        """Build the model with the Python API."""
        return _peak_heap(lambda: build(model, "large"))

    def track_deserialize(self, _cache: dict, _model: str) -> int:
        """Load the model from bytes."""
        return _peak_heap(lambda: lm.Model.deserialize(self.data))

    def track_lp_decode(self, _cache: dict, _model: str) -> int:
        """Parse the model from LP text."""
        lp = require("luna_model.translator.LpTranslator")
        text = lp.from_lm(self.model)
        return _peak_heap(lambda: lp.to_lm(text))

    track_lp_decode.setup = needs("luna_model.translator.LpTranslator", skip=HIGHER_ORDER)

    def track_full_pipeline(self, _cache: dict, _model: str) -> int:
        """Transform to an unconstrained binary minimization."""
        passes = unconstrained_binary_passes(self.model)
        return _peak_heap(lambda: run_passes(self.model, passes))

    track_full_pipeline.setup = needs(
        "luna_model.transformation.PassManager",
        "luna_model.transformation.passes.IntegerToBinaryPass",
        "luna_model.transformation.passes.EqualityConstraintsToQuadraticPenaltyPass",
        skip=HIGHER_ORDER,
    )

    def track_evaluate(self, _cache: dict, _model: str) -> int:
        """Evaluate 100 random samples."""
        solution = lm.Solution.from_random(100, seed=0, model=self.model)
        return _peak_heap(lambda: self.model.evaluate(solution))
