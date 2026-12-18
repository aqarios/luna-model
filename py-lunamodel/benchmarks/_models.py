"""Shared fixtures for the benchmarks: seeded model generators and API guards.

asv imports every benchmark module once, against one release, to find the
benchmarks. A module that fails to import loses all its benchmarks for the
whole run. So the modules import only ``luna_model`` at the top, and look up
newer API in ``setup`` with `require` or `needs`. Both raise
``NotImplementedError`` when the API is missing, and asv then records the
benchmark as skipped for that release instead of failed.

The generators use only API that exists since luna-model 0.5.0.
"""

from __future__ import annotations

import importlib
from typing import TYPE_CHECKING, Any

import numpy as np

import luna_model as lm

if TYPE_CHECKING:
    from collections.abc import Callable

MODELS = ["knapsack", "set_cover", "graph_coloring", "portfolio", "qap"]
# Unconstrained models with terms above degree 2. LP, MPS, and QUBO cannot hold them.
HIGHER_ORDER = ["labs", "sat3"]
ALL_MODELS = MODELS + HIGHER_ORDER
SIZES = ["small", "large"]

# The size knob of each generator. Most give about 1k variables at "small" and 10k at "large".
# Portfolio has a dense objective with n^2 / 2 terms; QAP has n^2 variables and about 0.3 n^4 terms.
# LABS has about N^3 / 12 terms of degree 4: 21k at N = 64 and 1.4M at N = 256.
_SCALE = {
    "knapsack": {"small": 1_000, "large": 10_000},
    "set_cover": {"small": 1_000, "large": 10_000},
    "graph_coloring": {"small": 250, "large": 2_500},
    "portfolio": {"small": 100, "large": 1_000},
    "qap": {"small": 10, "large": 20},
    "labs": {"small": 64, "large": 256},
    "sat3": {"small": 1_000, "large": 10_000},
}
_QAP_FLOW_DENSITY = 0.3
_SAT3_CLAUSES_PER_VARIABLE = 4


def require(path: str) -> Any:  # noqa: ANN401
    """Return the object at a dotted path, such as ``luna_model.Model.substitute_many``.

    Raises
    ------
    NotImplementedError
        If the installed release has no such module or attribute.
    """
    parts = path.split(".")
    for i in range(len(parts), 0, -1):
        try:
            obj = importlib.import_module(".".join(parts[:i]))
        except ImportError:
            continue
        try:
            for name in parts[i:]:
                obj = getattr(obj, name)
        except AttributeError:
            break
        return obj
    msg = f"{path} is not in luna_model {lm.__version__}"
    raise NotImplementedError(msg)


def needs(*paths: str, skip: list[str] | None = None) -> Callable[..., None]:
    """Make a per-benchmark asv ``setup`` that skips the benchmark when an API is missing.

    Use it as ``time_x.setup = needs("luna_model.Expression.filter")``. asv runs it after the
    class ``setup``, so one missing method skips only its own benchmark. ``skip`` lists parameter
    values, e.g., ``HIGHER_ORDER``, for which the benchmark does not apply.
    """

    def setup(*params: object) -> None:
        for param in params:
            if isinstance(param, str) and param in (skip or []):
                msg = f"the benchmark does not apply to {param}"
                raise NotImplementedError(msg)
        for path in paths:
            require(path)

    return setup


def model_cache() -> dict[tuple[str, str], bytes]:
    """Build every fixture model once per release, as serialized bytes.

    Classes use it as ``setup_cache = staticmethod(model_cache)``. asv keys the cache by this
    function's module and line, so all suites share one build. ``setup`` then calls
    ``Model.deserialize``, which gives each sample a fresh model in milliseconds.
    """
    return {(name, size): build(name, size).serialize() for name in ALL_MODELS for size in SIZES}


model_cache.timeout = 120  # type: ignore[attr-defined]


def make_pass(name: str, *args: object) -> Any:  # noqa: ANN401
    """Create pass ``name`` from ``luna_model.transformation.passes``."""
    return require(f"luna_model.transformation.passes.{name}")(*args)


def run_passes(model: lm.Model, passes: list[Any]) -> lm.Model:
    """Run ``passes`` on ``model`` and return the transformed model."""
    return require("luna_model.transformation.PassManager")(passes).run(model).model


def canonical_passes() -> list[Any]:
    """Turn all constraints into equality constraints."""
    return [make_pass(n) for n in ("GeToLeConstraintsPass", "MinValueForConstraintAnalysis", "LeToEqConstraintsPass")]


def unconstrained_binary_passes(model: lm.Model) -> list[Any]:
    """Turn a fixture model into an unconstrained binary minimization, the input for QUBO."""
    passes = [] if model.sense == lm.Sense.MIN else [make_pass("ChangeSensePass", lm.Sense.MIN)]
    passes += canonical_passes()
    passes += [
        make_pass(n) for n in ("IntegerToBinaryPass", "MaxBiasAnalysis", "EqualityConstraintsToQuadraticPenaltyPass")
    ]
    return passes


def skip_dense_penalty(model: str, size: str) -> None:
    """Skip the one fixture whose equality penalty squares a constraint over all variables."""
    if (model, size) == ("knapsack", "large"):
        msg = "knapsack/large: the penalty squares one constraint over about 20k binaries (about 2e8 terms)"
        raise NotImplementedError(msg)


def build(name: str, size: str) -> lm.Model:
    """Build fixture model ``name`` at ``size`` from a fixed seed."""
    return _GENERATORS[name](_SCALE[name][size], np.random.default_rng(0))


