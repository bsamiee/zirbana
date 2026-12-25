"""Send PostgreSQL jobs in the application's transaction, and handle the jobs of a queue or the records of a stream."""

import asyncio
from asyncio.subprocess import PIPE
from collections.abc import Awaitable, Callable, Coroutine, Mapping, Sequence
from contextlib import nullcontext
from contextvars import ContextVar
from dataclasses import dataclass, field
from datetime import datetime, timedelta
from functools import partial
from importlib import import_module
from itertools import count
import json
import logging
from signal import SIGKILL
import sys
from traceback import format_exception_only
from typing import Any, cast, ClassVar, Final, Literal, LiteralString, overload, Protocol, Required, TypedDict, Unpack
from weakref import WeakSet
lazy from psycopg import AsyncConnection, AsyncCursor, Connection, Cursor
lazy from psycopg.rows import BaseRowFactory, class_row, scalar_row
lazy from psycopg.types.json import Json, Jsonb
from zirbana._protocol import PROTOCOL
from zirbana._termination import termination
from zirbana.engine import Engine

# --- [VALUES] ---------------------------------------------------------------------------

_handling: Final[ContextVar[_Scope | None]] = ContextVar("handling", default=None)

# --- [TYPES] ----------------------------------------------------------------------------

# --- [CONNECTIONS]


class _Source(Protocol):
    @property
    def name(self) -> str: ...
    @property
    def url(self) -> str: ...
    @property
    def pool_url(self) -> str: ...


class _Sender(_Source, Protocol):
    role: ClassVar[Literal["sender"]]


class _Receiver(_Source, Protocol):
    role: ClassVar[Literal["receiver"]]


class _Private(_Source, Protocol):
    role: ClassVar[Literal["private"]]


class _Stream(_Source, Protocol):
    @property
    def app(self) -> str: ...


class _Typed[Message](_Source, Protocol):
    """Carries the message type of a declaration, in the type of a connection alone."""

    def message(self, message: Message, /) -> Message: ...


class _TypedStream[Message](_Stream, _Typed[Message], Protocol): ...


type Queue[Message = object] = _Private | _Typed[Message]
type QueueProducer[Message = object] = _Sender | Queue[Message]
type QueueReceiver[Message = object] = _Receiver | Queue[Message]
type Stream[Message = object] = _Stream | _TypedStream[Message]

# --- [OPTIONS]


class RetryPolicy(TypedDict, total=False, closed=True):
    """Set the attempt limit and the bounds of its backoff."""

    attempts: int
    initial: timedelta
    cap: timedelta
    jitter: bool


class Schedule(TypedDict, total=False, closed=True):
    """Enqueue a job at each time of a cron expression, such as `0 4 * * * [Europe/Vienna]`. Its header `schedule` holds the name."""

    cron: Required[str]
    name: str
    missed: Literal["newest", "all", "skip"]


class WorkerOptions(TypedDict, total=False, closed=True):
    """Set how handlers run. `slots` of them run at once, and `grace` is the time a drain leaves them. Without `shutdown`, SIGTERM drains."""

    engine: Engine | None
    shutdown: asyncio.Event | None
    slots: int
    handler_timeout: timedelta | None
    grace: timedelta | None
    retry: RetryPolicy | None
    version: str | None


class _SendOptions(TypedDict, total=False, closed=True):
    key: str | None
    delay: timedelta | None
    headers: Mapping[str, str]


# --- [OUTCOMES]


@dataclass(frozen=True, slots=True, kw_only=True)
class SendReceipt:
    """The job, record or outbox ID assigned by the sending database."""

    id: str


@dataclass(frozen=True, slots=True)
class Retry:
    """Return it from a handler to attempt the job again after the delay, or after the backoff of its policy."""

    delay: timedelta | None = None
    reason: str | None = None


@dataclass(frozen=True, slots=True)
class Failed:
    """Return it from a handler to make the job a dead letter without further attempts."""

    reason: str | None = None


# --- [DELIVERIES]


