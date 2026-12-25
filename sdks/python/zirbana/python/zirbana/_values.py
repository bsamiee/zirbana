"""What the generated builders return, and the calls that make it."""

from collections.abc import Mapping, Sequence
import sys
from types import SimpleNamespace
lazy import re
lazy from typing import Any

# --- [TYPES] ----------------------------------------------------------------------------


class Declaration:
    """What a builder returns, for the builders that take it."""

    __slots__ = ("_call", "_children", "_record", "_reference", "_tag")

    def __init__(self, record: Any, reference: str | None = None, tag: str | None = None, call: Any = None, children: Mapping[str, Any] = frozendict(), /) -> None:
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
        return self._reference or f"{self._call[2].co_name}(...)"


class Owned(Declaration):
    """Rows declared where they stand. Everywhere else a declaration is written as a reference."""

    __slots__ = ()


class Children(SimpleNamespace):
    """The `field` whose rows get an address of their own, their `kind` and class, and the key of the `implied` one."""


# --- [OPERATIONS] -----------------------------------------------------------------------


def sole(value: object, /) -> object:
    """Return the only process of an app, or the value itself."""
    match value:
        case Declaration(_children=children) if len(children) > 1:
            raise TypeError(f"{value!r} has several processes. Choose {' or '.join(children)}")
        case Declaration(_children=children) if children:
            return next(iter(children.values()))
        case _:
            return value


def linked(rows: Mapping[str, object] | None, tag: str, part: type[Declaration], /) -> object:
    """Return the rows with a reference under its tag wherever a row names a part of another declaration."""
    return rows and Owned({key: {tag: target} if type(target := sole(row)) is part else target for key, row in rows.items()})


def copied(value: object, dropped: Sequence[str], /) -> object:
    """Return the record of a declaration without the fields its holder states again."""
    return {field: held for field, held in value._record.items() if field not in dropped} if isinstance(value, Declaration) else value


def _builder(made: type[Declaration], /) -> str:
    return re.sub(r"(?<=[a-z0-9])(?=[A-Z])", "_", made.__name__).lower()


def _composed(builder: str, declarations: Sequence[object], one: Mapping[type[Declaration], str], many: Mapping[type[Declaration], str], /) -> dict[str, Any]:
    held = {kind: [item for item in declarations if type(item) is kind] for kind in (*one, *many)}
    match [item for item in declarations if type(item) not in held], [kind for kind in one if len(held[kind]) > 1]:
        case [stranger, *_], _:
            kinds = ", or ".join(", ".join(sorted(map(_builder, held))).rsplit(", ", 1))
            raise TypeError(f"{builder}() takes {kinds} as its builder returns it, and was given {stranger!r}")
        case _, [repeated, *_]:
            raise TypeError(f"{builder}() takes one {_builder(repeated)}")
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

    `one` and `many` hold the field for each kind of declaration it takes once or any number of. An `id` without a tag is its address.
    """
    builder, caller = sys._getframe(1).f_code, sys._getframe(2)
    record = {field: value for field, value in stated.items() if value is not None} | _composed(builder.co_name, declarations, one, many)
    address = reference or (record.get("id") if tag is None else None)
    parts = {key: children.made(None, f"{address}/{children.kind}:{key}") for key in record.get(children.field) or (children.implied,)} if children else {}
    return made(record, address, tag, (caller.f_code, caller.f_lasti, builder, tuple(stated)), parts)


# --- [EXPORTS] --------------------------------------------------------------------------

__all__ = ()
