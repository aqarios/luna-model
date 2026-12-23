from collections.abc import Iterable

import numpy as np
import pytest

from luna_model import Environment, Expression, Model, Variable, Vtype, matrix
from luna_model.errors import DifferentEnvsError, VariableNotExistingError
from luna_model.matrix import NDLmArray

RNG = np.random.default_rng(0)
needs_vecdot = pytest.mark.skipif(not hasattr(np, "vecdot"), reason="np.vecdot needs numpy>=2.0")
needs_matvec = pytest.mark.skipif(not hasattr(np, "matvec"), reason="np.matvec and np.vecmat need numpy>=2.2")


@pytest.fixture()
def model() -> Model:
    return Model()


def loop_sum(env: Environment, terms: Iterable) -> Expression:
    acc = Expression(env)
    for term in terms:
        acc += term
    return acc


def loop_prod(env: Environment, factors: Iterable) -> Expression:
    acc = Expression.const(1.0, env)
    for factor in factors:
        acc *= factor
    return acc


def loop_matmul(env: Environment, a: np.ndarray, b: np.ndarray) -> list[list[Expression]]:
    return [
        [loop_sum(env, (a[i, k] * b[k, j] for k in range(a.shape[1]))) for j in range(b.shape[1])]
        for i in range(a.shape[0])
    ]


def assert_same(got, want) -> None:
    got_arr = np.asarray(got, dtype=object)
    want_arr = np.asarray(want, dtype=object)
    assert got_arr.shape == want_arr.shape
    for g, w in zip(got_arr.flat, want_arr.flat, strict=True):
        assert isinstance(g, Expression)
        assert g.is_equal(w)


def test_matrix_at_vector(model: Model):
    x = model.add_variables("x", 4)
    A = RNG.random((3, 4))
    got = A @ x
    assert isinstance(got, NDLmArray)
    assert_same(got, [loop_sum(model.environment, (A[i, j] * x[j] for j in range(4))) for i in range(3)])


@pytest.mark.parametrize("order", [np.arange(50)[::-1], np.random.default_rng(1).permutation(50)])
def test_variables_in_any_order(model: Model, order: np.ndarray):
    env = model.environment
    x = model.add_variables("x", 50)
    A = RNG.random((3, 50))
    E = NDLmArray(np.array([x[i] * x[(i + 1) % 50] + x[i] for i in range(50)], dtype=object))
    assert_same(A @ x[order], [loop_sum(env, (A[i, k] * x[order][k] for k in range(50))) for i in range(3)])
    assert np.sum(x[order]).is_equal(loop_sum(env, x))
    assert np.sum(E[order]).is_equal(loop_sum(env, E))
    # Both operands hold the same expression objects.
    assert (E[order] @ E[order]).is_equal(loop_sum(env, (e * e for e in E)))


def test_vector_at_matrix(model: Model):
    x = model.add_variables("x", 4)
    B = RNG.random((4, 2))
    got = x @ B
    assert isinstance(got, NDLmArray)
    assert_same(got, [loop_sum(model.environment, (x[i] * B[i, j] for i in range(4))) for j in range(2)])


def test_vector_at_vector_is_expression(model: Model):
    x = model.add_variables("x", 4)
    c = RNG.random(4)
    got = c @ x
    assert isinstance(got, Expression)
    assert got.is_equal(loop_sum(model.environment, (c[i] * x[i] for i in range(4))))


def test_stacked_broadcast(model: Model):
    Y = model.add_variables("y", (5, 4, 2))
    A = RNG.random((2, 1, 3, 4))
    got = A @ Y
    assert isinstance(got, NDLmArray)
    assert got.shape == (2, 5, 3, 2)
    for p in range(2):
        for q in range(5):
            assert_same(got[p, q], loop_matmul(model.environment, A[p, 0], Y[q]))


def test_variable_times_variable(model: Model):
    X = model.add_variables("x", (2, 3), vtype=Vtype.REAL)
    Y = model.add_variables("y", (3, 2), vtype=Vtype.REAL)
    got = X @ Y
    assert all(e.has_quadratic() for e in got.flat)
    assert_same(got, loop_matmul(model.environment, X, Y))


