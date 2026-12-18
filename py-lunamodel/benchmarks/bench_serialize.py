"""Binary serialization of models and their parts."""

from collections.abc import Callable
from typing import Any, ClassVar

import luna_model as lm

from ._models import ALL_MODELS, SIZES, make_pass, model_cache, require


class Models:
    """Whole models."""

    params: ClassVar = [ALL_MODELS, SIZES]
    param_names: ClassVar = ["model", "size"]
    setup_cache = staticmethod(model_cache)

    def setup(self, cache: dict, model: str, size: str) -> None:
        """Load the model and keep its bytes."""
        self.data = cache[model, size]
        self.model = lm.Model.deserialize(self.data)

    def time_serialize(self, _cache: dict, _model: str, _size: str) -> None:
        """Model to bytes."""
        self.model.serialize()

    def time_deserialize(self, _cache: dict, _model: str, _size: str) -> None:
        """Bytes to model."""
        lm.Model.deserialize(self.data)


def _record(model: lm.Model) -> Any:  # noqa: ANN401
    manager = require("luna_model.transformation.PassManager")
    return manager([make_pass("BinarySpinPass", lm.Vtype.SPIN, None)]).run(model).record


# Each part gives (how to get it from a model, its decoder, whether the decoder takes the environment).
_PARTS: dict[str, tuple[Callable[[lm.Model], Any], str, bool]] = {
    "environment": (lambda m: m.environment, "luna_model.Environment.deserialize", False),
    "expression": (lambda m: m.objective, "luna_model.Expression.deserialize", True),
    "constraints": (lambda m: m.constraints, "luna_model.ConstraintCollection.deserialize", True),
    "solution": (lambda m: lm.Solution.from_random(3, seed=0, model=m), "luna_model.Solution.deserialize", False),
    "record": (_record, "luna_model.transformation.TransformationRecord.deserialize", False),
}


class Parts:
    """Parts of a large model: many constraints (graph_coloring) or a dense objective (portfolio)."""

    params: ClassVar = [list(_PARTS), ["graph_coloring", "portfolio"]]
    param_names: ClassVar = ["part", "model"]
    setup_cache = staticmethod(model_cache)

    def setup(self, cache: dict, part: str, model: str) -> None:
        """Get the part and encode it once for the decode benchmark."""
        get, decoder, with_env = _PARTS[part]
        self.decode = require(decoder)
        loaded = lm.Model.deserialize(cache[model, "large"])
        self.obj = get(loaded)
        data = self.obj.serialize()
        self.args = (data, loaded.environment) if with_env else (data,)

    def time_serialize(self, _cache: dict, _part: str, _model: str) -> None:
        """Part to bytes."""
        self.obj.serialize()

    def time_deserialize(self, _cache: dict, _part: str, _model: str) -> None:
        """Bytes to part."""
        self.decode(*self.args)
