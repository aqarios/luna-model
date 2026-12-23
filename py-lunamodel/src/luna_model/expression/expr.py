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

from typing import TYPE_CHECKING, Self

from luna_model._lm import PyExpression
from luna_model._utils import wrap_c, wrap_env, wrap_var
from luna_model.environment.env import Environment
from luna_model.expression.iter import ExprIter, wrap_expr_item

if TYPE_CHECKING:
    from collections.abc import Callable, Mapping, Sequence

    from numpy.typing import NDArray

    from luna_model.constraint import Constraint
    from luna_model.expression.iter import Constant, HigherOrder, Linear, Quadratic
    from luna_model.solution.sample import Sample
    from luna_model.solution.sol import Solution
    from luna_model.variable.var import Variable


class Expression:
    """Mathematical expression combining variables and coefficients.

    An Expression represents a mathematical formula built from variables,
    constants, and arithmetic operations (``+``, ``-``, ``*``, ``**``).
    Expressions can be linear, quadratic, or higher-order polynomial forms.

    Parameters
    ----------
    env : Environment, optional
        The environment for this expression. If None and created via ``__init__``,
        requires an active environment context or raises ``NoActiveEnvironmentError``.

    Attributes
    ----------
    environment : Environment
        The environment that this expression is associated with
        (contains variable metadata referenced by this expression).
    num_variables : int
        Number of variables with non-zero coefficients in the expression.

    Examples
    --------
    Create expressions from variables:

    >>> from luna_model import Variable, Environment
    >>> with Environment():
    ...     x = Variable("x")
    ...     y = Variable("y")
    >>> expr = 3 * x + 2 * y - 5
    >>> print(expr)
    3 x + 2 y - 5

    Create quadratic expression:

    >>> with Environment():
    ...     x = Variable("x")
    ...     y = Variable("y")
    ...     z = Variable("z")
    >>> quad_expr = x * y + z**2
    >>> print(quad_expr)
    x y + z

    Create constant expression:

    >>> from luna_model import Expression
    >>> with Environment():
    ...     const_expr = Expression.const(42.0)
    >>> print(const_expr)
    42

    Access expression terms:

    >>> with Environment():
    ...     x = Variable("x")
    ...     y = Variable("y")
    >>> expr = 3 * x + 2 * y - 5
    >>> for variables, bias in expr.items():
    ...     print(f"{variables}: {bias}")
    Linear(x): 3.0
    Linear(y): 2.0
    Constant(): -5.0

    Notes
    -----
    Arithmetic operations do not mutate the expressions and create new ``Expression`` objects.
    In-place operators (``+=``, ``-=``, ``*=``, ``**=``) mutate the given expression.
    """

    _expr: PyExpression

    def __init__(self, env: Environment | None = None) -> None:
        """Initialize an empty expression.

        Parameters
        ----------
        env : Environment, optional
            The environment for this expression.
        """
        self._expr = PyExpression(env)

    @classmethod
    def _from_pyexpr(cls, py_expr: PyExpression) -> Expression:
        """Construct Expression from internal PyExpression object."""
        if py_expr is NotImplemented:
            # Operator bindings return NotImplemented for unsupported operands;
            # pass it on so Python raises TypeError instead of wrapping it.
            return NotImplemented
        expr = cls.__new__(cls)
        expr._expr = py_expr
        return expr

    @classmethod
    def const(cls, value: float, /, env: Environment | None = None) -> Expression:
        """Create a constant expression.

        Parameters
        ----------
        value : float
            The constant value.
        env : Environment, optional
            The environment for this expression.

        Returns
        -------
        Expression
            An expression representing the constant value.

        Examples
        --------
        >>> from luna_model import Environment, Expression
        >>> with Environment():
        ...     const = Expression.const(5.0)
        """
        return cls._from_pyexpr(PyExpression.const(value, env))

    @property
    def environment(self) -> Environment:
        """Get the environment associated with this expression.

        Returns
        -------
        Environment
            The environment this expression's variables are contained in.
        """
        return wrap_env(self._expr.environment)

    @property
    def num_variables(self) -> int:
        """Get the number of variables with non-zero coefficients in the expression."""
        return self._expr.num_variables

    def get_offset(self) -> float:
        """Get the constant offset of the expression.

        Returns
        -------
        float
            The constant term in the expression.
        """
        return self._expr.get_offset()

    def get_linear(self, variable: Variable) -> float:
        """Get the linear coefficient for a variable.

        Parameters
        ----------
        variable : Variable
            The variable to query.

        Returns
        -------
        float
            The coefficient of the variable, or 0 if not present.
        """
        return self._expr.get_linear(variable)

    def get_quadratic(self, u: Variable, v: Variable) -> float:
        """Get the quadratic coefficient for a variable pair.

        Parameters
        ----------
        u : Variable
            The first variable.
        v : Variable
            The second variable.

        Returns
        -------
        float
            The coefficient of the u*v term, or 0 if not present.
        """
        return self._expr.get_quadratic(u, v)

    def get_higher_order(self, *variables: Variable) -> float:
        """Get the higher-order coefficient for a variable tuple.

        Parameters
        ----------
        *variables : Variable
            The variables in the higher-order term.

        Returns
        -------
        float
            The coefficient of the higher-order term, or 0 if not present.
        """
        return self._expr.get_higher_order(variables)

    def items(self) -> ExprIter:
        """Get an iterator over all terms in the expression.

        Returns
        -------
        ExprIter
            Iterator yielding (variables, coefficient) tuples for each term.

        Examples
        --------
        >>> from luna_model import Variable, Environment
        >>> with Environment():
        ...     x = Variable("x")
        ...     y = Variable("y")
        >>> expr = 3 * x + 2 * x * y + 5
        >>> for vars, coeff in expr.items():
        ...     print(f"{vars}: {coeff}")
        Linear(x): 3.0
        Quadratic(x, y): 2.0
        Constant(): 5.0
        """
        return ExprIter._from_pyei(self._expr.items())

    def variables(self) -> list[Variable]:
        """Get all variables with non-zero coefficients in the expression.

        Returns
        -------
        list[Variable]
            List of all variables with non-zero coefficients appearing in the expression.
        """
        return [wrap_var(v) for v in self._expr.variables()]

    def degree(self) -> int:
        """Get the degree of the expression.

        Returns
        -------
        int
            The highest degree of any term (0=constant, 1=linear, 2=quadratic, etc.).
        """
        return self._expr.degree()

    def derivative(self, var: Variable) -> Expression:
        """Compute the partial derivative of the expression with respect to a variable.

        Parameters
        ----------
        var : Variable
            The variable to differentiate with respect to.

        Returns
        -------
        Expression
            The partial derivative of this expression with respect to ``var``.
            Terms not involving ``var`` do not appear in the result.

        Raises
        ------
        DifferentEnvsError
            If ``var`` is from a different environment than this expression.
        VariableNotExistingError
            If ``var`` was removed from its environment.

        Examples
        --------
        >>> from luna_model import Variable, Environment
        >>> with Environment():
        ...     x = Variable("x")
        ...     y = Variable("y")
        ...     z = Variable("z")
        >>> expr = 3 * x + 2 * x * y + 4 * x * y * z
        >>> print(expr.derivative(x))
        4 y z + 2 y + 3
        >>> print(expr.derivative(y))
        4 x z + 2 x
        >>> print(expr.derivative(z))
        4 x y
        """
        return self._from_pyexpr(self._expr.derivative(var._v))

    def neighborhood(self, var: Variable) -> set[Variable]:
        """Get the variables that co-occur with a variable in some term.

        A variable ``u`` is in the neighborhood of ``var`` if they appear together in at least one quadratic or
        higher-order term of this expression. ``var`` itself is not included, and terms where ``var`` appears
        alone (constant or linear) contribute no neighbors.

        Parameters
        ----------
        var : Variable
            The variable to get the neighborhood for.

        Returns
        -------
        set[Variable]
            The distinct variables appearing alongside ``var`` in some term, in no particular order.

        Raises
        ------
        DifferentEnvsError
            If ``var`` is from a different environment than this expression.
        VariableNotExistingError
            If ``var`` was removed from its environment.

        Examples
        --------
        >>> from luna_model import Variable, Environment
        >>> with Environment():
        ...     x = Variable("x")
        ...     y = Variable("y")
        ...     z = Variable("z")
        >>> expr = x * y + x * y * z + x
        >>> sorted(v.name for v in expr.neighborhood(x))
        ['y', 'z']
        """
        return {wrap_var(v) for v in self._expr.neighborhood(var)}

    def linear_items(self) -> list[tuple[Variable, float]]:
        """Get all linear terms in the expression.

        Returns
        -------
        list[tuple[Variable, float]]
            List of (variable, coefficient) tuples for linear terms.
        """
        return [(wrap_var(v), b) for v, b in self._expr.linear_items()]

    def quadratic_items(self) -> list[tuple[Variable, Variable, float]]:
        """Get all quadratic terms in the expression.

        Returns
        -------
        list[tuple[Variable, Variable, float]]
            List of (var1, var2, coefficient) tuples for quadratic terms.
        """
        return [(wrap_var(u), wrap_var(v), b) for u, v, b in self._expr.quadratic_items()]

    def higher_order_items(self) -> list[tuple[list[Variable], float]]:
        """Get all higher-order terms in the expression.

        Returns
        -------
        list[tuple[list[Variable], float]]
            List of (variables_list, coefficient) tuples for higher-order terms.
        """
        return [([wrap_var(v) for v in variables], b) for variables, b in self._expr.higher_order_items()]

    def is_constant(self) -> bool:
        """Check if the expression is a constant (no variables).

        Returns
        -------
        bool
            True if the expression contains no variables.
        """
        return self._expr.is_constant()

    def has_quadratic(self) -> bool:
        """Check if the expression has quadratic terms.

        Returns
        -------
        bool
            True if the expression contains at least one quadratic term.
        """
        return self._expr.has_quadratic()

    def has_higher_order(self) -> bool:
        """Check if the expression has higher-order terms.

        Returns
        -------
        bool
            True if the expression contains at least one term of degree > 2.
        """
        return self._expr.has_higher_order()

    def is_equal(self, other: Expression) -> bool:
        """Check if two expressions are structurally equal.

        Parameters
        ----------
        other : Expression
            The expression to compare with.

        Returns
        -------
        bool
            True if expressions are structurally equal.
        """
        return self._expr.is_equal(other)

    def equal_contents(self, other: Expression) -> bool:
        """Check if two expressions have equal terms and coefficients.

        Parameters
        ----------
        other : Expression
            The expression to compare with.

        Returns
        -------
        bool
            True if expressions have the same terms with same coefficients.
        """
        return self._expr.equal_contents(other)

    def separate(self, variables: Sequence[Variable]) -> tuple[Expression, Expression]:
        """Separate expression into two parts based on variables.

        Splits the expression so that all specified variables appear only in
        the first returned expression.

        Parameters
        ----------
        variables : Sequence[Variable]
            Variables to isolate in the first expression.

        Returns
        -------
        tuple[Expression, Expression]
            Two expressions: (terms_with_variables, terms_without_variables).
        """
        lhs, rhs = self._expr.separate(variables)
        return (self._from_pyexpr(lhs), self._from_pyexpr(rhs))

    def substitute(self, target: Variable, replacement: Expression | Variable) -> Expression:
        """Substitute a variable with an expression or another variable.

        Parameters
        ----------
        target : Variable
            The variable to replace.
        replacement : Expression or Variable
            The expression or variable to substitute in place of target.

        Returns
        -------
        Expression
            New expression with the substitution applied.

        Examples
        --------
        >>> from luna_model import Variable, Environment
        >>> with Environment():
        ...     x = Variable("x")
        ...     y = Variable("y")
        ...     z = Variable("z")
        >>> expr = 2 * x + 3 * y
        >>> print(expr)
        2 x + 3 y
        >>> new_expr = expr.substitute(x, z + 1)  # Replace x with z+1
        >>> print(new_expr)
        3 y + 2 z + 2
        """
        return self._from_pyexpr(self._expr.substitute(target, replacement))

    def filter(self, cond: Callable[[Constant | Linear | Quadratic | HigherOrder, float], bool]) -> Expression:
        """Filter an expression based on the condition.

        Parameters
        ----------
        cond : Callable[[Constant | Linear | Quadratic | HigherOrder, float], bool]
            The condition for which the expression is filtered.

        Returns
        -------
        Expression
            New expression containing only the terms for which ``cond`` returned ``True``.

        Examples
        --------
        >>> from luna_model import Variable, Environment, Linear
        >>> with Environment():
        ...     x = Variable("x")
        ...     y = Variable("y")
        >>> expr = 3 * x + 2 * x * y + 5
        >>> print(expr)
        2 x y + 3 x + 5
        >>> linear_only = expr.filter(lambda term, coeff: isinstance(term, Linear))
        >>> print(linear_only)
        3 x
        """
        return self._from_pyexpr(self._expr.filter(lambda item, bias: cond(wrap_expr_item(item), bias)))

    def evaluate(self, solution: Solution) -> NDArray:
        """Evaluate the expression using variable values from a solution.

        Parameters
        ----------
        solution : Solution
            The solution containing variable assignments.

        Returns
        -------
        NDArray
            The evaluated value(s) of the expression.
        """
        return self._expr.evaluate(solution)

    def evaluate_sample(
        self, sample: Sample | Mapping[Variable | str, float] | Mapping[Variable, float] | Mapping[str, float]
    ) -> float:
        """Evaluate the expression using variable values from a sample.

        Parameters
        ----------
        sample : Sample | Mapping[Variable | str, float] | Mapping[Variable, float] | Mapping[str, float]
            The solution containing variable assignments.

        Returns
        -------
        float
            The evaluated value of the expression.
        """
        return self._expr.evaluate_sample(sample)

    def encode(self) -> bytes:
        """Serialize the expression into a compact binary format.

        Returns
        -------
        bytes
            Encoded expression representation.
        """
        return self._expr.encode()

    def serialize(self) -> bytes:
        """Serialize the expression into a compact binary format.

        This is an alias for :meth:`encode`.

        Returns
        -------
        bytes
            Encoded expression representation.
        """
        return self.encode()

    @classmethod
    def decode(cls, data: bytes, env: Environment) -> Expression:
        """Reconstruct an expression from encoded bytes.

        Parameters
        ----------
        data : bytes
            Encoded expression data.
        env : Environment
            The environment containing the vairables associated with the encoded expression.

        Returns
        -------
        Expression
            The decoded expression.
        """
        return cls._from_pyexpr(PyExpression.decode(data, env))

    @classmethod
    def deserialize(cls, data: bytes, env: Environment) -> Expression:
        """Reconstruct an expression from encoded bytes.

        This is an alias for :meth:`decode`.

        Parameters
        ----------
        data : bytes
            Encoded expression data.
        env : Environment
            The environment containing the vairables associated with the encoded expression.

        Returns
        -------
        Expression
            The decoded expression.
        """
        return cls.decode(data, env)

    @classmethod
    def deep_clone_many(cls, exprs: Sequence[Expression]) -> list[Expression]:
        """Deep clones all provided expressions into a new environment.

        Parameters
        ----------
        exprs : Sequence[Expression]
            The expressions to move to the new environment.

        Returns
        -------
        list[Expression]
            The passed expressions as part of a new environment.

        Raises
        ------
        DifferentEnvsError
            If any expression is from a different environment as the
            first expression in the passed list of expressions.
        """
        return [cls._from_pyexpr(cloned) for cloned in PyExpression.deep_clone_many(exprs)]

    def conjugate(self) -> Expression:
        """Get the complex conjugate of this expression.

        Expressions are real, so this returns a copy of the expression. NumPy calls
        this method in ``np.vecdot`` and ``np.vecmat``.

        Returns
        -------
        Expression
            A new expression with the same terms.
        """
        return self + 0  # a copy, so that ``+=`` on the result does not change this expression

    def __add__(self, other: Expression | Variable | float) -> Expression:
        """Add another term to this expression.

        Parameters
        ----------
        other : Expression or Variable or float
            The term to add.

        Returns
        -------
        Expression
            A new expression representing the sum.

        Examples
        --------
        >>> from luna_model import Expression, Variable, Environment
        >>> with Environment():
        ...     x = Variable("x")
        ...     y = Variable("y")
        ...     expr = Expression()
        >>> expr = expr + x  # Add variable
        >>> expr = expr + y  # Add another variable
        >>> expr = expr + 5.0  # Add constant
        >>> print(expr)
        x + y + 5
        """
        return self._from_pyexpr(self._expr.__add__(other))

    def __sub__(self, other: Expression | Variable | float) -> Expression:
        """Subtract another term from this expression.

        Parameters
        ----------
        other : Expression or Variable or float
            The term to subtract.

        Returns
        -------
        Expression
            A new expression representing the difference.

        Examples
        --------
        >>> from luna_model import Expression, Variable, Environment
        >>> with Environment():
        ...     x = Variable("x")
        ...     y = Variable("y")
        ...     expr = Expression()
        >>> expr = expr - x  # Sub variable
        >>> expr = expr - y  # Sub another variable
        >>> expr = expr - 5.0  # Sub constant
        >>> print(expr)
        -x - y - 5
        """
        return self._from_pyexpr(self._expr.__sub__(other))

    def __mul__(self, other: Expression | Variable | float) -> Expression:
        """Multiply this expression by another term.

        Parameters
        ----------
        other : Expression or Variable or float
            The term to multiply by.

        Returns
        -------
        Expression
            A new expression representing the product.

        Examples
        --------
        >>> from luna_model import Variable, Environment
        >>> with Environment():
        ...     x = Variable("x")
        ...     y = Variable("y")
        >>> expr = 2 * x
        >>> expr = expr * y  # Creates quadratic term
        >>> expr = expr * 3  # Scale by constant
        >>> print(expr)
        6 x y
        """
        return self._from_pyexpr(self._expr.__mul__(other))

    def __radd__(self, other: Expression | Variable | float) -> Expression:
        """Add this expression to another term (right operand).

        Parameters
        ----------
        other : Expression or Variable or float
            The term to add this expression to.

        Returns
        -------
        Expression
            A new expression representing the sum.
        """
        return self._from_pyexpr(self._expr.__radd__(other))

    def __rsub__(self, other: Expression | Variable | float) -> Expression:
        """Subtract this expression from another term (right operand).

        Parameters
        ----------
        other : Expression or Variable or float
            The term to subtract this expression from.

        Returns
        -------
        Expression
            A new expression representing the difference.
        """
        return self._from_pyexpr(self._expr.__rsub__(other))

    def __rmul__(self, other: Expression | Variable | float) -> Expression:
        """Multiply another term by this expression (right operand).

        Parameters
        ----------
        other : Expression or Variable or float
            The term to multiply by this expression.

        Returns
        -------
        Expression
            A new expression representing the product.
        """
        return self._from_pyexpr(self._expr.__rmul__(other))

    def __iadd__(self, other: Expression | Variable | float) -> Self:
        """Add another term to this expression in-place.

        Parameters
        ----------
        other : Expression or Variable or float
            The term to add.

        Returns
        -------
        Expression
            This expression modified in-place.

        Examples
        --------
        >>> from luna_model import Expression, Variable, Environment
        >>> with Environment():
        ...     x = Variable("x")
        ...     y = Variable("y")
        ...     expr = Expression()
        >>> expr += x
        >>> expr += y
        >>> print(expr)
        x + y
        """
        if self._expr.__iadd__(other) is NotImplemented:
            return NotImplemented
        return self

    def __isub__(self, other: Expression | Variable | float) -> Self:
        """Subtract another term from this expression in-place.

        Parameters
        ----------
        other : Expression or Variable or float
            The term to subtract.

        Returns
        -------
        Expression
            This expression modified in-place.

        Examples
        --------
        >>> from luna_model import Expression, Variable, Environment
        >>> with Environment():
        ...     x = Variable("x")
        ...     y = Variable("y")
        ...     expr = Expression()
        >>> expr -= x
        >>> expr -= y
        >>> print(expr)
        -x - y
        """
        if self._expr.__isub__(other) is NotImplemented:
            return NotImplemented
        return self

    def __imul__(self, other: Expression | Variable | float) -> Self:
        """Multiply this expression by another term in-place.

        Parameters
        ----------
        other : Expression or Variable or float
            The term to multiply by.

        Returns
        -------
        Expression
            This expression modified in-place.

        Examples
        --------
        >>> from luna_model import Expression, Variable, Environment
        >>> with Environment():
        ...     x = Variable("x")
        ...     y = Variable("y")
        ...     expr = Expression.const(42)
        >>> expr *= x
        >>> expr *= y
        >>> print(expr)
        42 x y
        """
        if self._expr.__imul__(other) is NotImplemented:
            return NotImplemented
        return self

    def __pow__(self, value: int) -> Expression:
        """Raise this expression to an integer power.

        Parameters
        ----------
        value : int
            The exponent (must be a non-negative integer).

        Returns
        -------
        Expression
            A new expression representing this expression raised to the power.

        Examples
        --------
        >>> from luna_model import Variable, Vtype, Environment
        >>> with Environment():
        ...     x = Variable("x", vtype=Vtype.INTEGER)
        ...     y = Variable("y", vtype=Vtype.INTEGER)
        >>> expr = x**2  # Quadratic
        >>> expr += y**3  # Cubic
        >>> print(expr)
        y^3 + x^2
        """
        return self._from_pyexpr(self._expr.__pow__(value))

    def __ipow__(self, other: int) -> Self:
        """Raise this expression to an integer power in-place.

        Parameters
        ----------
        other : int
            The exponent (must be a non-negative integer).

        Returns
        -------
        Expression
            This expression modified in-place.

        Examples
        --------
        >>> from luna_model import Variable, Vtype, Environment
        >>> with Environment():
        ...     a = Variable("a", vtype=Vtype.INTEGER)
        ...     b = Variable("b", vtype=Vtype.INTEGER)
        >>> expr = a + b
        >>> expr **= 2
        >>> print(expr)
        a^2 + 2 a b + b^2
        """
        if self._expr.__ipow__(other) is NotImplemented:
            return NotImplemented
        return self

    def __neg__(self) -> Expression:
        """Negate this expression.

        Returns
        -------
        Expression
            A new expression representing the negation.

        Examples
        --------
        >>> from luna_model import Variable, Environment
        >>> with Environment():
        ...     x = Variable("x")
        ...     y = Variable("y")
        >>> expr = -x
        >>> print(expr)
        -x
        >>> expr = -(x + y)
        >>> print(expr)
        -x - y
        """
        return self._from_pyexpr(self._expr.__neg__())

    def __eq__(self, other: Expression | Variable | float) -> Constraint:  # type: ignore[override]
        """Create an equality constraint.

        Parameters
        ----------
        other : Expression or Variable or float
            The right-hand side of the equality.

        Returns
        -------
        Constraint
            A constraint representing ``self == other``.

        Examples
        --------
        >>> from luna_model import Variable, Environment
        >>> with Environment():
        ...     x = Variable("x")
        ...     y = Variable("y")
        >>> constraint = x + y == 10
        >>> print(constraint)
        x + y == 10
        """
        return wrap_c(self._expr.__eq__(other))

    def __le__(self, other: Expression | Variable | float) -> Constraint:  # type: ignore[override]
        """Create a less-than-or-equal-to constraint.

        Parameters
        ----------
        other : Expression or Variable or float
            The right-hand side of the inequality.

        Returns
        -------
        Constraint
            A constraint representing ``self <= other``.

        Examples
        --------
        >>> from luna_model import Variable, Environment
        >>> with Environment():
        ...     x = Variable("x")
        ...     y = Variable("y")
        >>> constraint = x + y <= 100
        >>> print(constraint)
        x + y <= 100
        """
        return wrap_c(self._expr.__le__(other))

    def __ge__(self, other: Expression | Variable | float) -> Constraint:  # type: ignore[override]
        """Create a greater-than-or-equal-to constraint.

        Parameters
        ----------
        other : Expression or Variable or float
            The right-hand side of the inequality.

        Returns
        -------
        Constraint
            A constraint representing ``self >= other``.

        Examples
        --------
        >>> from luna_model import Variable, Environment
        >>> with Environment():
        ...     x = Variable("x")
        ...     y = Variable("y")
        >>> constraint = x + y >= 0
        >>> print(constraint)
        x + y >= 0
        """
        return wrap_c(self._expr.__ge__(other))

    def __reduce__(self) -> tuple[Callable[[bytes, bytes], Expression], tuple[bytes, bytes]]:
        """Support for pickle serialization.

        Returns
        -------
        tuple
            A tuple of (decoder_function, encoded_data) for pickle.

        Notes
        -----
        This method is called automatically by Python's pickle module.
        """
        data = self.encode()
        env_data = self.environment.encode()

        return Expression._unreduce, (data, env_data)

    def __str__(self) -> str:
        """Get human-readable string representation.

        Returns
        -------
        str
            A string showing the expression structure.

        Examples
        --------
        >>> from luna_model import Variable, Environment
        >>> with Environment():
        ...     x = Variable("x")
        ...     y = Variable("y")
        >>> expr = 3 * x + 2 * y + 5
        >>> print(expr)
        3 x + 2 y + 5
        """
        return self._expr.__str__()

    @staticmethod
    def _unreduce(data: bytes, data_env: bytes) -> Expression:
        env = Environment.decode(data_env)
        return Expression.decode(data, env)