def test_inner_shape_mismatch_raises(model: Model):
    x = model.add_variables("x", 4)
    with pytest.raises(ValueError, match="mismatch"):
        _ = np.ones((3, 1)) @ x.reshape(2, 2)


def test_other_active_environment(model: Model):
    x = model.add_variables("x", 4)
    A = RNG.random((3, 4))
    with Environment():
        got = A @ x
    assert_same(got, [loop_sum(model.environment, (A[i, j] * x[j] for j in range(4))) for i in range(3)])


def test_np_dot_2d(model: Model):
    X = model.add_variables("x", (4, 2))
    A = RNG.random((3, 4))
    got = np.dot(A, X)
    assert isinstance(got, NDLmArray)
    assert_same(got, loop_matmul(model.environment, A, X))


def test_np_dot_1d_is_expression(model: Model):
    x = model.add_variables("x", 4)
    c = RNG.random(4)
    got = np.dot(x, c)
    assert isinstance(got, Expression)
    assert got.is_equal(loop_sum(model.environment, (x[i] * c[i] for i in range(4))))


@pytest.mark.parametrize(
    ("axis", "index"),
    [(None, lambda T: T.flat), (0, lambda T: [T[:, j] for j in range(4)]), (1, lambda T: list(T))],
)
def test_np_sum(model: Model, axis, index):
    T = RNG.random((3, 4)) * model.add_variables("x", (3, 4))
    got = np.sum(T, axis=axis)
    want = (
        loop_sum(model.environment, T.flat)
        if axis is None
        else [loop_sum(model.environment, terms) for terms in index(T)]
    )
    if axis is None:
        assert isinstance(got, Expression)
    else:
        assert isinstance(got, NDLmArray)
    assert_same(got, want)
    assert_same(T.sum(axis=axis), want)


def test_matmul_and_sum_do_not_chain_add(model: Model, monkeypatch: pytest.MonkeyPatch):
    calls = []
    for cls in (Expression, Variable):
        orig = cls.__add__
        monkeypatch.setattr(cls, "__add__", lambda s, o, orig=orig: calls.append(1) or orig(s, o))
    x = model.add_variables("x", 4)
    A = RNG.random((3, 4))
    _ = A @ x
    _ = np.sum(A * x)
    assert calls == []


@needs_matvec
def test_matvec_vecmat(model: Model):
    env = model.environment
    x = model.add_variables("x", 4)
    A = RNG.random((3, 4))
    B = RNG.random((4, 2))
    assert_same(np.matvec(A, x), [loop_sum(env, (A[i, j] * x[j] for j in range(4))) for i in range(3)])
    assert_same(np.vecmat(x, B), [loop_sum(env, (x[i] * B[i, j] for i in range(4))) for j in range(2)])


@needs_vecdot
def test_vecdot(model: Model):
    env = model.environment
    X = model.add_variables("x", (3, 4))
    c = RNG.random(4)
    assert_same(np.vecdot(X, c), [loop_sum(env, (X[i, j] * c[j] for j in range(4))) for i in range(3)])
    got = np.vecdot(X[0], c)
    assert isinstance(got, Expression)
    assert got.is_equal(loop_sum(env, (X[0, j] * c[j] for j in range(4))))


@needs_vecdot
def test_vecdot_on_plain_object_array(model: Model):
    x = np.asarray(model.add_variables("x", 4))
    c = RNG.random(4)
    assert type(x) is np.ndarray
    assert np.vecdot(x, c).is_equal(loop_sum(model.environment, (x[i] * c[i] for i in range(4))))


def test_variable_conjugate(model: Model):
    x = model.add_variable("x")
    assert x.conjugate() is x


def test_expression_conjugate_is_a_copy(model: Model):
    x, y = model.add_variable("x"), model.add_variable("y")
    expr = 2 * x + 3 * y - 1
    conj = expr.conjugate()
    assert conj is not expr
    assert conj.is_equal(expr)
    conj += x
    assert expr.is_equal(2 * x + 3 * y - 1)


