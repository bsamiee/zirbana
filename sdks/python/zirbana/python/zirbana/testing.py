"""Lease the services of an app for the scope of a test."""

import atexit
from collections.abc import Awaitable, Callable, Generator, Mapping, Sequence
from concurrent.futures import Future
from contextlib import contextmanager, suppress
from dataclasses import dataclass
from functools import partial
from inspect import getmembers_static
from io import BufferedReader, BufferedWriter
import json
from operator import itemgetter
import os
from pathlib import Path
from subprocess import CalledProcessError, PIPE
from threading import Lock, Thread
from types import TracebackType
from typing import Any, cast, Final, Literal, overload, override, Protocol
lazy from asyncio import wrap_future
from zirbana._values import Declaration, ServiceRequest
from zirbana.engine import Engine
lazy from zirbana.connections import CONNECTIONS, Fixture, Program
lazy from zirbana.operations import FailureClass

# --- [VALUES] ---------------------------------------------------------------------------

_SESSIONS: Final[dict[tuple[object, ...], _Session]] = {}
_OPENING: Final = Lock()

# --- [TYPES] ----------------------------------------------------------------------------

# --- [ERRORS]


@dataclass(eq=False)
class FixtureError(RuntimeError):
    """The engine refused a fixture, an operation on it or its release."""

    code: int
    message: str
    data: Mapping[str, Any] | str | None = None
    """Path of a field that the engine cannot read, or the class of any other failure."""

    def __post_init__(self) -> None:
        """Keep the fields for a copy in another process."""
        self.args = (self.code, self.message, self.data)

    @property
    def failure_class(self) -> FailureClass | None:
        """What helps: a server that is `unavailable`, a `retry`, another request where it is `refused` or `forbidden`, or a repair of the engine after a `defect`."""
        match self.data:
            case {"class": word}:
                return cast("FailureClass", word)
            case _:
                return None

    @override
    def __str__(self) -> str:
        """Engine's message, with the path of the field it is about."""
        return f"{self.message} ({self.data})" if isinstance(self.data, str) else self.message


# --- [SOURCES]


class _Reader[Connection](Protocol):
    @property
    def key(self) -> str: ...
    def read(self, values: Mapping[str, str], /) -> Connection: ...


class _Resource[Connection](_Reader[Connection], Protocol):
    @property
    def request(self) -> Mapping[str, object] | None: ...
    @property
    def local(self) -> Mapping[str, object] | None: ...


class _App[Resources, Processes](Protocol):
    @property
    def app(self) -> str: ...
    @property
    def resources(self) -> type[Resources]: ...
    @property
    def processes(self) -> type[Processes]: ...


# --- [CONTROLS]

type _Part = tuple[object, Mapping[str, str]]


class Controls[Outcome]:
    """Operations on the servers and processes that belong to a fixture alone. Address, logins and data stay.

    Pass the connection to act on. A fixture of one resource needs none. Await each call in an `async with` statement.
    """

    def __init__(self, parts: Sequence[_Part], perform: Callable[[Mapping[str, str]], Outcome], /) -> None:
        """Pair each connection with the engine's name for its server or process."""
        self._parts = parts
        self._perform = perform

    def stop(self, connection: object = None, /) -> Outcome:
        """Ask the server or process to end, and wait until it has."""
        return self._operate("stop", connection)

    def crash(self, connection: object = None, /) -> Outcome:
        """Kill the server or process, so it finishes and saves nothing."""
        return self._operate("crash", connection)

    def start(self, connection: object = None, /) -> Outcome:
        """Start the server or process again, and wait until it is ready."""
        return self._operate("start", connection)

    def _operate(self, operation: str, connection: object, /) -> Outcome:
        match [name for own, name in self._parts if connection is None or own is connection]:
            case [name]:
                return self._perform({**name, "operation": operation})
            case []:
                raise LookupError(f"{connection!r} is no connection of this fixture")
            case names:
                raise LookupError(f"This fixture has {len(names)} connections. Pass {operation}() the one to act on")


