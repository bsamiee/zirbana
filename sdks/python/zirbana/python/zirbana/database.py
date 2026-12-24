# --- [RESOURCES] -----------------------------------------------------------------------

from collections.abc import Callable, Mapping
from dataclasses import dataclass, field, fields, is_dataclass
from json import dumps
import os
from re import fullmatch
from typing import Any, cast, ClassVar, Final, Literal, LiteralString

type Port = int

_FORMS: Final[Mapping[Any, tuple[str, Callable[[str], object]]]] = {
    str: ("text", str),
    bool: ("true or false", {"true": True, "false": False}.get),
    int: ("a whole number", lambda text: int(text) if fullmatch("-?[0-9]+", text) else None),
    Port: ("a port from 1 to 65535", lambda text: int(text) if fullmatch("[1-9][0-9]{0,4}", text) and int(text) < 65536 else None),
}


def _read[R](app: str, kind: type[R], values: Mapping[str, str] | None, name: str, /) -> R:
    source = os.environ if values is None else values
    refused: list[str] = []

    def decode(held: Any, variable: str, /) -> Any:
        if is_dataclass(held):
            prefix = variable and f"{variable}_"
            return held(**{item.name: decode(item.type, f"{prefix}{item.name.removesuffix('_').upper()}") for item in fields(held)})
        text = source.get(variable)
        expected, parse = _FORMS[held]
        found = None if text is None else parse(text)
        if found is None:
            refused.append(f"{variable} is not set" if text is None else f"{variable} holds {dumps(text, ensure_ascii=False)}, not {expected}")
        return found

    found = cast(R, decode(kind, name))
    if refused:
        raise LookupError(f"app {app} cannot read its resources: {', '.join(refused)}: start it with `zirbana exec app:{app} -- <command>`")
    return found


@dataclass(frozen=True, slots=True, kw_only=True)
class Fixture[R]:
    app: str
    request: str
    record: type[R]

    def read(self, values: Mapping[str, str], /) -> R:
        return _read(self.app, self.record, values, "")


@dataclass(frozen=True, slots=True, kw_only=True)
class RelationalDatabase:
    host: str
    port: Port
    user: str
    password: str = field(repr=False)
    database: str
    url: str = field(repr=False)
    pool_url: str = field(repr=False)
    read_url: str = field(repr=False)
    tls: bool

@dataclass(frozen=True, slots=True, kw_only=True)
class Resources:
    database: RelationalDatabase

def get_database(values: Mapping[str, str] | None = None, /) -> RelationalDatabase:
    return _read("fixture", RelationalDatabase, values, "ZIRBANA_DATABASE")

def resources(values: Mapping[str, str] | None = None, /) -> Resources:
    return _read("fixture", Resources, values, "ZIRBANA")

@dataclass(frozen=True, slots=True, kw_only=True)
class Fixtures:
    database: Fixture[RelationalDatabase]

fixtures: Final = Fixtures(
    database=Fixture(app="fixture", request="{\"postgres\":{}}", record=RelationalDatabase),
)