def test_matmul_out_falls_back(model: Model):
    x = model.add_variables("x", 4)
    A = RNG.random((3, 4))
    out = np.empty(3, dtype=object)
    got = np.matmul(A, x, out=out)
    assert_same(out, [loop_sum(model.environment, (A[i, j] * x[j] for j in range(4))) for i in range(3)])
    assert_same(got, out)


def test_sum_keepdims_falls_back(model: Model):
    T = RNG.random((3, 4)) * model.add_variables("x", (3, 4))
    got = np.sum(T, keepdims=True)
    assert got.shape == (1, 1)
    assert_same(got[0, 0], loop_sum(model.environment, T.flat))


def test_numeric_ndlmarray_stays_numeric():
    got = NDLmArray(np.ones((2, 3))) @ np.ones(3)
    assert got.dtype == np.float64
    np.testing.assert_array_equal(got, [3.0, 3.0])


def test_single_term_falls_back(model: Model):
    x = model.add_variables("x", 1)
    assert np.sum(x) is x[0]


def count_kernel_calls(monkeypatch: pytest.MonkeyPatch) -> list[int]:
    calls: list[int] = []
    orig = matrix._sum_of_products
    monkeypatch.setattr(matrix, "_sum_of_products", lambda *a, **k: calls.append(1) or orig(*a, **k))
    return calls


def test_ops_do_not_chain(model: Model, monkeypatch: pytest.MonkeyPatch):
    calls = []
    for cls in (Expression, Variable):
        for name in ("__add__", "__radd__", "__mul__", "__rmul__"):
            orig = getattr(cls, name)
            monkeypatch.setattr(cls, name, lambda s, o, orig=orig, name=name: calls.append(name) or orig(s, o))
    x = model.add_variables("x", 4, vtype=Vtype.REAL)
    X = model.add_variables("y", (3, 4), vtype=Vtype.REAL)
    A = RNG.random((3, 4))
    Q = RNG.random((4, 4))
    _ = np.einsum("ij,j->i", A, x)
    _ = np.einsum("i,ij,j->", x, Q, x)
    _ = np.einsum("ij,jk,k->i", A, Q, x, optimize=True)
    _ = np.prod(x)
    _ = X.prod(axis=1)
    _ = X.dot(x)
    assert calls == []


def test_ndarray_dot_method(model: Model):
    X = model.add_variables("x", (3, 4))
    c = RNG.random(4)
    got = X.dot(c)
    assert isinstance(got, NDLmArray)
    assert_same(got, [loop_sum(model.environment, (X[i, j] * c[j] for j in range(4))) for i in range(3)])


def test_integer_operand(model: Model):
    x = model.add_variables("x", 4)
    A = np.arange(1, 13).reshape(3, 4)
    assert_same(A @ x, [loop_sum(model.environment, (A[i, j] * x[j] for j in range(4))) for i in range(3)])


def test_einsum_matrix_vector(model: Model):
    x = model.add_variables("x", 4)
    A = RNG.random((3, 4))
    want = [loop_sum(model.environment, (A[i, j] * x[j] for j in range(4))) for i in range(3)]
    got = np.einsum("ij,j->i", A, x)
    assert isinstance(got, NDLmArray)
    assert_same(got, want)
    assert_same(np.einsum("ij,j", A, x), want)


@pytest.mark.parametrize("vtype", [Vtype.REAL, Vtype.BINARY])
def test_einsum_quadratic_form(model: Model, vtype: Vtype):
    x = model.add_variables("x", 4, vtype=vtype)
    Q = RNG.random((4, 4))
    got = np.einsum("i,ij,j->", x, Q, x)
    assert isinstance(got, Expression)
    assert got.is_equal(loop_sum(model.environment, (Q[i, j] * x[i] * x[j] for i in range(4) for j in range(4))))


