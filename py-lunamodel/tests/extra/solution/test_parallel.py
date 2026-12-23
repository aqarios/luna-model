import os
import signal
import time

import numpy as np
import pytest

from luna_model import Environment, Model, Solution, quicksum
from luna_model.errors import ComputationError


def env_and_rows(n_vars: int = 20, n_rows: int = 20_000) -> tuple[Environment, np.ndarray]:
    """Return an environment and rows with many copies: more values than the threshold for threads."""
    model = Model()
    for i in range(n_vars):
        model.add_variable(f"x{i}")
    rng = np.random.default_rng(0)
    pool = rng.integers(0, 2, size=(50, n_vars)).astype(np.float64)
    return model.environment, pool[rng.integers(0, len(pool), size=n_rows)]


def aggregated(env: Environment, rows: np.ndarray) -> tuple[list, list]:
    sol = Solution.from_arrays(rows, env=env)
    return sol.samples.tolist(), sol.counts.tolist()


def test_aggregate_threads_match_numpy(monkeypatch: pytest.MonkeyPatch) -> None:
    env, rows = env_and_rows()
    _, first, inverse = np.unique(rows, axis=0, return_index=True, return_inverse=True)
    order = np.argsort(first)
    want = (rows[first[order]].tolist(), np.bincount(inverse.ravel())[order].tolist())

    for threads in [None, "0", "1", "2", "3"]:
        if threads is None:
            monkeypatch.delenv("LM_THREADS", raising=False)
        else:
            monkeypatch.setenv("LM_THREADS", threads)
        assert aggregated(env, rows) == want


def test_invalid_threads_env_raises(monkeypatch: pytest.MonkeyPatch) -> None:
    model = Model()
    model.add_variable("x")
    monkeypatch.setenv("LM_THREADS", "many")
    with pytest.raises(ComputationError, match="LM_THREADS"):
        Solution([{"x": 0}, {"x": 1}, {"x": 0}], env=model.environment)


def evaluation_input(n_rows: int) -> tuple[Model, Solution]:
    """Return a model with 20 variables, all pairs and one constraint, and random rows for it."""
    rng = np.random.default_rng(1)
    model = Model()
    x = [model.add_variable(f"x{i}") for i in range(20)]
    bias = rng.uniform(-1, 1, size=(20, 20))
    model.objective = quicksum(bias[i, j] * x[i] * x[j] for i in range(20) for j in range(i))
    model.add_constraint(quicksum(x) <= 10)
    rows = rng.integers(0, 2, size=(n_rows, 20)).astype(np.float64)
    return model, Solution.from_arrays(rows, env=model.environment)


def test_evaluate_threads_give_equal_results(monkeypatch: pytest.MonkeyPatch) -> None:
    # 210 terms times 10,000 rows: more work than the threshold for threads.
    model, sol = evaluation_input(10_000)
    results = []
    for threads in ["1", "3"]:
        monkeypatch.setenv("LM_THREADS", threads)
        results.append(model.evaluate(sol))
    one, three = results
    assert len(one.samples) > 1_000_000 // 210
    assert np.array_equal(one.obj_values, three.obj_values)
    assert [r.feasible for r in one.results] == [r.feasible for r in three.results]


def test_evaluate_invalid_threads_env_raises(monkeypatch: pytest.MonkeyPatch) -> None:
    model, sol = evaluation_input(2)
    monkeypatch.setenv("LM_THREADS", "many")
    with pytest.raises(ComputationError, match="LM_THREADS"):
        model.evaluate(sol)


@pytest.mark.skipif(not hasattr(os, "fork"), reason="needs os.fork")
@pytest.mark.filterwarnings("ignore:This process .* is multi-threaded, use of fork:DeprecationWarning")
def test_aggregate_threads_in_forked_child(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("LM_THREADS", "2")
    env, rows = env_and_rows()
    # The child inherits the thread pool of the parent, but not its threads.
    want = aggregated(env, rows)

    pid = os.fork()
    if pid == 0:
        try:
            ok = aggregated(env, rows) == want
        except BaseException:
            ok = False
        os._exit(0 if ok else 1)

    deadline = time.monotonic() + 30
    while time.monotonic() < deadline:
        done, status = os.waitpid(pid, os.WNOHANG)
        if done:
            assert os.waitstatus_to_exitcode(status) == 0
            return
        time.sleep(0.05)
    os.kill(pid, signal.SIGKILL)
    os.waitpid(pid, 0)
    pytest.fail("aggregate in the forked child did not finish within 30 s")
