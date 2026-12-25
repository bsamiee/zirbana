"""What the generated builders return, and the calls that make it."""

from collections.abc import Mapping, Sequence
import sys
from types import CodeType, FunctionType
lazy import re
lazy from typing import Any

# --- [TYPES] ----------------------------------------------------------------------------


class Declaration:
    """What a builder returns, for the builders that take it."""

    __slots__ = ("_call", "_children", "_record", "_reference", "_tag")

    def __init__(
        self, record: object, reference: str | None, tag: str | None = None, call: tuple[CodeType, int, CodeType, Sequence[str]] | None = None, children: Mapping[str, Any] = frozendict(), /
    ) -> None:
        """Hold a record, the address others refer to it by, and the parts that have an address of their own.

        `call` is the code and instruction that called a builder, the builder's code, and the field of each of its parameters.
        """
        self._record = record
        self._reference = reference
        self._tag = tag
        self._call = call
        self._children = children

    def __repr__(self) -> str:
        """Address other records refer to it by, or the name of its builder."""
        match self:
            case Declaration(_reference=None, _call=(_, _, builder, _)):
                return f"{_spelled(type(self).__module__, builder.co_name)}(...)"
            case _:
                return str(self._reference)


class Owned:
    """Rows declared where they stand. Everywhere else a declaration is written as a reference."""

    __slots__ = ("rows",)

    def __init__(self, rows: Mapping[str, object] | Sequence[object], /) -> None:
        """Hold the rows of one field."""
        self.rows = rows


class Children:
    """Field whose rows get an address of their own, and the row an omitted field implies."""

    __slots__ = ("field", "implied", "kind", "made")

    def __init__(self, *, field: str, kind: str, implied: str, made: type[Declaration]) -> None:
        """Hold the field, the kind and class of its rows, and the key of the implied one."""
        self.field = field
        self.kind = kind
        self.implied = implied
        self.made = made


# --- [OPERATIONS] -----------------------------------------------------------------------


def _spelled(module: str, name: str, /) -> str:
    return f"{module}.{name}".removeprefix(f"{__package__}.")


def _builder(made: type[Declaration], /) -> str:
    return _spelled(made.__module__, re.sub(r"(?<=[a-z0-9])(?=[A-Z])", "_", made.__name__).lower())


def _listed(words: Sequence[str], /) -> str:
    match words:
        case [*rest, last] if rest:
            return f"{', '.join(rest)}{',' if len(rest) > 1 else ''} or {last}"
        case _:
            return "".join(words)


def shown(value: object, /) -> str:
    """Return a value as a refusal names it to the definition's author."""
    match value:
        case FunctionType(__module__=module, __name__=name) | type(__module__=module, __name__=name):
            return f"the uncalled `{_spelled(module, name)}`"
        case _:
            return repr(value)


def sole(value: object, /) -> object:
    """Return the only part of a declaration that has parts, or the value itself."""
    match value:
        case Declaration(_children=children, _record=Mapping() as record) if len(children) > 1:
            field = next(field for field, held in record.items() if isinstance(held, Owned) and held.rows is children)
            raise TypeError(f"{value!r} has several {field}. Choose {_listed(tuple(map(str, children)))}")
        case Declaration(_children=children) if children:
            return next(iter(children.values()))
        case _:
            return value


def linked(rows: Mapping[str, object] | None, tag: str, part: type[Declaration], /) -> object:
    """Return the rows with a reference under its tag wherever a row names a part of another declaration."""
    match rows:
        case Mapping():
            return Owned({key: {tag: target} if isinstance(target := sole(row), str) or type(target) is part else target for key, row in rows.items()})
        case _:
            return rows


def copied(value: object, dropped: Sequence[str], /) -> object:
    """Return the record of a declaration without the fields its holder states again, or the value itself."""
    match value:
        case Declaration(_record=Mapping() as record):
            return {field: held for field, held in record.items() if field not in dropped}
        case _:
            return value


def _composed(made: type[Declaration], declarations: Sequence[object], one: Mapping[type[Declaration], str], many: Mapping[type[Declaration], str], /) -> dict[str, Any]:
    held = {kind: [item for item in declarations if type(item) is kind] for kind in (*one, *many)}
    match [item for item in declarations if type(item) not in held], [kind for kind in one if len(held[kind]) > 1]:
        case [stranger, *_], _:
            raise TypeError(f"{_builder(made)}() takes {_listed(sorted(map(_builder, held)))} as its builder returns it, and was given {shown(stranger)}")
        case _, [repeated, *_]:
            raise TypeError(f"{_builder(made)}() takes one {_builder(repeated)}")
        case _:
            return {field: Owned(held[kind]) for kind, field in many.items() if held[kind]} | {field: item for kind, field in one.items() for item in held[kind]}


def build[Made: Declaration](
    made: type[Made],
    stated: Mapping[str, Any],
    declarations: Sequence[Declaration] = (),
    /,
    *,
    one: Mapping[type[Declaration], str] = frozendict(),
    many: Mapping[type[Declaration], str] = frozendict(),
    tag: str | None = None,
    reference: str | None = None,
    children: Children | None = None,
) -> Made:
    """Return the declaration a builder states, without the options it was called without.

    Args:
        made: Class of the declaration.
        stated: Value of each document field, in the order of the builder's parameters.
        declarations: Declarations passed beside the arguments.
        one: Field for each kind of declaration it takes once.
        many: Field for each kind of declaration it takes any number of.
        tag: Key the document holds the record under.
        reference: Address of the declaration. An `id` without a tag is one.
        children: Field whose rows are parts of the declaration.

    Returns:
        Declaration that knows the call that made it.
    """
    builder = sys._getframe(1)
    caller = builder.f_back or builder
    call = caller.f_code, caller.f_lasti, builder.f_code, tuple(stated)
    record = {field: value for field, value in stated.items() if value is not None} | _composed(made, declarations, one, many)
    address = reference or (record.get("id") if tag is None else None)
    match children, record.get(children.field) if children else None:
        case None, _:
            return made(record, address, tag, call)
        case Children(field=field, kind=kind, made=part), Mapping() as rows if rows:
            parts = {key: part(row, f"{address}/{kind}:{key}") for key, row in rows.items()}
            return made(record | {field: Owned(parts)}, address, tag, call, parts)
        case Children(kind=kind, implied=implied, made=part), _:
            return made(record, address, tag, call, {implied: part({}, f"{address}/{kind}:{implied}")})


# --- [EXPORTS] --------------------------------------------------------------------------

__all__ = ()