@dataclass(frozen=True, slots=True, kw_only=True)
class Job[Message = object]:
    """One attempt at a job of a queue or a record of a stream. A record has a position."""

    id: str
    delivery: str = field(repr=False)
    attempt: int
    enqueued: datetime
    position: int | None = None
    headers: Mapping[str, str] = field(repr=False)
    payload: Message = field(repr=False)

    async def step[Result](self, name: str, effect: Callable[[], Awaitable[Result]], /) -> Result:
        """Run an effect once for the job and return its result as JSON gives it back. Steps run side by side, also inside the effect of another."""
        return cast("Result", await _Scope.of(self).perform("step", effect, name=name))

    async def sleep(self, duration: timedelta, /) -> None:
        """Suspend the job once the steps before are recorded. This attempt is cancelled, and one after the duration passes the sleep."""
        await _Scope.of(self).perform("sleep", duration=_ahead(duration))

    async def wait(self, name: str, /, *, timeout: timedelta) -> Any:
        """Suspend the job as `sleep` does, until its queue receives a signal of this name.

        Returns:
            Payload of the signal.

        Raises:
            TimeoutError: If no signal arrived in time.
        """
        match await _Scope.of(self).perform("wait", name=name, timeout=_ahead(timeout)):
            case {"signal": payload}:
                return payload
            case _:
                raise TimeoutError(f"No signal {name} arrived within {timeout}")


type Handler[Message = object] = Callable[[Job[Message]], Awaitable[Retry | Failed | None]]


class _Scope:
    """The operations of a handler, or of the effect of one of its steps. Steps run side by side, and a sleep or wait runs alone."""

    def __init__(self, attempt: _Attempt, step: str | None = None) -> None:
        self.attempt = attempt
        self.step = step
        self.unfinished: dict[asyncio.Future[None], bool] = {}
        self.failure: BaseException | None = None

    @staticmethod
    def of(job: Job[Any]) -> _Scope:
        match _handling.get():
            case _Scope() as scope if scope.attempt.job.delivery == job.delivery:
                return scope
            case _:
                raise RuntimeError(f"Job {job.id} can only be suspended or take a step in its own handler")

    async def run[Result](self, body: Callable[[], Awaitable[Result]]) -> Result:
        """Return after the last operation the body asked for."""
        with _handling.set(self):
            try:
                return await body()
            finally:
                while self.unfinished:
                    await asyncio.wait(self.unfinished)

    async def perform(self, kind: str, effect: Callable[[], Awaitable[object]] | None = None, **terms: str) -> Any:
        """Ask for a recorded result, or run the effect and record its own. Without an effect, the engine has suspended the job."""
        if effect is None and self.step is not None:
            raise RuntimeError(f"The effect of step {self.step} asks for {kind} {terms}. Ask for it after the step")
        earlier = [operation for operation, is_alone in self.unfinished.items() if is_alone or effect is None]
        finished: asyncio.Future[None] = asyncio.get_running_loop().create_future()
        self.unfinished[finished] = effect is None
        request = self.attempt.requested()
        try:
            if earlier:
                await asyncio.wait(earlier)
            if self.failure is not None:
                raise self.failure
            answer = await self.attempt.ask(kind, request=request, **terms)
            if "result" not in answer:
                result = await (self.attempt.suspend() if effect is None else self.recordable(terms["name"], effect))
                answer = await self.attempt.ask(kind, request=request, **terms, result=result)
            return answer["result"]
        except BaseException as failure:
            is_cut = isinstance(failure, asyncio.CancelledError)
            self.failure = self.failure or (RuntimeError(f"The {kind} {terms} was cancelled before it finished") if is_cut else failure)
            raise
        finally:
            del self.unfinished[finished]
            finished.set_result(None)

    async def recordable(self, step: str, effect: Callable[[], Awaitable[object]]) -> object:
        """Return the result of an effect whose own steps all passed."""
        scope = _Scope(self.attempt, step)
        result = await scope.run(effect)
        if scope.failure is not None:
            raise scope.failure
        return result


