"""Use isolated databases described by a request or by generated application resources."""

from collections.abc import Generator, Mapping
from contextlib import AbstractContextManager, contextmanager, suppress
import json
from pathlib import Path
from subprocess import CalledProcessError, PIPE, Popen
from typing import Any, Final, Literal, overload, override, Protocol
from zirbana import Postgres
from zirbana.database import fixtures, RelationalDatabase
from zirbana.engine import Engine
lazy from zirbana.evaluation import serialize

# --- [VALUES] ---------------------------------------------------------------------------

_IDLE: Final[dict[tuple[object, ...], list[Popen[bytes]]]] = {}

# --- [TYPES] ----------------------------------------------------------------------------


class _Fixture[Resource](Protocol):
    @property
    def request(self) -> Mapping[str, object]: ...

    def read(self, values: Mapping[str, str], /) -> Resource: ...


class FixtureError(RuntimeError):
    """The engine refused a fixture request."""

    def __init__(self, code: int, message: str, data: object = None) -> None:
        """Keep the engine's error code and optional details for callers."""
        super().__init__(code, message, data)
        self.code = code
        self.message = message
        self.data = data

    @override
    def __str__(self) -> str:
        """Engine's message with its details, such as the path of an invalid field."""
        return self.message if self.data is None else f"{self.message}: {self.data}"


# --- [OPERATIONS] -----------------------------------------------------------------------


def _acquire(engine: Engine, idle: list[Popen[bytes]]) -> Popen[bytes]:
    """Reuse a running engine or start a fixture session."""
    with suppress(IndexError):
        while (child := idle.pop()).poll() is not None:
            child.communicate()
        return child
    return engine.start("internal", "hold", stdin=PIPE, stdout=PIPE)


def _ask(child: Popen[bytes], method: str, **params: object) -> Any:
    """Send the engine its only pending request and return the result, past the greeting of a new engine."""
    if child.stdin is not None:
        with suppress(BrokenPipeError):
            child.stdin.write(json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}).encode() + b"\n")
            child.stdin.flush()
    match next((reply for reply in map(json.loads, child.stdout or ()) if reply["id"] != 0), None):
        case None:
            raise CalledProcessError(child.wait(), child.args)
        case {"error": error}:
            raise FixtureError(**error)
        case reply:
            return reply["result"]


@overload
def fixture(source: Postgres, *, engine: Engine | None = None, instance: Literal["shared", "own"] = "shared") -> AbstractContextManager[RelationalDatabase]: ...
@overload
def fixture[Resource](source: _Fixture[Resource], *, engine: Engine | None = None, instance: Literal["shared", "own"] = "shared") -> AbstractContextManager[Resource]: ...
@contextmanager
def fixture(source: Postgres | _Fixture[object], *, engine: Engine | None = None, instance: Literal["shared", "own"] = "shared") -> Generator[object]:
    """Lease a fresh database and release it on scope exit. A failure ends the engine that holds the lease, which releases it and leaves the failure to the caller."""
    engine = engine or Engine()
    request, read = (serialize(source)[0], fixtures.database.read) if isinstance(source, Postgres) else (source.request, source.read)
    idle = _IDLE.setdefault((engine.executable, Path(engine.directory or ".").absolute(), frozendict(engine.environment)), [])
    child = _acquire(engine, idle)
    try:
        lease = _ask(child, "fixture", request=request, instance=instance)
        yield read(lease["values"])
        _ask(child, "release", handle=lease["handle"])
    except BaseException:
        child.communicate()
        raise
    idle.append(child)


# --- [EXPORTS] --------------------------------------------------------------------------

__all__ = ["FixtureError", "fixture"]
