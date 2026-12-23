from luna_model import Model, Solution


def test_evaluate_inverted_binary() -> None:
    model = Model()
    x = model.add_variable("x")
    y = model.add_variable("y")
    model.objective = 1.0 * (~x) + 2.0 * y * (~x)
    model.add_constraint((~x) + y <= 1, "c")
    sol = Solution([{"x": 1, "y": 1}, {"x": 0, "y": 1}, {"x": 0, "y": 0}], env=model.environment)

    res = model.evaluate(sol)

    assert list(res.obj_values) == [0, 3, 1]
    assert list(res.obj_values) == list(model.objective.evaluate(sol))
    assert [r.feasible for r in res.results] == [True, False, True]
    assert [model.evaluate_sample(r.sample).obj_value for r in res.results] == [0, 3, 1]
