import pytest
from luna_model import Model, Sense, Solution, Vtype
from luna_model.errors import SampleColCreationError, UnsupportedOperationError


@pytest.fixture
def model() -> Model:
    model = Model()
    x = model.add_variable("x")
    y = model.add_variable("y")
    model.objective = x + 2 * y
    model.add_constraint(x + y <= 1, "c")
    return model


def make(model: Model, rows: list[dict[str, int]], **kwargs) -> Solution:
    return Solution(rows, env=model.environment, **kwargs)


def test_append_equals_from_many(model: Model):
    a = model.evaluate(make(model, [{"x": 0, "y": 0}, {"x": 1, "y": 1}], counts=[2, 1]))
    b = model.evaluate(make(model, [{"y": 1, "x": 1}, {"y": 1, "x": 0}], counts=[4, 3]))
    expected = Solution.from_many([a, b])
    assert a.append(b) is None
    assert a == expected
    assert a.counts.tolist() == [2, 5, 3]
    assert a.obj_values.tolist() == [0, 3, 2]
    assert [r.feasible for r in a.results] == [True, False, True]
    assert b.counts.tolist() == [4, 3]


def test_append_itself_doubles_the_counts(model: Model):
    a = make(model, [{"x": 0, "y": 0}, {"x": 1, "y": 1}], counts=[2, 1])
    a.append(a)
    assert a.counts.tolist() == [4, 2]


@pytest.mark.parametrize("evaluated_first", [True, False])
@pytest.mark.parametrize("row", [{"x": 0, "y": 1}, {"x": 1, "y": 1}])
def test_evaluated_and_unevaluated(model: Model, evaluated_first: bool, row: dict[str, int]):
    parts = [model.evaluate(make(model, [{"x": 0, "y": 0}, {"x": 1, "y": 1}])), make(model, [row])]
    if not evaluated_first:
        parts.reverse()
    merged = Solution.from_many(parts)
    parts[0].append(parts[1])
    for solution in (merged, parts[0]):
        assert solution.obj_values is None
        for result in solution.results:
            assert not result.constraints
            assert result.feasible is None
        assert solution.counts.sum() == 3
        assert all(r.feasible is not None for r in model.evaluate(solution).results)


def test_a_failed_append_changes_nothing(model: Model):
    a = make(model, [{"x": 0, "y": 0}])
    before = Solution.from_many([a])
    other = Model()
    other.add_variable("x")
    other.add_variable("y", vtype=Vtype.INTEGER)
    with pytest.raises(SampleColCreationError):
        a.append(make(other, [{"x": 1, "y": 5}]))
    with pytest.raises(UnsupportedOperationError):
        a.append(make(model, [{"x": 1, "y": 1}], sense=Sense.MAX))
    third = Model()
    third.add_variable("x")
    with pytest.raises(UnsupportedOperationError):
        a.append(make(third, [{"x": 1}]))
    assert a == before
    assert a.counts.tolist() == [1]
