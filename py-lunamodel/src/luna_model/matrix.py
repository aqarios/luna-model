# Copyright 2026 Aqarios GmbH
#
# Licensed under the Apache License, Version 2.0 (the "License");
# you may not use this file except in compliance with the License.
# You may obtain a copy of the License at
#
#     http://www.apache.org/licenses/LICENSE-2.0
#
# Unless required by applicable law or agreed to in writing, software
# distributed under the License is distributed on an "AS IS" BASIS,
# WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
# See the License for the specific language governing permissions and
# limitations under the License.

from __future__ import annotations

import math
import string
from typing import TYPE_CHECKING, Any, Literal, Self

import numpy as np

from luna_model._lm import PyExpression, _sum_of_products
from luna_model._utils import wrap_expr
from luna_model.expression.expr import Expression
from luna_model.variable.var import Variable

if TYPE_CHECKING:
    from collections.abc import Callable, Iterable, Mapping

    from luna_model.environment.env import Environment

# np.vecdot needs numpy>=2.0, np.matvec and np.vecmat need numpy>=2.2.
_MATVEC = getattr(np, "matvec", None)
_VECMAT = getattr(np, "vecmat", None)
_PRODUCT_SUMS = {np.matmul, getattr(np, "vecdot", None), _MATVEC, _VECMAT} - {None}
_REDUCE_DEFAULTS = {"dtype": None, "keepdims": False, "where": True}
_WRAP = np.frompyfunc(Expression._from_pyexpr, 1, 1)


class NDLmArray(np.ndarray):
    """A n-dimensional array of variables."""

    def __new__(cls, input_array: np.ndarray) -> Self:
        """Create a new NDLmArray based on a ndarray."""
        return np.asarray(input_array).view(cls)

    def __array_ufunc__(  # noqa: PLR0911
        self,
        ufunc: np.ufunc,
        method: Literal["__call__", "reduce", "reduceat", "accumulate", "outer", "at"],
        *inputs: Any,
        **kwargs: Any,
    ) -> Any:  # noqa: ANN401
        """Call ufunc."""
        if method == "__call__":
            match ufunc:
                case np.less_equal:
                    return NDLmArray.__vectorized_le(*inputs, **kwargs)
                case np.greater_equal:
                    return NDLmArray.__vectorized_ge(*inputs, **kwargs)
                case np.equal:
                    return NDLmArray.__vectorized_eq(*inputs, **kwargs)
                case np.less | np.greater:
                    return NotImplemented
            if ufunc in _PRODUCT_SUMS and not kwargs and (res := _sum_products(ufunc, *inputs)) is not None:
                return res
        if (
            method == "reduce"
            and ufunc in {np.add, np.multiply}
            and (res := _reduce(ufunc, *inputs, **kwargs)) is not None
        ):
            return res
        raw_inputs = tuple(x.view(np.ndarray) if isinstance(x, NDLmArray) else x for x in inputs)
        out = super().__array_ufunc__(ufunc, method, *raw_inputs, **kwargs)
        if isinstance(out, np.ndarray):
            return NDLmArray(out)
        if isinstance(out, PyExpression):
            return wrap_expr(out)
        return out

    def __array_function__(
        self,
        func: Callable[..., Any],
        types: Iterable[type],
        args: Iterable[Any],
        kwargs: Mapping[str, Any],
    ) -> Any:  # noqa: ANN401
        """Call numpy function. ``np.dot`` of vectors and matrices and ``np.einsum`` sum in Rust."""
        args = tuple(args)
        if func is np.dot and len(args) == 2 and not kwargs:  # noqa: PLR2004
            a, b = np.asarray(args[0]), np.asarray(args[1])
            if a.ndim in {1, 2} and b.ndim in {1, 2} and (res := _sum_products(np.matmul, a, b)) is not None:
                return res
        if func is np.einsum and set(kwargs) <= {"optimize"} and (res := _einsum(*args, **kwargs)) is not None:
            return res
        return super().__array_function__(func, types, args, kwargs)

    def dot(self, b: Any, out: np.ndarray | None = None) -> Any:  # noqa: ANN401
        """Compute the dot product like ``np.dot``, which sums vectors and matrices in Rust."""
        return np.dot(self, b) if out is None else super().dot(b, out)

    def __vectorized_le(self, other: float | np.ndarray | Self) -> Any:  # noqa: ANN401
        if isinstance(other, (type(self), np.ndarray)):
            if self.shape != other.shape:
                msg = "shape mismatch for elementwise comparison"
                raise ValueError(msg)
            return NDLmArray(
                np.fromiter(
                    (x <= y for x, y in zip(self.flat, other.flat, strict=True)),
                    dtype=object,
                    count=self.size,
                ).reshape(self.shape)
            )

        return NDLmArray(np.vectorize(lambda o: o <= other)(self))

    def __vectorized_ge(self, other: float | np.ndarray | Self) -> Any:  # noqa: ANN401
        if isinstance(other, (type(self), np.ndarray)):
            if self.shape != other.shape:
                msg = "shape mismatch for elementwise comparison"
                raise ValueError(msg)
            return NDLmArray(
                np.fromiter(
                    (x >= y for x, y in zip(self.flat, other.flat, strict=True)),
                    dtype=object,
                    count=self.size,
                ).reshape(self.shape)
            )

        return NDLmArray(np.vectorize(lambda o: o >= other)(self))

    def __vectorized_eq(self, other: float | np.ndarray | Self) -> Any:  # noqa: ANN401
        if isinstance(other, (type(self), np.ndarray)):
            if self.shape != other.shape:
                msg = "shape mismatch for elementwise comparison"
                raise ValueError(msg)
            return NDLmArray(
                np.fromiter(
                    (x == y for x, y in zip(self.flat, other.flat, strict=True)),
                    dtype=object,
                    count=self.size,
                ).reshape(self.shape)
            )

        return NDLmArray(np.vectorize(lambda o: o == other)(self))


