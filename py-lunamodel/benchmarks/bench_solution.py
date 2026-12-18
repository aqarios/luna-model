"""Solutions: random sampling and evaluating samples against a model."""

from typing import ClassVar

import luna_model as lm

from ._models import ALL_MODELS, model_cache

_SAMPLES = 100


class Solutions:
    """``Solution.from_random`` and ``Model.evaluate`` with 100 samples on the large models."""

    params: ClassVar = ALL_MODELS
    param_names: ClassVar = ["model"]
    setup_cache = staticmethod(model_cache)
    timeout = 600  # 0.5 needs more than the default 60 s for labs

    def setup(self, cache: dict, model: str) -> None:
        """Load the model and draw the samples for the evaluate benchmark."""
        self.model = lm.Model.deserialize(cache[model, "large"])
        self.solution = lm.Solution.from_random(_SAMPLES, seed=0, model=self.model)

    def time_from_random(self, _cache: dict, _model: str) -> None:
        """Draw random samples."""
        lm.Solution.from_random(_SAMPLES, seed=0, model=self.model)

    def time_evaluate(self, _cache: dict, _model: str) -> None:
        """Evaluate objective and constraints for every sample."""
        self.model.evaluate(self.solution)
