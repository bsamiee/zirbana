"""Use isolated databases described by a request or by generated application resources."""

from collections.abc import Callable, Generator, Mapping
from contextlib import AbstractContextManager, contextmanager
import json
from subprocess import CalledProcessError, PIPE
from typing import IO, Literal, overload, Protocol, TypeGuard
from zirbana import RequestPostgres
from zirbana.database import fixtures, RelationalDatabase
from zirbana.engine import Engine

# --- [TYPES] ----------------------------------------------------------------------------


class _Fixture[Resource](Protocol):
    @property
    def request(self) -> Mapping[str, object]: ...

    @property
    def read(self) -> Callable[[Mapping[str, str]], Resource]: ...


class FixtureError(RuntimeError):
    """The engine refused a fixture request."""

    def __init__(self, code: int, message: str, data: object = None) -> None:
        """Keep the engine's error code and optional details for callers."""
        super().__init__(message)
        self.code = code
        self.data = data


# --- [OPERATIONS] -----------------------------------------------------------------------


def _reply(stream: IO[bytes], request: int) -> object:
    if not (line := stream.readline()):
        raise EOFError("The engine closed the fixture session before replying")
    match json.loads(line):
        case {"jsonrpc": "2.0", "id": identity, "result": result} if identity == request:
            return result
        case {"error": {"code": int(code), "message": str(message), **details}}:
            raise FixtureError(code, message, details.get("data"))
        case _:
            raise ValueError(f"Expected a reply to fixture request {request}")


def _settings(values: object) -> TypeGuard[Mapping[str, str]]:
    return isinstance(values, dict) and all(isinstance(key, str) and isinstance(value, str) for key, value in values.items())


@overload
def fixture(source: RequestPostgres, *, engine: Engine | None = None, instance: Literal["shared", "own"] = "shared") -> AbstractContextManager[RelationalDatabase]: ...
@overload
def fixture[Resource](source: _Fixture[Resource], *, engine: Engine | None = None, instance: Literal["shared", "own"] = "shared") -> AbstractContextManager[Resource]: ...
@contextmanager
def fixture(source: RequestPostgres | _Fixture[object], *, engine: Engine | None = None, instance: Literal["shared", "own"] = "shared") -> Generator[object]:
    """Lease a fresh database and release it on scope exit, including when reading its settings fails."""
    request, read = (source, fixtures.database.read) if isinstance(source, Mapping) else (source.request, source.read)
    with (engine or Engine()).start("internal", "hold", stdin=PIPE, stdout=PIPE) as child:
        reader, writer = child.stdout, child.stdin
        if reader is None or writer is None:
            raise RuntimeError("The engine has no fixture streams")

        def ask(identity: int, method: str, **params: object) -> object:
            message = {"jsonrpc": "2.0", "id": identity, "method": method, "params": params}
            writer.write(json.dumps(message).encode() + b"\n")
            writer.flush()
            return _reply(reader, identity)

        _reply(reader, 0)
        match ask(1, "fixture", request=request, instance=instance):
            case {"handle": int(handle), **lease}:
                try:
                    if not _settings(values := lease.get("values")):
                        raise ValueError("The engine returned invalid connection settings")
                    yield read(values)
                finally:
                    ask(2, "release", handle=handle)
            case _:
                raise ValueError("The engine returned no fixture handle")
    if child.returncode:
        raise CalledProcessError(child.returncode, child.args)


# --- [EXPORTS] --------------------------------------------------------------------------

__all__ = ["FixtureError", "fixture"]
