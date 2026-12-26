"""Declarations and source locations from generated builders."""

from collections.abc import Mapping, Sequence
import sys
from typing import Any, NamedTuple
lazy import re

# --- [TYPES] ----------------------------------------------------------------------------


class Declaration:
    """What a builder returns, for the builders that take it."""

    __slots__ = ("_call", "_children", "_record", "_reference", "_tag")

    def __init__(self, record: Any, reference: str | None = None, tag: str | None = None, call: Any = None, children: Mapping[str, Any] = frozendict(), /) -> None:
        """Store the record, its address, tag, builder call and addressable children."""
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


class Children(NamedTuple):
    """Addressable rows of a declaration and their implicit key."""

    field: str
    kind: str
    implied: str
    made: type[Declaration]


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


def _composed(builder: str, declarations: Sequence[Declaration], one: Mapping[type[Declaration], str], many: Mapping[type[Declaration], str], /) -> dict[str, Declaration]:
    groups = {kind: [item for item in declarations if type(item) is kind] for kind in (*one, *many)}
    if (unknown := next((repr(item) for item in declarations if type(item) not in groups), None)) is not None:
        kinds = ", or ".join(", ".join(sorted(map(_builder, groups))).rsplit(", ", 1))
        raise TypeError(f"{builder}() takes {kinds} as its builder returns it, and was given {unknown}")
    if repeated := next((kind for kind in one if len(groups[kind]) > 1), None):
        raise TypeError(f"{builder}() takes one {_builder(repeated)}")
    return {field: Owned(groups[kind]) for kind, field in many.items() if groups[kind]} | {field: item for kind, field in one.items() for item in groups[kind]}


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
    """Omit absent options and group declarations by field. An untagged record uses its ID as its address."""
    builder, caller = sys._getframe(1).f_code, sys._getframe(2)
    fields = {field: value for field, value in stated.items() if value is not None}
    record = fields | _composed(builder.co_name, declarations, one, many) if declarations else fields
    address = reference or (fields.get("id") if tag is None else None)
    parts = {key: children.made(None, f"{address}/{children.kind}:{key}") for key in fields.get(children.field) or (children.implied,)} if children else {}
    return made(record, address, tag, (caller.f_code, caller.f_lasti, builder, tuple(stated)), parts)


# --- [EXPORTS] --------------------------------------------------------------------------

__all__ = ()