class RunningApp[Resources, Processes, Outcome](Controls[Outcome]):
    """An app that runs for a fixture, with the connections it uses and the addresses of its processes."""

    def __init__(self, resources: Resources, processes: Processes, parts: Sequence[_Part], perform: Callable[[Mapping[str, str]], Outcome], /) -> None:
        """Add what the app uses and runs to the operations on it."""
        super().__init__(parts, perform)
        self.resources = resources
        self.processes = processes


# --- [ENGINE]


class _Session:
    """Engine process that answers any number of requests at once, from every thread and event loop."""

    def __init__(self, engine: Engine, /) -> None:
        self._child = engine.start("internal", "hold", stdin=PIPE, stdout=PIPE)
        match self._child.stdin, self._child.stdout:
            case BufferedWriter() as requests, BufferedReader() as replies:
                self._requests, self._replies = requests, replies
            case _:
                raise ValueError("The engine was started without its pipes")
        self._pending: dict[int, Future[Any]] = {}
        self._last = 0
        self._ended: Exception | None = None
        self._writing = Lock()
        self._reader = Thread(target=self._read, daemon=True)
        self._reader.start()

    @property
    def is_open(self) -> bool:
        return self._ended is None

    def ask(self, method: str, params: Mapping[str, object], encode: Callable[[object], object] | None = None, /) -> Future[Any]:
        """Send a request. Its reply cannot be cancelled, as the engine finishes what it began."""
        reply = Future[Any]()
        reply.set_running_or_notify_cancel()
        with self._writing:
            if self._ended is not None:
                reply.set_exception(self._ended)
                return reply
            request = self._last + 1
            line = json.dumps({"jsonrpc": "2.0", "id": request, "method": method, "params": params}, default=encode, allow_nan=False)
            self._last = request
            self._pending[request] = reply
            with suppress(OSError, ValueError):
                self._requests.write(line.encode() + b"\n")
                self._requests.flush()
        return reply

    def close(self) -> None:
        """End the engine, which releases every lease it still has."""
        with suppress(OSError):
            self._requests.close()
        self._reader.join()

    def abandon(self) -> None:
        """Leave the engine to the parent of this forked process, which has none of the threads that could release a lock."""
        self._writing = Lock()
        self._ended = RuntimeError("The engine of this fixture belongs to the process that forked this one")
        self._requests.raw.close()
        self._replies.raw.close()

    def _read(self) -> None:
        try:
            cause = self._answer()
        except (KeyError, ValueError) as unreadable:
            cause = RuntimeError(f"The engine wrote a line this package cannot read: {unreadable}")
        with self._writing, suppress(OSError):
            self._ended = cause
            self._requests.close()
        self._replies.close()
        self._child.wait()
        for reply in self._pending.values():
            reply.set_exception(cause)

    def _answer(self) -> Exception:
        """Hand each reply to its request, and return why there are no more."""
        for line in self._replies:
            match json.loads(line):
                case {"id": int(request), "result": result}:
                    self._pending.pop(request).set_result(result)
                case {"id": int(request), "error": {"code": int(code), "message": str(message), **details}}:
                    self._pending.pop(request).set_exception(FixtureError(code, message, details.get("data")))
                case unknown:
                    raise ValueError(unknown)
        return CalledProcessError(self._child.wait(), self._child.args)


# --- [LEASES]


@dataclass(frozen=True, slots=True)
class _Plan:
    """Request of a fixture, and what makes its value from the connections the engine answers with."""

    request: Mapping[str, object]
    resources: Mapping[str, _Reader[object]]
    processes: Mapping[str, _Reader[object]]
    arrange: Callable[[Mapping[str, object], Mapping[str, object], Sequence[_Part], Callable[[Mapping[str, str]], object]], object]
    encode: Callable[[object], object] | None = None