def test_einsum_chain_optimize(model: Model, monkeypatch: pytest.MonkeyPatch):
    X = model.add_variables("x", (3, 4))
    # Whole numbers keep each order of summation exact.
    A = RNG.integers(1, 5, (2, 3)).astype(float)
    C = RNG.integers(1, 5, (4, 5)).astype(float)
    env = model.environment
    want = [
        [loop_sum(env, (A[i, j] * X[j, k] * C[k, m] for j in range(3) for k in range(4))) for m in range(5)]
        for i in range(2)
    ]
    calls = count_kernel_calls(monkeypatch)
    assert_same(np.einsum("ij,jk,kl->il", A, X, C), want)
    assert len(calls) == 1
    calls.clear()
    assert_same(np.einsum("ij,jk,kl->il", A, X, C, optimize=True), want)
    path = np.einsum_path("ij,jk,kl->il", A, X, C, optimize=True)[0]
    assert len(calls) == len(path) - 1 == 2


def test_einsum_one_operand(model: Model):
    env = model.environment
    X = model.add_variables("x", (3, 4))
    assert_same(np.einsum("ij->i", X), [loop_sum(env, X[i]) for i in range(3)])
    Y = model.add_variables("y", (3, 3))
    trace = np.einsum("ii->", Y)
    assert isinstance(trace, Expression)
    assert trace.is_equal(loop_sum(env, (Y[i, i] for i in range(3))))
    # Without a sum, numpy returns a view of the variables.
    assert np.einsum("ij->ji", X)[1, 2] is X[2, 1]


def test_einsum_ellipsis(model: Model):
    X = model.add_variables("x", (2, 3, 4))
    c = RNG.random(4)
    got = np.einsum("...j,j->...", X, c)
    assert got.shape == (2, 3)
    for p in range(2):
        assert_same(got[p], [loop_sum(model.environment, (X[p, i, j] * c[j] for j in range(4))) for i in range(3)])


def test_einsum_falls_back(model: Model):
    x = model.add_variables("x", 4)
    A = RNG.random((3, 4))
    out = np.empty(3, dtype=object)
    np.einsum("ij,j->i", A, x, out=out)
    assert_same(out, [loop_sum(model.environment, (A[i, j] * x[j] for j in range(4))) for i in range(3)])
    np.testing.assert_allclose(np.einsum("ij,j->i", NDLmArray(A), np.ones(4)), A.sum(axis=1))


def test_np_prod(model: Model):
    env = model.environment
    X = model.add_variables("x", (3, 4), vtype=Vtype.REAL)
    T = RNG.random((3, 4)) * X
    got = np.prod(X)
    assert isinstance(got, Expression)
    assert got.is_equal(loop_prod(env, X.flat))
    assert_same(np.prod(X, axis=1), [loop_prod(env, X[i]) for i in range(3)])
    assert_same(X.prod(axis=0), [loop_prod(env, X[:, j]) for j in range(4)])
    assert_same(np.prod(T, axis=1), [loop_prod(env, T[i]) for i in range(3)])
    assert np.prod(X[0, :1]) is X[0, 0]


@pytest.mark.parametrize("vtype", [Vtype.BINARY, Vtype.SPIN, Vtype.INTEGER, Vtype.REAL])
def test_repeated_variables_match_python_ops(model: Model, vtype: Vtype):
    env = model.environment
    x = model.add_variables("x", 3, vtype=vtype)
    assert (x @ x).is_equal(loop_sum(env, (v * v for v in x)))
    assert np.einsum("i,i,i->", x, x, x).is_equal(loop_sum(env, (v * v * v for v in x)))
    assert np.prod(NDLmArray(np.array([x[0], x[1], x[0]]))).is_equal(x[0] * x[1] * x[0])


def test_repeated_inverted_binaries_match_python_ops(model: Model):
    b = model.add_variables("b", 2, vtype=Vtype.BINARY)
    nb = NDLmArray(np.array([~b[0], ~b[1]]))
    assert (nb @ nb).is_equal(loop_sum(model.environment, (v * v for v in nb)))
    assert (b @ nb).is_equal(Expression(model.environment))
    assert np.prod(NDLmArray(np.array([nb[0], b[1], nb[0]]))).is_equal(nb[0] * nb[0] * b[1])


