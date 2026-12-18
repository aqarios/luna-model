"""Translators: LP and MPS text, and dense QUBO matrices."""

from typing import ClassVar

import luna_model as lm

from ._models import MODELS, SIZES, model_cache, require, run_passes, skip_dense_penalty, unconstrained_binary_passes

# A dense QUBO matrix has n^2 float64 entries: 3000 variables already take 72 MB.
_MAX_QUBO_VARIABLES = 3_000


class Text:
    """LP and MPS: encode with ``from_lm``, decode with ``to_lm``."""

    params: ClassVar = [["lp", "mps"], MODELS, SIZES]
    param_names: ClassVar = ["format", "model", "size"]
    setup_cache = staticmethod(model_cache)

    def setup(self, cache: dict, fmt: str, model: str, size: str) -> None:
        """Load the model and encode it once for the decode benchmark."""
        self.translator = require(f"luna_model.translator.{fmt.capitalize()}Translator")
        self.model = lm.Model.deserialize(cache[model, size])
        self.text = self.translator.from_lm(self.model)

    def time_encode(self, _cache: dict, _fmt: str, _model: str, _size: str) -> None:
        """Model to text."""
        self.translator.from_lm(self.model)

    def time_decode(self, _cache: dict, _fmt: str, _model: str, _size: str) -> None:
        """Text to model."""
        self.translator.to_lm(self.text)


class Qubo:
    """QUBO matrices of the models after the full pipeline to unconstrained binary."""

    params: ClassVar = [MODELS, SIZES]
    param_names: ClassVar = ["model", "size"]
    setup_cache = staticmethod(model_cache)

    def setup(self, cache: dict, model: str, size: str) -> None:
        """Transform the model and encode it once for the decode benchmark."""
        skip_dense_penalty(model, size)
        self.translator = require("luna_model.translator.QuboTranslator")
        loaded = lm.Model.deserialize(cache[model, size])
        self.model = run_passes(loaded, unconstrained_binary_passes(loaded))
        if self.model.num_variables > _MAX_QUBO_VARIABLES:
            msg = f"{model}/{size}: {self.model.num_variables} variables give a dense matrix that is too large"
            raise NotImplementedError(msg)
        self.qubo = self.translator.from_lm(self.model)

    def time_encode(self, _cache: dict, _model: str, _size: str) -> None:
        """Model to QUBO matrix."""
        self.translator.from_lm(self.model)

    def time_decode(self, _cache: dict, _model: str, _size: str) -> None:
        """QUBO matrix to model."""
        q = self.qubo
        self.translator.to_lm(
            q.matrix, offset=q.offset, variable_names=list(q.variable_names), name=q.name, vtype=q.vtype
        )
