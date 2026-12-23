import numpy as np
import pytest

from luna_model import Environment, Expression, Variable, Vtype, quickprod
from luna_model.errors import StartCannotBeInferredError

N: int = 6


@pytest.fixture()
def variables() -> list[Variable]:
    with Environment():
        return [Variable(f"v0{i}", vtype=Vtype.REAL) for i in range(N)]


def make_product(env: Environment, factors) -> Expression:
    expr = Expression.const(1.0, env)
    for factor in factors:
        expr *= factor
    return expr


def test_quickprod(variables: list[Variable]):
    env = variables[0].environment
    with env:
        expr = quickprod(variables)
    assert isinstance(expr, Expression)
    assert expr.is_equal(make_product(env, variables))


def test_quickprod_iterable_exprs(variables: list[Variable]):
    exprs = [2 * v + 1 for v in variables]
    expr = quickprod(e for e in exprs)
    assert isinstance(expr, Expression)
    assert expr.is_equal(make_product(variables[0].environment, exprs))


def test_quickprod_numbers_and_variables(variables: list[Variable]):
    a, b = variables[:2]
    assert quickprod([2.0, a, 3.0, b]).is_equal(6 * a * b)


def test_quickprod_array(variables: list[Variable]):
    arr = np.array(variables, dtype=object).reshape(2, 3)
    assert quickprod(arr).is_equal(make_product(variables[0].environment, variables))


def test_quickprod_start(variables: list[Variable]):
    a, *rest = variables
    expr = quickprod(rest, start=2 * a)
    assert expr.is_equal(make_product(a.environment, [2, a, *rest]))


def test_quickprod_empty_is_one():
    env = Environment()
    with env:
        expr = quickprod([])
    assert expr.is_equal(Expression.const(1.0, env))


def test_quickprod_iterable_nums():
    with pytest.raises(StartCannotBeInferredError):
        _ = quickprod(i for i in range(N))
