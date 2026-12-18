"""Operations on existing expressions and models: substitution, filtering, derivatives."""

from itertools import pairwise
from typing import ClassVar

import luna_model as lm

from ._models import needs, require

SIZES = [1_000, 10_000]


class Expressions:
    """Read-only operations on an expression with ``n`` linear and ``n - 1`` quadratic terms."""

    params: ClassVar = SIZES
    param_names: ClassVar = ["n"]

    def setup(self, n: int) -> None:
        """Create ``sum(c_i * x_i) + sum(x_i * x_{i+1})``."""
        self.model = lm.Model()
        self.x = [self.model.add_variable(f"x{i}") for i in range(n)]
        linear = lm.quicksum((i % 100 + 1) * v for i, v in enumerate(self.x))
        self.expr = linear + lm.quicksum(a * b for a, b in pairwise(self.x))

    def time_substitute(self, _n: int) -> None:
        """Replace one variable with ``1 - x_1``."""
        self.expr.substitute(self.x[0], 1 - self.x[1])

    def time_filter(self, _n: int) -> None:
        """Keep the terms with a coefficient above 50."""
        self.expr.filter(lambda _term, coef: coef > 50)  # noqa: PLR2004

    time_filter.setup = needs("luna_model.Expression.filter")

    def time_derivative(self, n: int) -> None:
        """Differentiate with respect to the middle variable."""
        self.expr.derivative(self.x[n // 2])

    time_derivative.setup = needs("luna_model.Expression.derivative")


class SubstituteMany:
    """``Model.substitute_many`` on half the variables; every sample gets a fresh model."""

    params: ClassVar = SIZES
    param_names: ClassVar = ["n"]
    number = 1

    def setup(self, n: int) -> None:
        """Create a model with a chain objective and ``n / 2`` constraints, and the substitutions."""
        require("luna_model.Model.substitute_many")
        self.model = lm.Model()
        x = [self.model.add_variable(f"x{i}") for i in range(n)]
        self.model.set_objective(lm.quicksum(x) + lm.quicksum(a * b for a, b in pairwise(x)))
        for a, b in zip(x[::2], x[1::2], strict=True):
            self.model.add_constraint(a + b <= 1)
        self.substitutions = {x[i]: 1 - x[i + 1] for i in range(0, n, 2)}

    def time_substitute_many(self, _n: int) -> None:
        """Replace every even variable with ``1 - x_{i+1}``."""
        self.model.substitute_many(self.substitutions)
