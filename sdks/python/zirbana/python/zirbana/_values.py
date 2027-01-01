"""Declarations and source locations from generated builders."""

from collections.abc import Collection, Iterable, Mapping, Sequence
from copy import copy
from string.templatelib import convert, Template
import sys
from typing import Any, ClassVar, NamedTuple, Never, overload, override, Protocol, Self, SupportsIndex
lazy import re

# --- [TYPES] ----------------------------------------------------------------------------


class ListOf[Item](Collection[Item], Protocol):
    """An indexed collection with membership tests for arbitrary objects. Strings accept only text."""

    @override
    def __contains__(self, item: object, /) -> bool: ...
    def __getitem__(self, index: SupportsIndex, /) -> Item: ...


class _Sealed(type):
    """Classes whose instances take no attribute beside the declared ones, so that `db.structure = "./sql"` fails at once."""

    @classmethod
    @override
    def __prepare__(cls, _name: str, _bases: tuple[type, ...], /, **_: Any) -> dict[str, object]:
        return {"__slots__": ()}


class Declaration(metaclass=_Sealed):
    """What a builder returns, for the builders that take it."""

    __slots__ = ("_address", "_call", "_children", "_record", "_reference", "_tag")
    _segment: ClassVar[str | None] = None

    def __init__(self, record: Any, reference: str | None = None, tag: str | None = None, call: Any = None, children: Mapping[str, Any] = frozendict(), /) -> None:
        """Store the record, its address, tag, builder call and addressable children. A tagged record has its outputs under the app that holds it."""
        self._address = reference if tag is None else None
        self._record = record
        self._reference = reference
        self._tag = tag
        self._call = call
        self._children = children

    def __repr__(self) -> str:
        """Address other records refer to it by, or the name of its builder."""
        return self._reference or f"{self._call[2].co_name}(...)"


class ServiceRequest[Connection](Declaration):
    """Service an app asks for under a key. Tests lease it and get the connection the app would have."""

    @overload
    def __get__(self, instance: None, owner: type, /) -> Self: ...
    @overload
    def __get__(self, instance: object, owner: type, /) -> Connection: ...
    def __get__(self, instance: object, owner: type, /) -> object:
        """Type the member of a class as the request, and that of an instance as the connection a fixture puts there."""
        return self


class Recorded(Declaration):
    """Object of another environment, by the address it has there."""


class Owned(Declaration):
    """Rows declared where they stand. Everywhere else a declaration is written as a reference."""


class Marker[Fact](metaclass=_Sealed):
    """What a type checker knows of a value. A member has to return it, since checkers ignore a type argument that no member uses."""

    def _fact(self) -> Fact:
        raise NotImplementedError


class Unresolved[Fact](Marker[Fact]):
    """Value that a program receives and a definition cannot read."""

    @override
    def __format__(self, specification: str, /) -> Never:
        """Refuse a place in text that is written now."""
        return self._refuse_text()

    @override
    def __str__(self) -> Never:
        """Refuse conversion to text."""
        return self._refuse_text()

    def _refuse_text(self) -> Never:
        raise TypeError(f'{self!r} has no text yet. Write t"" in place of f"" around it')


class Field[Encoding](Unresolved[Encoding]):
    """Field of a declared object, read where a value is expected."""

    __slots__ = ("_name", "_producer")

    def __init__(self, producer: Declaration, name: str, /) -> None:
        """Store the declaration that has the field."""
        self._producer = producer
        self._name = name

    @override
    def __repr__(self) -> str:
        """Expression that selects the field."""
        return f"{self._producer!r}.{_snake_case(self._name)}"


class Output[Encoding]:
    """Member of a handle that reads one of its fields."""

    __slots__ = ("_name",)

    def __init__(self, name: str, /) -> None:
        """Store the name the field has in a document."""
        self._name = name

    def __get__(self, producer: Declaration, owner: type, /) -> Field[Encoding]:
        """Return the field of the handle."""
        return Field(producer, self._name)


class Setting[Value](Unresolved[Value], Declaration):
    """Value an app reads under a key, and what `setting()` returns for other values to use."""

    _segment = "setting"


class Join[Part](Unresolved[Part], Declaration):
    """Text of several values in order, with each of them known to a type checker."""


class Data(NamedTuple):
    """Plain data whose maps and lists a document tags."""

    content: object


class Children(NamedTuple):
    """Addressable rows of a declaration and their implicit key."""

    field: str
    kind: str
    implied: str
    made: type[Declaration]


# --- [OPERATIONS] -----------------------------------------------------------------------


def keys(holder: object, value: object, /) -> tuple[str, ...]:
    """Return the keys under which a declaration holds a value."""
    match holder:
        case Declaration(_record={**fields}):
            return tuple(str(key) for rows in fields.values() if isinstance(rows, Owned) and isinstance(rows._record, Mapping) for key, row in rows._record.items() if row is value)
        case _:
            return ()