def _knapsack(n: int, rng: np.random.Generator) -> lm.Model:
    """Integer variables in [0, 3], one dense <= constraint, maximize."""
    model = lm.Model(name="knapsack", sense=lm.Sense.MAX)
    x = [model.add_variable(f"x{i}", vtype=lm.Vtype.INTEGER, lower=0, upper=3) for i in range(n)]
    weight = rng.integers(1, 100, n).tolist()
    value = rng.integers(1, 100, n).tolist()
    model.set_objective(lm.quicksum(value[i] * x[i] for i in range(n)), lm.Sense.MAX)
    model.add_constraint(lm.quicksum(weight[i] * x[i] for i in range(n)) <= sum(weight) // 4)
    return model


def _set_cover(n: int, rng: np.random.Generator) -> lm.Model:
    """Binary variables, n / 2 sparse >= constraints with 4 terms each."""
    model = lm.Model(name="set_cover")
    x = [model.add_variable(f"x{i}") for i in range(n)]
    cost = rng.integers(1, 10, n).tolist()
    model.set_objective(lm.quicksum(cost[i] * x[i] for i in range(n)))
    for _ in range(n // 2):
        covering = rng.choice(n, size=4, replace=False).tolist()
        model.add_constraint(lm.quicksum(x[i] for i in covering) >= 1)
    return model


def _graph_coloring(n_nodes: int, rng: np.random.Generator) -> lm.Model:
    """4 colors per node: one-hot == constraints plus a <= constraint per edge and color."""
    colors = 4
    model = lm.Model(name="graph_coloring")
    x = [[model.add_variable(f"x{v}_{c}") for c in range(colors)] for v in range(n_nodes)]
    model.set_objective(lm.quicksum(c * x[v][c] for v in range(n_nodes) for c in range(colors)))
    for v in range(n_nodes):
        model.add_constraint(lm.quicksum(x[v]) == 1)
    edges = {tuple(sorted(e)) for e in rng.integers(0, n_nodes, (2 * n_nodes, 2)).tolist() if e[0] != e[1]}
    for u, v in sorted(edges):
        for c in range(colors):
            model.add_constraint(x[u][c] + x[v][c] <= 1)
    return model


def _portfolio(n: int, rng: np.random.Generator) -> lm.Model:
    """Binary variables, dense quadratic risk objective, one budget == constraint."""
    model = lm.Model(name="portfolio")
    x = [model.add_variable(f"x{i}") for i in range(n)]
    factors = rng.normal(size=(n, 8))
    cov = (factors @ factors.T / 8).tolist()
    ret = rng.normal(0.05, 0.02, n).tolist()
    risk = lm.quicksum((1 if i == j else 2) * cov[i][j] * x[i] * x[j] for i in range(n) for j in range(i, n))
    model.set_objective(risk - lm.quicksum(ret[i] * x[i] for i in range(n)))
    model.add_constraint(lm.quicksum(x) == n // 10)
    return model


def _qap(n: int, rng: np.random.Generator) -> lm.Model:
    """Quadratic assignment: n^2 binary variables, one-hot rows and columns."""
    model = lm.Model(name="qap")
    x = [[model.add_variable(f"x{i}_{j}") for j in range(n)] for i in range(n)]
    flow = rng.integers(0, 10, (n, n)) * (rng.random((n, n)) < _QAP_FLOW_DENSITY)
    dist = rng.integers(1, 10, (n, n))
    pairs = [(i, k, int(flow[i, k])) for i in range(n) for k in range(n) if i != k and flow[i, k]]
    model.set_objective(
        lm.quicksum(
            f * int(dist[j, l]) * x[i][j] * x[k][l]
            for i, k, f in pairs
            for j in range(n)
            for l in range(n)  # noqa: E741
            if j != l
        )
    )
    for i in range(n):
        model.add_constraint(lm.quicksum(x[i]) == 1)
        model.add_constraint(lm.quicksum(x[k][i] for k in range(n)) == 1)
    return model


def labs(n: int) -> lm.Model:
    """Low autocorrelation binary sequences: minimize ``sum_k C_k^2``, ``C_k = sum_i s_i s_{i+k}``.

    The variables are spins. Each square ``C_k^2`` gives terms of degree 4.
    """
    model = lm.Model(name="labs")
    s = [model.add_variable(f"s{i}", vtype=lm.Vtype.SPIN) for i in range(n)]
    c = [lm.quicksum(s[i] * s[i + k] for i in range(n - k)) for k in range(1, n)]
    model.set_objective(lm.quicksum(ck * ck for ck in c))
    return model


def _sat3(n: int, rng: np.random.Generator) -> lm.Model:
    """Random 3-SAT as a cubic binary model: count the clauses that the assignment violates.

    A clause is violated when all its 3 literals are false. That is the product of 3 linear factors.
    """
    model = lm.Model(name="sat3")
    x = [model.add_variable(f"x{i}") for i in range(n)]
    violated = []
    for _ in range(_SAT3_CLAUSES_PER_VARIABLE * n):
        literals = rng.choice(n, size=3, replace=False).tolist()
        negated = rng.integers(0, 2, size=3).tolist()
        a, b, c = (x[i] if neg else 1 - x[i] for i, neg in zip(literals, negated, strict=True))
        violated.append(a * b * c)
    model.set_objective(lm.quicksum(violated))
    return model


_GENERATORS: dict[str, Callable[[int, np.random.Generator], lm.Model]] = {
    "knapsack": _knapsack,
    "set_cover": _set_cover,
    "graph_coloring": _graph_coloring,
    "portfolio": _portfolio,
    "qap": _qap,
    "labs": lambda n, _rng: labs(n),
    "sat3": _sat3,
}