class _Attempt:
    """A delivery in its handler's task, and the requests that wait for an answer of the engine."""

    def __init__(self, job: Job[Any], write: Callable[[object], None]) -> None:
        self.job = job
        self.write = write
        self.numbers = count(1)
        self.answers: dict[int, asyncio.Future[Mapping[str, Any]]] = {}
        self.tasks: WeakSet[asyncio.Task[Any]] = WeakSet()
        self.cut: asyncio.CancelledError | None = None
        self.is_suspended = False

    async def run(self, handler: Handler[Any]) -> None:
        """Send the outcome of the delivery, however its handler ends."""
        task = cast("asyncio.Task[None]", asyncio.current_task())
        self.tasks.add(task)
        scope = _Scope(self)
        try:
            if "opentelemetry.trace" in sys.modules:
                context = import_module("opentelemetry.context")
                context.attach(import_module("opentelemetry.propagate").extract(self.job.headers, context.Context()))
            outcome = await scope.run(partial(handler, self.job))
            if not isinstance(outcome, Retry | Failed) and (self.cut or scope.failure or task.cancelling()):
                raise self.cut or scope.failure or asyncio.CancelledError
            settled = _settled(outcome)
        except KeyboardInterrupt, SystemExit:
            raise
        except BaseException as failure:
            is_cut = isinstance(failure, asyncio.CancelledError) and task.cancelling()
            settled = _settled(Retry(reason=None if is_cut else "".join(format_exception_only(failure, show_group=True)).strip()))
            if not is_cut:
                logging.getLogger(__name__).exception("Job %s attempt %s failed", self.job.id, self.job.attempt)
        if not self.is_suspended:
            self.write({"complete": {"id": self.job.id, "delivery": self.job.delivery, "outcome": settled}})

    def requested(self) -> int:
        """Number a request, and let the end of the attempt reach the task that makes it."""
        self.tasks.add(cast("asyncio.Task[Any]", asyncio.current_task()))
        return next(self.numbers)

    async def ask(self, kind: str, *, request: int, **terms: object) -> Mapping[str, Any]:
        if self.cut is not None:
            raise self.cut
        self.write({kind: {"delivery": self.job.delivery, "request": request, **terms}})
        self.answers[request] = asyncio.get_running_loop().create_future()
        try:
            return await self.answers[request]
        finally:
            del self.answers[request]

    async def suspend(self) -> None:
        self.is_suspended = True
        self.end("suspended")
        await asyncio.sleep(0)

    def end(self, reason: str) -> None:
        """Cancel the handler and its operations once, so that a second reason leaves their cleanup alone."""
        if self.cut is None:
            self.cut = asyncio.CancelledError(reason)
            for task in self.tasks:
                task.cancel(reason)


# --- [OPERATIONS] -----------------------------------------------------------------------

# --- [SENDS]


def _select[Row](connection: Connection[Any] | AsyncConnection[Any], rows: BaseRowFactory[Row], call: LiteralString, *values: object) -> Row | Coroutine[Any, Any, Row]:
    """Return the row of a call, or a coroutine for it from an asynchronous connection."""
    if isinstance(connection, Connection):
        return next(Cursor(connection, row_factory=rows).execute(call, values))

    async def selected() -> Row:
        return await anext(await AsyncCursor(connection, row_factory=rows).execute(call, values))

    return selected()


