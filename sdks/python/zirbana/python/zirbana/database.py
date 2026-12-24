# --- [RESOURCES] -----------------------------------------------------------------------

from collections.abc import Callable, Mapping
from dataclasses import dataclass, field
from json import dumps
from typing import Final
import os

class _Reader:
    def __init__(self, values: Mapping[str, str], /) -> None:
        self.values = values
        self.refused: list[str] = []

    def _read(self, name: str, /) -> str | None:
        if (value := self.values.get(name)) is None:
            self.refused.append(f"{name} is not set")
        return value

    def _malformed(self, name: str, value: str, form: str, /) -> None:
        shown = dumps(value, ensure_ascii=False)
        self.refused.append(f"{name} holds {shown}, not {form}")

    def text(self, name: str, /) -> str:
        return self._read(name) or ""

    def port(self, name: str, /) -> int:
        match self._read(name):
            case None:
                return 0
            case value if 1 <= len(value) <= 5 and value.isascii() and value.isdecimal() and not value.startswith("0") and (port := int(value)) <= 65535:
                return port
            case value:
                self._malformed(name, value, "a port from 1 to 65535")
                return 0

    def flag(self, name: str, /) -> bool:
        match self._read(name):
            case None | "false":
                return False
            case "true":
                return True
            case value:
                self._malformed(name, value, "true or false")
                return False

    def done[R](self, found: R, /) -> R:
        if self.refused:
            raise LookupError(f"app fixture cannot read its resources: {', '.join(self.refused)}: start it with `zirbana exec app:fixture -- <command>`")
        return found

@dataclass(frozen=True, slots=True, kw_only=True)
class RelationalDatabase:
    host: str
    port: int
    user: str
    password: str = field(repr=False)
    database: str
    url: str = field(repr=False)
    pool_url: str = field(repr=False)
    read_url: str = field(repr=False)
    tls: bool

def _decode_database(read: _Reader, /) -> RelationalDatabase:
    return RelationalDatabase(host=read.text("ZIRBANA_DATABASE_HOST"), port=read.port("ZIRBANA_DATABASE_PORT"), user=read.text("ZIRBANA_DATABASE_USER"), password=read.text("ZIRBANA_DATABASE_PASSWORD"), database=read.text("ZIRBANA_DATABASE_DATABASE"), url=read.text("ZIRBANA_DATABASE_URL"), pool_url=read.text("ZIRBANA_DATABASE_POOL_URL"), read_url=read.text("ZIRBANA_DATABASE_READ_URL"), tls=read.flag("ZIRBANA_DATABASE_TLS"))

def get_database() -> RelationalDatabase:
    read = _Reader(os.environ)
    return read.done(_decode_database(read))

@dataclass(frozen=True, slots=True, kw_only=True)
class Resources:
    database: RelationalDatabase

def resources(values: Mapping[str, str] | None = None, /) -> Resources:
    read = _Reader(os.environ if values is None else values)
    return read.done(Resources(
        database=_decode_database(read),
    ))

@dataclass(frozen=True, slots=True, kw_only=True)
class Fixture[R]:
    request: str
    record: type[R]
    read: Callable[[Mapping[str, str]], R] = field(repr=False)

def _read_relational_database(values: Mapping[str, str], /) -> RelationalDatabase:
    read = _Reader(values)
    return read.done(RelationalDatabase(host=read.text("HOST"), port=read.port("PORT"), user=read.text("USER"), password=read.text("PASSWORD"), database=read.text("DATABASE"), url=read.text("URL"), pool_url=read.text("POOL_URL"), read_url=read.text("READ_URL"), tls=read.flag("TLS")))

@dataclass(frozen=True, slots=True, kw_only=True)
class Fixtures:
    database: Fixture[RelationalDatabase]

fixtures: Final = Fixtures(
    database=Fixture(request="{\"postgres\":{}}", record=RelationalDatabase, read=_read_relational_database),
)
