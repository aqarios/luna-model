"""Model construction: Python loops, the vectorized API, numpy-style arrays, and higher-order terms."""

from itertools import pairwise
from typing import ClassVar

import numpy as np

import luna_model as lm

from ._models import labs, require

SIZES = [1_000, 10_000]


class Build:
    """Construction with API that every release has."""

    params: ClassVar = SIZES
    param_names: ClassVar = ["n"]

    def setup(self, n: int) -> None:
        """Create ``n`` binary variables and an objective over them."""
        self.model = lm.Model()
        self.x = [self.model.add_variable(f"x{i}") for i in range(n)]
        self.coef = list(range(1, n + 1))
        self.expr = lm.quicksum(c * v for c, v in zip(self.coef, self.x, strict=True))

    def time_add_variable_loop(self, n: int) -> None:
        """Add ``n`` variables one by one."""
        model = lm.Model()
        for i in range(n):
            model.add_variable(f"x{i}")

    def time_quicksum(self, _n: int) -> None:
        """Sum ``c_i * x_i`` with ``quicksum``."""
        lm.quicksum(c * v for c, v in zip(self.coef, self.x, strict=True))

    def time_add_loop(self, _n: int) -> None:
        """Sum ``c_i * x_i`` with ``expr = expr + term``, which builds a new expression per term."""
        expr = self.coef[0] * self.x[0]
        for c, v in zip(self.coef[1:], self.x[1:], strict=True):
            expr = expr + c * v

    def time_iadd_loop(self, _n: int) -> None:
        """Sum ``c_i * x_i`` with ``expr += term``."""
        expr = self.coef[0] * self.x[0]
        for c, v in zip(self.coef[1:], self.x[1:], strict=True):
            expr += c * v

    def time_quadratic_chain(self, _n: int) -> None:
        """Sum ``x_i * x_{i+1}`` with ``expr += term``."""
        expr = self.x[0] * self.x[1]
        for a, b in pairwise(self.x[1:]):
            expr += a * b

    def time_cubic_chain(self, _n: int) -> None:
        """Sum ``x_i * x_{i+1} * x_{i+2}`` with ``quicksum``."""
        lm.quicksum(a * b * c for a, b, c in zip(self.x, self.x[1:], self.x[2:], strict=False))

    def time_set_objective(self, _n: int) -> None:
        """Set a prepared objective."""
        self.model.set_objective(self.expr)


class BuildInPlace:
    """Construction that changes the model, so every sample gets a fresh one."""

    params: ClassVar = SIZES
    param_names: ClassVar = ["n"]
    number = 1  # asv reruns setup before each sample only when every sample is one call
    timeout = 300  # releases before the linear `+=` fix take seconds per sample at n = 10k

    def setup(self, n: int) -> None:
        """Create a model with ``n`` binary variables."""
        self.model = lm.Model()
        self.x = [self.model.add_variable(f"x{i}") for i in range(n)]

    def time_objective_iadd(self, _n: int) -> None:
        """Add one variable at a time with ``model.objective += x_i``."""
        for v in self.x:
            self.model.objective += v

    def time_add_constraint_loop(self, _n: int) -> None:
        """Add ``x_i <= 1`` one by one with ``add_constraint``."""
        for v in self.x:
            self.model.add_constraint(v <= 1)

    def time_constraints_iadd(self, _n: int) -> None:
        """Add ``x_i <= 1`` one by one with ``model.constraints +=``."""
        for v in self.x:
            self.model.constraints += v <= 1


class Numpy:
    """numpy-style arrays of variables from ``Model.add_variables``."""

    params: ClassVar = SIZES
    param_names: ClassVar = ["n"]

    def setup(self, n: int) -> None:
        """Create an array of ``n`` binary variables and a coefficient vector."""
        require("luna_model.Model.add_variables")
        self.x = lm.Model().add_variables("x", n)
        self.c = np.random.default_rng(0).integers(1, 100, n).astype(float)

    def time_add_variables(self, n: int) -> None:
        """Add ``n`` variables in one call."""
        lm.Model().add_variables("x", n)

    def time_dot(self, _n: int) -> None:
        """Linear expression ``c @ x``."""
        self.c @ self.x

    def time_sum(self, _n: int) -> None:
        """``x.sum()``."""
        self.x.sum()

    def time_elementwise(self, _n: int) -> None:
        """Elementwise ``2 * x + 1``."""
        2 * self.x + 1

    def time_compare(self, _n: int) -> None:
        """Elementwise constraints ``x <= 1``."""
        self.x <= 1  # noqa: B015


class NumpyInPlace:
    """``add_constraints`` with numpy-style constraint arrays; every sample gets a fresh model."""

    params: ClassVar = SIZES
    param_names: ClassVar = ["n"]
    number = 1

    def setup(self, n: int) -> None:
        """Create a vector ``x`` of ``n`` and a matrix ``y`` of ``n / 10 x 10`` binary variables."""
        require("luna_model.Model.add_variables")
        self.model = lm.Model()
        self.x = self.model.add_variables("x", n)
        self.y = self.model.add_variables("y", (n // 10, 10))

    def time_add_constraints(self, _n: int) -> None:
        """Add ``x <= 1`` as one array."""
        self.model.add_constraints(self.x <= 1)

    def time_add_constraints_one_hot(self, _n: int) -> None:
        """Add one-hot rows ``y.sum(axis=1) == 1``."""
        self.model.add_constraints(self.y.sum(axis=1) == 1)


class NumpyDense:
    """Dense numpy-style algebra over ``k`` variables."""

    params: ClassVar = [100, 300, 1_000]
    param_names: ClassVar = ["k"]
    timeout = 300  # x @ Q @ x takes about 2 s per call at k = 1000

    def setup(self, k: int) -> None:
        """Create ``k`` binary variables, a dense ``k x k`` matrix and a ``k / 10 x k`` system."""
        require("luna_model.Model.add_variables")
        rng = np.random.default_rng(0)
        self.x = lm.Model().add_variables("x", k)
        self.q = rng.random((k, k))
        self.a = rng.random((k // 10, k))
        self.b = rng.random(k // 10) * k

    def time_quadratic_form(self, _k: int) -> None:
        """Quadratic form ``x @ Q @ x``."""
        self.x @ self.q @ self.x

    def time_matvec_compare(self, _k: int) -> None:
        """Constraint array ``A @ x <= b``."""
        self.a @ self.x <= self.b  # noqa: B015


class Labs:
    """Build the LABS model of degree 4 from expression products ``C_k * C_k``."""

    params: ClassVar = [128, 256, 512]
    param_names: ClassVar = ["n"]
    timeout = 600  # N = 512 gives 11M terms and takes about 15 s per call

    def time_build(self, n: int) -> None:
        """Build the model for a sequence of length ``n``."""
        labs(n)