def _sum_products(ufunc: np.ufunc, a: Any, b: Any) -> Any:  # noqa: ANN401
    """Compute matmul, matvec, vecmat or vecdot in Rust.

    Values are real, so vecdot and vecmat skip the conjugate. Returns ``None`` when numpy
    must handle the call.
    """
    a, b = np.asarray(a), np.asarray(b)
    a_is_matrix = ufunc is _MATVEC or (ufunc is np.matmul and a.ndim > 1)
    b_is_matrix = ufunc is _VECMAT or (ufunc is np.matmul and b.ndim > 1)
    if a.ndim < 1 + a_is_matrix or b.ndim < 1 + b_is_matrix:
        return None
    # Line up both operands as (..., [n,] [m,] k), so that the summed axis k is last.
    if b_is_matrix:
        a, b = a[..., None, :], np.swapaxes(b, -1, -2)
    if a_is_matrix:
        b = np.expand_dims(b, -3 if b_is_matrix else -2)
    # With fewer than two terms numpy does no addition, so its result stays.
    if a.shape[-1] != b.shape[-1] or a.shape[-1] < 2 or (env := _environment(a, b)) is None:  # noqa: PLR2004
        return None
    return _sum_last_axis(env, a, b)


def _reduce(ufunc: np.ufunc, arr: Any, axis: Any = 0, **kwargs: Any) -> Any:  # noqa: ANN401
    """Compute ``np.add.reduce`` or ``np.multiply.reduce`` in Rust.

    Returns ``None`` when numpy must handle the call.
    """
    if any(k not in _REDUCE_DEFAULTS or v is not _REDUCE_DEFAULTS[k] for k, v in kwargs.items()):
        return None
    if axis is not None and not isinstance(axis, int):
        return None
    arr = np.asarray(arr)
    arr = arr.reshape(-1) if axis is None else np.moveaxis(arr, axis, -1)
    if arr.shape[-1] < 2 or (env := _environment(arr)) is None:  # noqa: PLR2004
        return None
    if ufunc is np.add:
        return _sum_last_axis(env, arr)
    # A product is one term whose factors are the elements along the axis.
    return _sum_last_axis(env, *(arr[..., i] for i in range(arr.shape[-1])), axes=0)


