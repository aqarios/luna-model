"""Content hash of models, as used to cache analyses."""

from typing import ClassVar

import luna_model as lm

from ._models import ALL_MODELS, SIZES, model_cache


class Hash:
    """``hash(model)`` walks the whole content, constraints included, every time; it has no cache."""

    params: ClassVar = [ALL_MODELS, SIZES]
    param_names: ClassVar = ["model", "size"]
    setup_cache = staticmethod(model_cache)

    def setup(self, cache: dict, model: str, size: str) -> None:
        """Load the model."""
        self.model = lm.Model.deserialize(cache[model, size])

    def time_model(self, _cache: dict, _model: str, _size: str) -> None:
        """Hash the model."""
        hash(self.model)