@overload
def send[Message](connection: Connection[Any], queue: QueueProducer[Message] | Stream[Message], payload: Message, /, **options: Unpack[_SendOptions]) -> SendReceipt: ...
@overload
def send[Message](connection: AsyncConnection[Any], queue: QueueProducer[Message] | Stream[Message], payload: Message, /, **options: Unpack[_SendOptions]) -> Coroutine[Any, Any, SendReceipt]: ...
def send[Message](connection: Connection[Any] | AsyncConnection[Any], queue: QueueProducer[Message] | Stream[Message], payload: Message, /, **options: Unpack[_SendOptions]) -> object:
    """Send a job or a record in the transaction of the caller's connection. Await it on an asynchronous one."""
    traced: dict[str, str] = {}
    if "opentelemetry.trace" in sys.modules:
        import_module("opentelemetry.propagate").inject(traced)
    call = "SELECT jobs.send(%s::text, %s::json, %s::text, %s::interval, %s::jsonb)::text AS id"
    return _select(connection, class_row(SendReceipt), call, queue.name, Json(payload), options.get("key"), options.get("delay"), Jsonb({**traced, **options.get("headers", {})}))


@overload
def signal(connection: Connection[Any], queue: QueueProducer[Any] | QueueReceiver[Any], name: str, payload: object = None, /) -> int: ...
@overload
def signal(connection: AsyncConnection[Any], queue: QueueProducer[Any] | QueueReceiver[Any], name: str, payload: object = None, /) -> Coroutine[Any, Any, int]: ...
def signal(connection: Connection[Any] | AsyncConnection[Any], queue: QueueProducer[Any] | QueueReceiver[Any], name: str, payload: object = None, /) -> object:
    """Signal the jobs of a queue that wait for this name, now or later, in the transaction of the caller's connection. The first signal of a name stands.

    Returns:
        Number of waiting jobs that resume. A queue in another database counts none.
    """
    return _select(connection, scalar_row, "SELECT jobs.signal(%s::text, %s::text, %s::json)", queue.name, name, Json(payload))


# --- [LINES]


def _duration(value: timedelta, /) -> str:
    return f"{value // timedelta.resolution}us"


def _ahead(value: timedelta, /) -> str:
    """Encode the time until a moment. One that has passed is the shortest time ahead."""
    return _duration(max(value, timedelta.resolution))


def _settled(outcome: object, /) -> object:
    match outcome:
        case Retry(delay, reason):
            return {"retry": {"delay": None if delay is None else _ahead(delay), **_reason(reason)}}
        case Failed(reason):
            return {"failed": _reason(reason)}
        case _:
            return "completed"


def _reason(text: str | None, /) -> dict[str, str]:
    return {} if text is None else {"reason": text.encode(errors="backslashreplace").decode()}


# --- [WORKERS]


async def _serve(engine: Engine, opening: Mapping[str, Any], handler: Handler[Any], stopping: asyncio.Future[Any], killing: asyncio.Future[Any]) -> None:
    """Run a handler for each delivery until the engine has ended and no handler is left."""
    child = await engine.start_async("internal", "work", stdin=PIPE, stdout=PIPE, limit=sys.maxsize)
    reader, writer = cast("tuple[asyncio.StreamReader, asyncio.StreamWriter]", (child.stdout, child.stdin))
    attempts: dict[str, _Attempt] = {}
    line, ended, fault = b"", "lost", None

    def write(message: object, default: Callable[[Any], str] | None = None) -> None:
        line = json.dumps(message, allow_nan=False, ensure_ascii=False, default=default).encode() + b"\n"
        if not writer.is_closing():
            writer.write(line)

    write(opening, _duration)
    stopping.add_done_callback(lambda _: write("shutdown"))
    killing.add_done_callback(lambda _: child.kill() if child.returncode is None else None)
    try:
        async with asyncio.TaskGroup() as handlers:
            try:
                while line := await reader.readline():
                    match json.loads(line) if line.endswith(b"\n") else None:
                        case "shutdown":
                            ended = "shutdown"
                            break
                        case {"work": {"delivery": str(token), "enqueued": str(enqueued), **delivered}}:
                            attempts[token] = _Attempt(Job(**delivered, delivery=token, enqueued=datetime.fromisoformat(enqueued)), write)
                            handlers.create_task(attempts[token].run(handler), eager_start=True).add_done_callback(lambda _, token=token: attempts.pop(token))
                        case {"recorded": {"delivery": token, "request": request, **answer}}:
                            asked = attempts[token].answers.get(request) if token in attempts else None
                            if asked is not None and not asked.done():
                                asked.set_result(answer)
                        case {"cancel": {"delivery": token, "reason": reason}}:
                            if token in attempts:
                                attempts[token].end(reason)
                        case {"refused": {"delivery": token, "code": code}}:
                            logging.getLogger(__name__).error("%s was refused: %s", attempts[token].job if token in attempts else f"Delivery {token}", code)
                            if token in attempts:
                                attempts[token].end(code)
                        case _:
                            raise ValueError("The line is outside the worker protocol")
            except (TypeError, ValueError) as cause:
                fault = cause
                killing.cancel()
            finally:
                for attempt in attempts.values():
                    attempt.end(ended)
    finally:
        await child.communicate()
    is_killed = killing.done() and child.returncode == -SIGKILL
    if fault is not None or not (is_killed or (ended == "shutdown" and child.returncode == 0)):
        raise RuntimeError(f"The worker of {opening['source']['name']} exited with status {child.returncode}. Last read: {line[:200]!r}") from fault