def _einsum(subscripts: Any, *operands: Any, optimize: Any = False) -> Any:  # noqa: ANN401
    """Compute ``np.einsum`` in Rust, one contraction step at a time.

    The steps follow ``np.einsum_path``, as in numpy's own einsum: one step with
    ``optimize=False``, else one step for each contraction of the path. Returns ``None``
    when numpy must handle the call.
    """
    ops = [np.asarray(op) for op in operands]
    if not isinstance(subscripts, str) or _environment(*ops) is None:
        return None
    try:
        path = np.einsum_path(subscripts, *ops, optimize=optimize)[0][1:]
    except ValueError:
        return None
    inputs, output = _einsum_subscripts(subscripts, ops)
    for step in path:
        # Like numpy, take the operands from right to left and append the result.
        inds = sorted(step, reverse=True)
        subs = [inputs.pop(i) for i in inds]
        later = "".join(inputs) + output
        result = "".join(dict.fromkeys(c for c in "".join(subs) if c in later)) if inputs else output
        ops.append(_einsum_step(f"{','.join(subs)}->{result}", [ops.pop(i) for i in inds]))
        inputs.append(result)
    return ops[0]


def _einsum_subscripts(subscripts: str, operands: list[np.ndarray]) -> tuple[list[str], str]:
    """Return the input and output subscripts, with each ``...`` written out as letters."""
    lhs, arrow, output = subscripts.replace(" ", "").partition("->")
    inputs = lhs.split(",")
    # As in numpy, the ellipsis axes of all operands line up from the right.
    counts = [op.ndim - len(sub) + 3 if "..." in sub else 0 for sub, op in zip(inputs, operands, strict=True)]
    ellipsis = "".join(c for c in string.ascii_letters if c not in subscripts)[: max(counts)]
    inputs = [sub.replace("...", ellipsis[len(ellipsis) - n :]) for sub, n in zip(inputs, counts, strict=True)]
    if not arrow:
        # The implicit output: the ellipsis axes, then the indices used once, sorted.
        letters = lhs.replace("...", "").replace(",", "")
        output = ellipsis + "".join(sorted(c for c in set(letters) if letters.count(c) == 1))
    return inputs, output.replace("...", ellipsis)


def _einsum_step(subscripts: str, operands: list[Any]) -> Any:  # noqa: ANN401
    """Compute one einsum step whose subscripts name the output and contain no ``...``.

    Each operand becomes a view over all indices: the output indices first, then the
    summed ones. A step of numbers, or of one operand without a sum, stays with numpy.
    """
    inputs, output = subscripts.split("->")
    summed = "".join(dict.fromkeys(c for c in inputs if c not in f"{output},"))
    indices = output + summed
    views = []
    for sub, op in zip(inputs.split(","), operands, strict=True):
        # This einsum takes diagonals and transposes, and gives a view.
        view = np.asarray(np.einsum(f"{sub}->{''.join(c for c in indices if c in sub)}", np.asarray(op)))
        views.append(view[tuple(slice(None) if c in sub else None for c in indices)])
    terms = math.prod(np.broadcast_shapes(*(v.shape for v in views))[len(output) :])
    if (len(views) < 2 and terms < 2) or (env := _environment(*views)) is None:  # noqa: PLR2004
        return np.einsum(subscripts, *(np.asarray(op) for op in operands))
    return _sum_last_axis(env, *views, axes=len(summed))


def _environment(*arrays: np.ndarray) -> Environment | None:
    """Return the environment of the first variable or expression in the arrays."""
    for arr in arrays:
        if arr.dtype == object:
            for item in arr.flat:
                if isinstance(item, (Expression, Variable)):
                    return item.environment
    return None


def _sum_last_axis(env: Environment, *operands: np.ndarray, axes: int = 1) -> Any:  # noqa: ANN401
    """Sum the products of the operands over their last ``axes`` axes in Rust.

    The operands broadcast like in numpy, and each term multiplies one element of each
    operand. Each output element gets its own accumulator, so the sum costs O(n) and not
    the O(n^2) of numpy's chain of ``+``. A 0-d result returns the expression itself.
    """
    out = _WRAP(_sum_of_products(env, operands, axes))
    return NDLmArray(out) if isinstance(out, np.ndarray) else out