def test_other_active_environment_einsum_prod(model: Model):
    env = model.environment
    x = model.add_variables("x", 4, vtype=Vtype.REAL)
    Q = RNG.random((4, 4))
    with Environment():
        quad = np.einsum("i,ij,j->", x, Q, x)
        prod = np.prod(x)
    assert quad.is_equal(loop_sum(env, (Q[i, j] * x[i] * x[j] for i in range(4) for j in range(4))))
    assert prod.is_equal(loop_prod(env, x))


def test_removed_variable_raises(model: Model):
    x = model.add_variables("x", 3)
    model.substitute(x[0], 1 - x[1])
    with pytest.raises(VariableNotExistingError):
        _ = np.ones((2, 3)) @ x
    with pytest.raises(VariableNotExistingError):
        _ = np.einsum("i,i,i->", x, x, x)
    with pytest.raises(VariableNotExistingError):
        _ = np.prod(x)


def test_mixed_environments_raise():
    y = Model().add_variables("y", 3)
    z = Model().add_variables("z", 3)
    with pytest.raises(DifferentEnvsError):
        _ = y @ z
    with pytest.raises(DifferentEnvsError):
        _ = np.einsum("i,ij,j->", y, np.ones((3, 3)), z)
    with pytest.raises(DifferentEnvsError):
        _ = np.prod(NDLmArray(np.array([y[0], z[0]])))


@pytest.mark.parametrize("optimize", [False, True, "optimal"])
@pytest.mark.parametrize(
    ("subscripts", "names"),
    [
        ("ij,j->i", "Ax"),
        ("ij, j -> i", "Ax"),
        ("ij,j", "Ax"),
        ("Ij,j->I", "Ax"),
        ("...j,j->...", "Sc"),
        ("...j,j", "Sc"),
        ("i...,i->...", "Xz"),
        ("ii->", "Y"),
        ("ii->i", "Y"),
        ("ij->j", "X"),
        ("i,j->ij", "zx"),
        ("ij,ij->", "AX"),
        ("ij,jk", "XB"),
        ("bij,jk->bik", "SB"),
        ("i,ij,j", "zAx"),
        ("ij,jk,kl->il", "XBD"),
        ("ij,jk,k->i", "ABy"),
    ],
)
def test_einsum_matches_numpy(model: Model, subscripts: str, names: str, optimize):
    # Whole numbers keep each order of summation exact.
    arrays = {
        "A": RNG.integers(1, 5, (3, 4)).astype(float),
        "B": RNG.integers(1, 5, (4, 5)).astype(float),
        "D": RNG.integers(1, 5, (5, 2)).astype(float),
        "c": RNG.integers(1, 5, 4).astype(float),
        "x": model.add_variables("x", 4, vtype=Vtype.REAL),
        "z": model.add_variables("z", 3, vtype=Vtype.REAL),
        "y": model.add_variables("y", 5, vtype=Vtype.REAL),
        "X": model.add_variables("X", (3, 4), vtype=Vtype.REAL),
        "Y": model.add_variables("Y", (4, 4), vtype=Vtype.REAL),
        "S": model.add_variables("S", (2, 3, 4), vtype=Vtype.REAL),
    }
    operands = [arrays[n] for n in names]
    got = np.einsum(subscripts, *operands, optimize=optimize)
    want = np.einsum(subscripts, *(np.asarray(op) for op in operands))
    got_arr, want_arr = np.asarray(got, dtype=object), np.asarray(want, dtype=object)
    assert got_arr.shape == want_arr.shape
    for g, w in zip(got_arr.flat, want_arr.flat, strict=True):
        if isinstance(w, Expression):
            assert g.is_equal(w)
        else:
            assert g is w


def test_einsum_step_of_numbers_stays_numeric(model: Model, monkeypatch: pytest.MonkeyPatch):
    y = model.add_variables("y", 5)
    A = RNG.integers(1, 5, (3, 4)).astype(float)
    B = RNG.integers(1, 5, (4, 5)).astype(float)
    calls = count_kernel_calls(monkeypatch)
    got = np.einsum("ij,jk,k->i", A, B, y, optimize=["einsum_path", (0, 1), (0, 1)])
    AB = A @ B
    assert_same(got, [loop_sum(model.environment, (AB[i, k] * y[k] for k in range(5))) for i in range(3)])
    assert len(calls) == 1