def under(names: Sequence[str], advice: str, /) -> str:
    """Return how a declaration holds a value, with advice for more than one key."""
    return f"as {' and '.join(names)}. {advice}" if names else "under no key"


def holders(value: object, above: Sequence[object], /) -> tuple[object, ...]:
    """Return the nearest declaration above a reader that holds the value, or else every one of the definition that does."""
    nearest = next((holder for holder in reversed(above) if keys(holder, value)), None)
    match above:
        case [Declaration(_record={**fields}), *_] if nearest is None:
            return tuple(item for rows in fields.values() if isinstance(rows, Owned) for item in rows._record if keys(item, value))
        case _:
            return () if nearest is None else (nearest,)


def addresses(producer: Declaration, candidates: Iterable[object], /) -> tuple[str, ...]:
    """Return the address of a declaration, or the one it has under each declaration that holds it."""
    return (producer._address,) if producer._address is not None else tuple(f"{holder!r}/{producer._segment}:{key}" for holder in candidates for key in keys(holder, producer))


def select[Held: Declaration](holder: Declaration, value: Held, /) -> Held:
    """Return a declaration as the one that its holder has under a key.

    Raises:
        TypeError: If the holder has it under no key, or under several.
    """
    names = keys(holder, value)
    if len(names) != 1:
        raise TypeError(f"{holder!r} declares {value!r} {under(names, 'Declare one for each key')}")
    selected = copy(value)
    (selected._address,) = addresses(value, (holder,))
    selected._reference = value._reference or selected._address
    return selected


def parts(text: Template, /) -> tuple[object, ...]:
    """Return the text and values of a template in order, with a value as text once its braces state a format."""
    return tuple(part if isinstance(part, str) else part.value if part.conversion is None and not part.format_spec else format(convert(part.value, part.conversion), part.format_spec) for part in text)


def setting[Value](value: Value, /) -> Setting[Value]:
    """Return a setting that other values can use."""
    caller = sys._getframe(1)
    return Setting(value, None, None, (caller.f_code, caller.f_lasti, sys._getframe().f_code, ("value",)))


def join[Part](*parts: Part) -> Join[Part]:
    """Return the text of each value in order. A type checker sees whether one is private, which it cannot in a t-string."""
    caller = sys._getframe(1)
    return Join({"parts": parts}, None, "join", (caller.f_code, caller.f_lasti, sys._getframe().f_code, ()))


def sole(value: object, /) -> object:
    """Return the only process of an app, or the value itself."""
    match value:
        case Declaration(_children=children) if len(children) > 1:
            raise TypeError(f"{value!r} has several processes. Choose {' or '.join(children)}")
        case Declaration(_children=children) if children:
            return next(iter(children.values()))
        case _:
            return value


def owned(rows: Mapping[str, object] | None, /) -> object:
    """Return rows that stand where they are declared."""
    return None if rows is None else Owned(rows)


def linked(rows: Mapping[str, object] | None, tag: str, /) -> object:
    """Return the rows with a reference under its tag wherever a row names a part of another declaration, or an object of another environment."""
    return rows and Owned({key: {tag: target} if _is_reference(target := sole(row)) else target for key, row in rows.items()})


def copied(value: object, dropped: Sequence[str], /) -> object:
    """Return the record of a declaration without the fields its holder states again."""
    return {field: held for field, held in value._record.items() if field not in dropped} if isinstance(value, Declaration) else value


def _is_reference(value: object, /) -> bool:
    return isinstance(value, Declaration) and (value._call is None or isinstance(value, Recorded))


def _snake_case(name: str, /) -> str:
    return re.sub(r"(?<=[a-z0-9])(?=[A-Z])", "_", name).lower()


def _builder(made: type[Declaration], /) -> str:
    return _snake_case(made.__name__)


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
    children: Children | None = None,
) -> Made:
    """Omit absent options and group declarations by field. An untagged record has its ID as its address, and one that an app holds the name it has there."""
    builder, caller = sys._getframe(1).f_code, sys._getframe(2)
    fields = {field: value for field, value in stated.items() if value is not None}
    record = fields | _composed(builder.co_name, declarations, one, many) if declarations else fields
    match fields:
        case {"id": str(address)} if tag is None:
            reference = address
        case {"name": name} if made._segment is not None:
            reference = f"{made._segment}:{name}"
        case _:
            reference = None
    parts = {key: children.made(None, f"{reference}/{children.kind}:{key}") for key in fields.get(children.field) or (children.implied,)} if children else {}
    return made(record, reference, tag, (caller.f_code, caller.f_lasti, builder, tuple(stated)), parts)


# --- [EXPORTS] --------------------------------------------------------------------------

__all__ = ()
