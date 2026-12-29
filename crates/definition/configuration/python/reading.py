from collections.abc import Callable, Mapping
from dataclasses import dataclass, fields, MISSING
from functools import partial
from json import dumps
from os import environ
from re import fullmatch
from types import UnionType
from typing import Any, cast, ClassVar, Generic, get_args, get_origin, Literal, overload, override, Self, TypeVar

# --- [TYPES] ----------------------------------------------------------------------------

Message = TypeVar("Message", default=object)


class Secret(str):
    """Credential, which a driver takes as text.

    Its `repr` is `<hidden>`, also inside a printed record, list or dictionary. `print`, `str` and an f-string of the value itself show the text.
    """

    __slots__ = ()

    @override
    def __repr__(self) -> str:
        return "<hidden>"


class Port(int):
    """Port from 1 to 65535."""

    __slots__ = ()


@dataclass(frozen=True, slots=True)
class Program:
    """Program that reads connections, with the JSON Schema of its messages by the variable of each queue or stream."""

    name: str
    messages: Mapping[str, Mapping[str, object]]

    def read[Value](self, form: type[Value], variable: str, values: Mapping[str, str] | None = None, /) -> Value:
        """Read a scalar from the variable of this name, or a record from those that begin with it.

        Returns:
            Value of the form asked for.

        Raises:
            LookupError: If variables are missing or malformed. It names all of them.
        """
        value, faults = _decode(form, environ if values is None else values, variable, self.messages)
        if faults:
            advice = f": start it with `zirbana exec app:{self.name} -- <command>`" if values is None else ""
            raise LookupError(f"app {self.name} cannot read its resources: {', '.join(faults)}{advice}")
        return cast("Value", value)


@dataclass(frozen=True, slots=True, kw_only=True)
class Fixture[Connection]:
    """Resource a test leases with `fixture` of the Zirbana SDK."""

    program: Program
    record: type[Connection]
    key: str
    """Name of the resource or process in the definition."""
    variable: str = ""
    request: Mapping[str, object] | None = None
    """What the definition asks for, with folders from the definition's folder. `None` for a process."""
    local: Mapping[str, object] | None = None
    """What the definition states about the servers of a development computer."""

    @overload
    def __get__(self, instance: None, owner: type, /) -> Self: ...
    @overload
    def __get__(self, instance: object, owner: type, /) -> Connection: ...
    def __get__(self, instance: object, owner: type, /) -> object:
        """Type the member of a class of fixtures by its connection, once a test has leased the class."""
        return self

    def read(self, values: Mapping[str, str], /) -> Connection:
        """Make the connection from what the engine answers, such as `HOST` and `PORT`."""
        prefix = self.variable and f"{self.variable}_"
        return self.program.read(self.record, self.variable, {f"{prefix}{name}": text for name, text in values.items()})


@dataclass(frozen=True, slots=True, kw_only=True)
class App[Resources, Processes]:
    """App a test leases with all its resources and running processes."""

    app: str
    resources: type[Resources]
    processes: type[Processes]


@dataclass(frozen=True, slots=True)
class Unconnected:
    """Process that listens on no port."""


@dataclass(frozen=True, slots=True)
class _Refusal:
    expected: str


# --- [OPERATIONS] -----------------------------------------------------------------------


def _parse_whole(form: Callable[[str], int], least: int, most: int, expected: str, text: str, /) -> int | _Refusal:
    return form(text) if fullmatch(r"0|-?[1-9][0-9]{0,18}", text) and least <= int(text) <= most else _Refusal(expected)


def _parse_flag(text: str, /) -> bool | _Refusal:
    return text == "true" if text in {"true", "false"} else _Refusal("true or false")


_PARSERS: Mapping[Any, Callable[[str], object]] = {
    str: str,
    Secret: Secret,
    Port: partial(_parse_whole, Port, 1, 65535, "a port from 1 to 65535"),
    int: partial(_parse_whole, int, -(2**63), 2**63 - 1, "a whole number"),
    bool: _parse_flag,
}


def _decode(form: Any, source: Mapping[str, str], variable: str, messages: Mapping[str, object], /) -> tuple[Any, tuple[str, ...]]:
    """Read a value, and what is wrong with each variable it comes from."""
    if isinstance(form, UnionType):
        return _decode(get_args(form)[0], source, variable, messages) if variable in source else (None, ())
    match _PARSERS.get(form), source.get(variable):
        case None, _:
            record, prefix = get_origin(form) or form, variable and f"{variable}_"
            parts = {item.name: _decode(item.type, source, prefix + item.name.removesuffix("_").upper(), messages) for item in fields(record) if item.default is MISSING}
            faults = tuple(fault for _, reasons in parts.values() for fault in reasons)
            declared = {item.name: messages.get(variable) for item in fields(record) if item.default is not MISSING}
            return None if faults else record(**{name: value for name, (value, _) in parts.items()}, **declared), faults
        case _, None:
            return None, (f"{variable} is not set",)
        case parse, text:
            match parse(text):
                case _Refusal(expected):
                    return None, (f"{variable} holds {dumps(text, ensure_ascii=False)}, not {expected}",)
                case value:
                    return value, ()


# --- [CONNECTIONS] ----------------------------------------------------------------------