class Lease[Entered, EnteredAsync]:
    """Scope of a fixture, for one `with` or `async with` statement."""

    variables: Mapping[str, str]
    """Variables an app would read its resources from, such as `ZIRBANA_DB_URL`, once the scope is entered.

    `os.environ.update(lease.variables)` sets them for code of the app that calls `get_db()` itself, and `get_db(lease.variables)` reads them without it.
    """

    def __init__(self, engine: Engine, plan: _Plan, /) -> None:
        """Keep what the scope asks for once it is entered."""
        self._engine = engine
        self._plan = plan
        self._held: tuple[_Session, int] | None = None
        self.variables = {}

    def __enter__(self) -> Entered:
        """Wait for the services and return their connections."""
        with _acquire(self._engine, self._plan) as (session, acquiring):
            return cast("Entered", self._connect(session, acquiring.result(), Future.result))

    def __exit__(self, _kind: type[BaseException] | None, error: BaseException | None, _trace: TracebackType | None, /) -> None:
        """Release the services."""
        with _kept(error):
            self._release().result()

    async def __aenter__(self) -> EnteredAsync:
        """Wait for the services and return their connections. A cancelled wait releases them once they are there."""
        with _acquire(self._engine, self._plan) as (session, acquiring):
            return cast("EnteredAsync", self._connect(session, await wrap_future(acquiring), wrap_future))

    async def __aexit__(self, _kind: type[BaseException] | None, error: BaseException | None, _trace: TracebackType | None, /) -> None:
        """Release the services."""
        with _kept(error):
            await wrap_future(self._release())

    def _connect(self, session: _Session, lease: Mapping[str, Any], settle: Callable[[Future[Any]], object], /) -> object:
        """Read every connection, and join them with the operations on their servers and processes."""
        handle, values, plan = lease["handle"], lease["values"], self._plan

        def read(part: str, readers: Mapping[str, _Reader[object]], answers: Mapping[str, Mapping[str, str]]) -> tuple[Mapping[str, object], list[_Part]]:
            members = {name: reader.read(answers.get(reader.key, {})) for name, reader in readers.items()}
            return members, [(members[name], {part: reader.key}) for name, reader in readers.items()]

        connections, servers = read("resource", plan.resources, values.get("resources", {}))
        running, processes = read("process", plan.processes, values.get("processes", {}))
        self._held, self.variables = (session, handle), values["variables"]
        return plan.arrange(connections, running, [*servers, *processes], lambda action: settle(session.ask("perform", {"handle": handle, "action": action})))

    def _release(self) -> Future[Any]:
        if self._held is None:
            raise RuntimeError("The scope of this fixture was never entered")
        session, handle = self._held
        return session.ask("release", {"handle": handle})


# --- [OPERATIONS] -----------------------------------------------------------------------

# --- [SESSIONS]


def _session(engine: Engine, /) -> _Session:
    """Return the process of this engine, folder and environment, which all fixtures of the program share."""
    key = (engine.executable, Path(engine.directory or ".").absolute(), frozendict(engine.environment))
    with _OPENING:
        session = _SESSIONS.get(key)
        _SESSIONS[key] = session if session is not None and session.is_open else _Session(engine)
        return _SESSIONS[key]


def _close_sessions() -> None:
    while _SESSIONS:
        _SESSIONS.popitem()[1].close()


def _abandon_sessions() -> None:
    while _SESSIONS:
        _SESSIONS.popitem()[1].abandon()
    _OPENING.release()


atexit.register(_close_sessions)
os.register_at_fork(before=_OPENING.acquire, after_in_parent=_OPENING.release, after_in_child=_abandon_sessions)


@contextmanager
def _acquire(engine: Engine, plan: _Plan, /) -> Generator[tuple[_Session, Future[Any]]]:
    """Ask for a lease, and release it whenever it arrives if its scope is never entered."""

    def release(lease: Future[Any]) -> None:
        if lease.exception() is None:
            session.ask("release", {"handle": lease.result()["handle"]})

    session = _session(engine)
    acquiring = session.ask("acquire", plan.request, plan.encode)
    try:
        yield session, acquiring
    except BaseException:
        acquiring.add_done_callback(release)
        raise


@contextmanager
def _kept(error: BaseException | None, /) -> Generator[None]:
    """Keep the failure of a test when the release of its fixture fails as well."""
    try:
        yield
    except (RuntimeError, CalledProcessError) as unreleased:
        if error is None:
            raise
        error.add_note(f"Its fixture was not released: {unreleased}")


# --- [REQUESTS]


def _members(group: type, /) -> dict[str, Any]:
    return {name: member for name, member in getmembers_static(group) if isinstance(member, ServiceRequest) or hasattr(member, "read")}


