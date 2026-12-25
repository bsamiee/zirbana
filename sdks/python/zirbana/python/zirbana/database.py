"""Resources of app `fixture`, written by `zirbana generate`. Change the app's definition in place of this file."""

# flake8: noqa
# fmt: off

from collections.abc import Callable, Mapping
from dataclasses import dataclass, fields
from json import dumps
from os import environ
from re import fullmatch
from typing import Any, Final, cast, override


class Secret(str):
    """Text a driver reads as it is, and a printed value shows as `<hidden>`."""

    __slots__ = ()

    @override
    def __repr__(self) -> str:
        return "<hidden>"


type Port = int


@dataclass(frozen=True, slots=True, kw_only=True)
class RelationalDatabase:
    """PostgreSQL database."""

    host: str
    port: Port
    user: str
    password: Secret
    database: str
    url: Secret
    """Direct connection, for session state, `LISTEN` and advisory locks."""
    pool_url: Secret
    """Connection through the transaction pool, for request handlers and workers."""
    read_url: Secret
    """Connection of a role that only reads, to the reader endpoint or the primary."""
    tls: bool
    """Whether the server proves its name with a certificate."""


@dataclass(frozen=True, slots=True, kw_only=True)
class Resources:
    """Resources and settings of app `fixture`."""

    database: RelationalDatabase


def resources(values: Mapping[str, str] | None = None, /) -> Resources:
    """Every resource and setting at once. An error names each variable that is missing or malformed."""
    return _read("fixture", Resources, values, "ZIRBANA")


def get_database(values: Mapping[str, str] | None = None, /) -> RelationalDatabase:
    return _read("fixture", RelationalDatabase, values, "ZIRBANA_DATABASE")


@dataclass(frozen=True, slots=True, kw_only=True)
class Fixture[Record]:
    """Request for a database of its own, and the record that holds its connection."""

    app: str
    request: Mapping[str, object]
    record: type[Record]

    def read(self, values: Mapping[str, str], /) -> Record:
        return _read(self.app, self.record, values, "")


class fixtures:
    """Databases a test starts with `fixture` of the Zirbana SDK."""

    database = Fixture(
        app="fixture",
        request={
            "postgres": {
                "extensions": [],
                "limits": {
                    "reservedConnections": 1,
                },
                "settings": {},
            },
        },
        record=RelationalDatabase,
    )


def _whole(allowed: range, /) -> Callable[[str], int | None]:
    return lambda text: int(text) if fullmatch(r"0|-?[1-9][0-9]{0,18}", text) and int(text) in allowed else None


_FORMS: Final[Mapping[Any, tuple[str, Callable[[str], object]]]] = {
    str: ("text", str),
    Secret: ("text", Secret),
    bool: ("true or false", {"true": True, "false": False}.get),
    int: ("a whole number", _whole(range(-(2**63), 2**63))),
    Port: ("a port from 1 to 65535", _whole(range(1, 65536))),
}


def _read[Found](app: str, form: type[Found], values: Mapping[str, str] | None, name: str, /) -> Found:
    source = environ if values is None else values
    refused: list[str] = []

    def decode(form: Any, variable: str, /) -> Any:
        if form not in _FORMS:
            prefix = variable and f"{variable}_"
            return form(**{item.name: decode(item.type, prefix + item.name.removesuffix("_").upper()) for item in fields(form)})
        expected, parse = _FORMS[form]
        text = source.get(variable)
        found = None if text is None else parse(text)
        if found is None:
            refused.append(f"{variable} is not set" if text is None else f"{variable} holds {dumps(text, ensure_ascii=False)}, not {expected}")
        return found

    found = decode(form, name)
    if refused:
        advice = f": start it with `zirbana exec app:{app} -- <command>`" if source is environ else ""
        raise LookupError(f"app {app} cannot read its resources: {', '.join(refused)}{advice}")
    return cast("Found", found)
