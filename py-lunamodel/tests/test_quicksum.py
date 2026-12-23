import numpy as np
import pytest

from luna_model import Environment, Expression, Model, Variable, Vtype, quicksum
from luna_model.errors import DifferentEnvsError, StartCannotBeInferredError, VariableNotExistingError

N: int = 20


@pytest.fixture()
def variables() -> list[Variable]:
    with Environment():
        return [Variable(f"v0{i}") for i in range(N)]


def make_expression(variables: list[Variable]) -> Expression:
    env = variables[0].environment
    with env:
        expr = Expression()
        for var in variables:
            expr += var
    return expr


def truth(variables: list[Variable]) -> Expression:
    return make_expression(variables)


def truth_expr(variables: list[Variable]) -> Expression:
    base = Expression(variables[0].environment)
    for _ in range(N):
        base += make_expression(variables)
    return base


def test_quicksum(variables: list[Variable]):
    t: Expression = truth(variables)
    with t.environment:
        expr = quicksum(variables)
    assert isinstance(expr, Expression)
    assert expr.is_equal(t)


def test_quicksum_iterable_exprs(variables: list[Variable]):
    te: Expression = truth_expr(variables)
    expr = quicksum(make_expression(variables) for _ in range(N))
    assert isinstance(expr, Expression)
    assert expr.is_equal(te)


def test_quicksum_iterable_nums():
    with pytest.raises(StartCannotBeInferredError):
        _ = quicksum(i for i in range(N))


# TODO: why should this raise an error?
# def test_quicksum_iterable_start_variable():
#     with pytest.raises(TypeError):
#         _ = quicksum((i for i in range(N)), start=Variable("x", env=Environment()))  # type: ignore


M: int = 200


def shuffled_terms() -> tuple[Environment, list]:
    """Return variables, numbers, and expressions, with repeats and in random order."""
    rng = np.random.default_rng(7)
    env = Environment()
    with env:
        x = [Variable(f"x{i}", vtype=Vtype.REAL) for i in range(M)]
    terms = [x[i] for i in rng.permutation(M)]
    terms += [0.1 * x[i] + 0.3 for i in rng.integers(M, size=M)]
    terms += [x[i] * x[j] for i, j in rng.integers(M, size=(M, 2))]
    terms += [x[i] * x[j] * x[0] for i, j in rng.integers(M, size=(20, 2))]
    terms += [quicksum(0.1 * v for v in x), 0.7]
    return env, [terms[i] for i in rng.permutation(len(terms))]


def loop(start: Expression, terms: list) -> Expression:
    for t in terms:
        start += t
    return start


@pytest.mark.parametrize("step", [1, -1])
def test_quicksum_variables_in_any_order(step: int):
    env = Environment()
    with env:
        x = [Variable(f"x{i}") for i in range(M)]
    assert quicksum(x[::step]).is_equal(loop(Expression(env), x))


def test_quicksum_shuffled_terms():
    env, terms = shuffled_terms()
    assert quicksum(terms).is_equal(loop(Expression(env), terms))


# Few items are added to `start` directly, and many are sorted first.
@pytest.mark.parametrize("n", [10, 2 * M])
def test_quicksum_start_is_updated_in_place(n: int):
    _, terms = shuffled_terms()
    terms = terms[:n]
    x = next(t for t in terms if isinstance(t, Variable))
    start, want = 0.1 * x + 2, loop(0.1 * x + 2, terms)
    got = quicksum(terms, start=start)
    assert got.is_equal(want)
    assert start.is_equal(want)
    got += 1
    assert start.is_equal(got)


@pytest.mark.parametrize("n", [10, 2 * M])
@pytest.mark.parametrize("failing", ["foreign", "removed", "unsupported", "raises"])
def test_quicksum_error_keeps_the_items_before_it(n: int, failing: str):
    env, terms = shuffled_terms()
    foreign = Model().add_variable("y")
    model = Model(env=env)
    gone = model.add_variable("gone")
    x = next(t for t in terms if isinstance(t, Variable))
    model.substitute(gone, x)

    def items():  # noqa: ANN202
        yield from terms[:n]
        if failing == "raises":
            raise KeyError(failing)
        yield {"foreign": 2 * foreign, "unsupported": "a", "removed": gone}[failing]

    start, want = 1 * x, loop(1 * x, terms[:n])
    error = {"foreign": DifferentEnvsError, "unsupported": TypeError, "removed": VariableNotExistingError}
    with pytest.raises(error.get(failing, KeyError)):
        quicksum(items(), start=start)
    assert start.is_equal(want)


def test_quicksum_start_can_be_an_objective():
    model = Model()
    x = model.add_variables("x", M)
    model.objective = 2 * x[0]
    quicksum(list(x)[::-1], start=model.objective)
    assert model.objective.is_equal(loop(2 * x[0], list(x)))