async def _run(source: _Source, handler: Handler[Any], options: WorkerOptions, /, schedules: Sequence[Schedule] = (), **group: object) -> None:
    """Outlast the caller's cancellation. The first one drains the worker, the second kills its engine, and the last is raised at the end."""
    shutdown = options.get("shutdown")
    config = {"timeout": options.get("handler_timeout"), "grace_period": options.get("grace"), "retry": options.get("retry"), "version": options.get("version"), "schedules": schedules or None}
    opening = {
        "protocol": PROTOCOL,
        "source": {"url": source.url, "pool_url": source.pool_url, "name": source.name, **group},
        "slots": options.get("slots", 1),
        "worker": {name: value for name, value in config.items() if value is not None},
    }
    with termination() if shutdown is None else nullcontext(shutdown) as requested:
        if requested.is_set():
            return
        owner = cast("asyncio.Task[Any]", asyncio.current_task())
        earlier, cancelled = owner.cancelling(), None
        engine = options.get("engine") or Engine()
        stopping, killing = asyncio.create_task(requested.wait()), owner.get_loop().create_future()
        serving = asyncio.create_task(_serve(engine, opening, handler, stopping, killing))
        serving.add_done_callback(lambda _: stopping.cancel())
        while not (serving.done() and stopping.done()):
            try:
                await asyncio.wait((serving, stopping))
            except asyncio.CancelledError as latest:
                cancelled = latest
                stopping.cancel()
                if owner.cancelling() > earlier + 1:
                    killing.cancel()
        if cancelled is not None:
            raise cancelled from serving.exception()
        serving.result()


async def work[Message](queue: QueueReceiver[Message], handler: Handler[Message], /, *, schedules: Sequence[Schedule] = (), **options: Unpack[WorkerOptions]) -> None:
    """Run a handler for each job of a queue until SIGTERM, `shutdown` or a cancellation drains the worker.

    A handler that returns nothing completes its job, and one that raises is retried. A drain starts no further job and leaves running handlers their grace.
    Cancelling again kills the engine and waits for the cleanup of the handlers.
    """
    await _run(queue, handler, options, schedules)


async def subscribe[Message](stream: Stream[Message], name: str, handler: Handler[Message], /, *, position: int | Literal["start", "end"] = "start", **options: Unpack[WorkerOptions]) -> None:
    """Run a handler for each record of a stream, as `work` does for a queue.

    Consumers with one name share the records, and each name gets all of them. A new name begins at `position`, and a known one where it stopped.
    """
    await _run(stream, handler, options, group={"name": f"{stream.app}/{name}", "from": {"at": position} if isinstance(position, int) else position})


# --- [EXPORTS] --------------------------------------------------------------------------

__all__ = ["Failed", "Handler", "Job", "Queue", "QueueProducer", "QueueReceiver", "Retry", "RetryPolicy", "Schedule", "SendReceipt", "Stream", "WorkerOptions", "send", "signal", "subscribe", "work"]