def _instance(group: type, members: Mapping[str, object], /) -> object:
    """Return an instance whose attributes are the members, in place of what its class declares."""
    value = object.__new__(group)
    vars(value).update(members)
    return value


def _describe(name: str, resource: Any, /) -> Any:
    match resource:
        case ServiceRequest(_tag=str(word), _record={"message": message} | {"queue": {"message": message}} as record):
            return Fixture(key=name, program=Program("fixture", {"": message}), record=CONNECTIONS[word], request={word: record})
        case ServiceRequest(_tag=str(word), _record=record):
            return Fixture(key=name, program=Program("fixture", {}), record=CONNECTIONS[word], request={word: record})
        case _:
            return resource


def _plan_resources(members: Mapping[str, Any], instance: str, join: Callable[[Mapping[str, object]], object], /) -> _Plan:
    names = {resource: name for name, resource in members.items() if isinstance(resource, ServiceRequest)}
    described = {name: _describe(name, resource) for name, resource in members.items()}
    entries = [{"key": resource.key, "request": resource.request} | ({} if resource.local is None else {"local": resource.local}) for resource in described.values()]

    def encode(value: object) -> object:
        """Write a resource inside another one by its name in the fixture."""
        match value:
            case ServiceRequest() if value in names:
                return names[value]
            case Declaration():
                raise ValueError(f"A resource of this fixture uses {value!r}, which is not leased with it")
            case Mapping():
                return dict(value)
            case _:
                return list(cast("Sequence[object]", value))

    arrange: Mapping[str, Callable[..., object]] = {"own": lambda connections, _, *operations: (join(connections), Controls(*operations)), "shared": lambda connections, *_: join(connections)}
    return _Plan({"resources": entries, "instance": instance}, described, {}, arrange[instance], encode)


def _plan(source: object, instance: str, /) -> _Plan:
    """Return the request of a source, and how its value is made."""
    match source:
        case object(app=str(app), resources=type() as resources, processes=type() as processes):
            return _Plan(
                {"app": app, "instance": instance},
                _members(resources),
                _members(processes),
                lambda connections, running, *operations: RunningApp(_instance(resources, connections), _instance(processes, running), *operations),
            )
        case type() as group:
            return _plan_resources(_members(group), instance, partial(_instance, group))
        case resource:
            return _plan_resources({"resource": resource}, instance, itemgetter("resource"))


# --- [FIXTURES]


@overload
def fixture[Resources, Processes](
    source: _App[Resources, Processes], /, *, engine: Engine | None = None, instance: Literal["shared", "own"] = "shared"
) -> Lease[RunningApp[Resources, Processes, None], RunningApp[Resources, Processes, Awaitable[None]]]: ...
@overload
def fixture[Value](source: type[Value] | ServiceRequest[Value] | _Resource[Value], /, *, engine: Engine | None = None, instance: Literal["shared"] = "shared") -> Lease[Value, Value]: ...
@overload
def fixture[Value](
    source: type[Value] | ServiceRequest[Value] | _Resource[Value], /, *, engine: Engine | None = None, instance: Literal["own"]
) -> Lease[tuple[Value, Controls[None]], tuple[Value, Controls[Awaitable[None]]]]: ...
def fixture(source: object, /, *, engine: Engine | None = None, instance: Literal["shared", "own"] = "shared") -> Lease[Any, Any]:
    """Lease real services for the scope of a `with` or `async with` statement.

    Args:
        source: A resource of an app (`fixtures.db`), a resource as its builder describes it (`postgres()`), a class whose attributes are either, or a running app (`fixtures.app`).
        engine: Engine to ask, whose `directory` tells where the project is.
        instance: `own` starts servers for this fixture alone, and adds the operations on them to what the scope returns. `shared` uses servers of other fixtures.

    Returns:
        Scope that gives the connection, an instance of the class with a connection for each attribute, or the running app. With servers of its own, a pair of that and their `Controls`.
    """
    return Lease(engine or Engine(), _plan(source, instance))


# --- [EXPORTS] --------------------------------------------------------------------------

__all__ = ["Controls", "FixtureError", "Lease", "RunningApp", "fixture"]
