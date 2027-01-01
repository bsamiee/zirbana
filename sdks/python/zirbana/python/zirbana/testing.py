"""Lease the services of an app for the scope of a test."""

from collections.abc import Awaitable, Callable, Generator, Mapping, Sequence
from contextlib import closing, contextmanager, ExitStack, suppress
from dataclasses import dataclass
from functools import partial
from inspect import getmembers_static
from io import BufferedReader, BufferedWriter
import json
from operator import itemgetter
import os
from subprocess import PIPE
from threading import Lock
from types import TracebackType
from typing import Any, cast, Literal, overload, override, Protocol
lazy from asyncio import to_thread
from zirbana._values import Declaration, ServiceRequest
from zirbana.engine import Engine, EngineError
lazy from zirbana.connections import CONNECTIONS, Fixture, Program
lazy from zirbana.operations import FailureClass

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


class _Holder:
    """Engine of one fixture, which answers requests in their order. What it leased goes back when it ends."""

    def __init__(self, engine: Engine, /) -> None:
        self._child = engine.start("internal", "hold", stdin=PIPE, stdout=PIPE)
        match self._child.stdin, self._child.stdout:
            case BufferedWriter() as requests, BufferedReader() as replies:
                self._requests, self._replies = requests, replies
            case _:
                raise ValueError("The engine was started without its pipes")
        self._owner = os.getpid()
        self._turn = Lock()

    def ask(self, method: str, params: Mapping[str, object], /) -> Any:
        """Return the engine's answer, or raise its refusal."""
        if self._owner != os.getpid():
            raise RuntimeError("The engine of this fixture belongs to the process that forked this one")
        line = json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": params})
        with self._turn:
            with suppress(BrokenPipeError):
                self._requests.write(line.encode() + b"\n")
                self._requests.flush()
            reply = self._replies.readline()
        if not reply.endswith(b"\n"):
            raise EngineError("The engine of this fixture", self._child.wait())
        answer: object = None
        with suppress(ValueError):
            answer = json.loads(reply)
        match answer:
            case {"result": result}:
                return result
            case {"error": {"code": int(code), "message": str(message), **details}}:
                raise FixtureError(code, message, details.get("data"))
            case _:
                self._child.terminate()
                raise RuntimeError(f"The engine answered with a line this package cannot read: {reply!r}")

    def close(self) -> None:
        """End the engine."""
        self._child.terminate()
        with suppress(BrokenPipeError), self._child:
            pass


# --- [LEASES]


@dataclass(frozen=True, slots=True)
class _Plan:
    """Request of a fixture, and what makes its value from the connections the engine answers with."""

    request: Mapping[str, object]
    resources: Mapping[str, _Reader[object]]
    processes: Mapping[str, _Reader[object]]
    arrange: Callable[[Mapping[str, object], Mapping[str, object], Sequence[_Part], Callable[[Mapping[str, str]], object]], object]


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
        self._scope = ExitStack[bool | None]()
        self.variables = {}

    def __enter__(self) -> Entered:
        """Wait for the services and return their connections."""
        with ExitStack[bool | None]() as scope:
            holder = scope.enter_context(closing(_Holder(self._engine)))
            return cast("Entered", self._connect(scope, holder, holder.ask("acquire", self._plan.request), holder.ask))

    def __exit__(self, _kind: type[BaseException] | None, error: BaseException | None, _trace: TracebackType | None, /) -> None:
        """Release the services."""
        with _kept(error):
            self._scope.close()

    async def __aenter__(self) -> EnteredAsync:
        """Wait for the services and return their connections. A cancelled wait ends the engine, which gives back what it has."""
        with ExitStack[bool | None]() as scope:
            holder = scope.enter_context(closing(_Holder(self._engine)))
            lease = await to_thread(holder.ask, "acquire", self._plan.request)
            return cast("EnteredAsync", self._connect(scope, holder, lease, lambda method, params: to_thread(holder.ask, method, params)))

    async def __aexit__(self, _kind: type[BaseException] | None, error: BaseException | None, _trace: TracebackType | None, /) -> None:
        """Release the services."""
        with _kept(error):
            await to_thread(self._scope.close)

    def _connect(self, scope: ExitStack[bool | None], holder: _Holder, lease: Mapping[str, Any], ask: Callable[[str, Mapping[str, object]], object], /) -> object:
        """Read every connection, join them with the operations on their servers and processes, and keep the scope until the lease is left."""
        handle, values, plan = lease["handle"], lease["values"], self._plan

        def read(part: str, readers: Mapping[str, _Reader[object]], answers: Mapping[str, Mapping[str, str]]) -> tuple[Mapping[str, object], list[_Part]]:
            members = {name: reader.read(answers.get(reader.key, {})) for name, reader in readers.items()}
            return members, [(members[name], {part: reader.key}) for name, reader in readers.items()]

        connections, servers = read("resource", plan.resources, values["resources"])
        running, processes = read("process", plan.processes, values["processes"])
        scope.callback(holder.ask, "release", {"handle": handle})
        self._scope, self.variables = scope.pop_all(), values["variables"]
        return plan.arrange(connections, running, [*servers, *processes], lambda action: ask("perform", {"handle": handle, "action": action}))


# --- [OPERATIONS] -----------------------------------------------------------------------

# --- [RELEASE]


@contextmanager
def _kept(error: BaseException | None, /) -> Generator[None]:
    """Keep the failure of a test when the release of its fixture fails as well."""
    try:
        yield
    except RuntimeError as unreleased:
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
    request = json.dumps({"resources": entries, "instance": instance}, default=encode, allow_nan=False)
    return _Plan(json.loads(request), described, {}, arrange[instance])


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
