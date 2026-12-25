"""Send PostgreSQL jobs in the application's transaction, and handle the jobs of a queue or the records of a stream."""

import asyncio
from asyncio.subprocess import PIPE
from collections.abc import Awaitable, Callable, Coroutine, Mapping, Sequence
from contextlib import nullcontext
from contextvars import ContextVar
from dataclasses import dataclass, field
from datetime import datetime, timedelta
from importlib import import_module
import json
import logging
from signal import SIGKILL
import sys
from traceback import format_exception_only
from typing import Any, cast, Final, Literal, LiteralString, overload, Protocol, Required, TypedDict, Unpack
lazy from psycopg import AsyncConnection, AsyncCursor, Connection, Cursor
lazy from psycopg.rows import BaseRowFactory, class_row, scalar_row
lazy from psycopg.types.json import Json, Jsonb
from zirbana._termination import termination
from zirbana.engine import Engine

# --- [VALUES] ---------------------------------------------------------------------------

_handling: Final[ContextVar[_Attempt | None]] = ContextVar("handling", default=None)

# --- [TYPES] ----------------------------------------------------------------------------

# --- [CONNECTIONS]


class QueueProducer(Protocol):
    """A declared PostgreSQL queue with sender access."""

    @property
    def name(self) -> str:
        """Name of the queue in the sending database."""
        ...

    @property
    def role(self) -> Literal["sender", "private"]:
        """Access granted to the sending application."""
        ...


class QueueReceiver(Protocol):
    """A declared queue with its lease and notification connections."""

    @property
    def name(self) -> str:
        """Name of the queue in the receiving database."""
        ...

    @property
    def role(self) -> Literal["receiver", "private"]:
        """Access granted to the receiving application."""
        ...

    @property
    def url(self) -> str:
        """Direct connection for PostgreSQL notifications."""
        ...

    @property
    def pool_url(self) -> str:
        """Pooled connection for leasing and completing deliveries."""
        ...


class Stream(Protocol):
    """A declared stream, which its app both appends to and reads."""

    @property
    def app(self) -> str:
        """App whose consumers read under names of their own."""
        ...

    @property
    def name(self) -> str:
        """Name of the stream in its database."""
        ...

    @property
    def url(self) -> str:
        """Direct connection for PostgreSQL notifications."""
        ...

    @property
    def pool_url(self) -> str:
        """Pooled connection for leasing and completing records."""
        ...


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
class Job:
    """One attempt at a job of a queue or a record of a stream. A record has a position."""

    id: str
    delivery: str = field(repr=False)
    attempt: int
    enqueued: datetime
    position: int | None = None
    headers: Mapping[str, str] = field(repr=False)
    payload: object = field(repr=False)

    async def step[Result](self, name: str, effect: Callable[[], Awaitable[Result]], /) -> Result:
        """Run an effect once for the job and record its result.

        Every attempt repeats its steps, sleeps and waits in the same order. A job cannot pass a step whose effect raised, so the next attempt runs it again.

        Returns:
            Recorded result as JSON gives it back, on the first run as on a later one.
        """
        return cast("Result", await _Attempt.of(self).perform("step", effect, name=name))

    async def sleep(self, duration: timedelta, /) -> None:
        """Suspend the job. This attempt is cancelled, and one after the duration passes the sleep."""
        await _Attempt.of(self).perform("sleep", duration=_remaining(duration))

    async def wait(self, name: str, /, *, timeout: timedelta) -> Any:
        """Suspend the job until its queue receives a signal of this name.

        Returns:
            Payload of the signal.

        Raises:
            TimeoutError: If no signal arrived in time.
        """
        match await _Attempt.of(self).perform("wait", name=name, timeout=_remaining(timeout)):
            case {"signal": payload}:
                return payload
            case _:
                raise TimeoutError(f"No signal {name} arrived within {timeout}")


type Handler = Callable[[Job], Awaitable[Retry | Failed | None]]


class _Attempt:
    """A delivery in its handler's task. Its operations take turns, and none follows one that did not finish."""

    def __init__(self, job: Job, write: Callable[[object], None]) -> None:
        self.job = job
        self.write = write
        self.turn = asyncio.Lock()
        self.asked: str | None = None
        self.answer: asyncio.Future[Mapping[str, Any]] = asyncio.get_running_loop().create_future()
        self.over: BaseException | None = None
        self.is_suspended = False

    @staticmethod
    def of(job: Job) -> _Attempt:
        match _handling.get():
            case _Attempt() as attempt if attempt.job.delivery == job.delivery:
                return attempt
            case _:
                raise RuntimeError(f"Job {job.id} can only be suspended or take a step in its own handler, outside the effect of a step")

    async def run(self, handler: Handler) -> None:
        """Send the outcome of the delivery, however its handler ends."""
        _handling.set(self)
        self.task = cast("asyncio.Task[None]", asyncio.current_task())
        try:
            _continue_trace(self.job.headers)
            outcome = await handler(self.job)
            async with self.turn:
                pass
            if not isinstance(outcome, Retry | Failed) and (self.over is not None or self.task.cancelling()):
                raise self.over or asyncio.CancelledError
            settled = _settled(outcome)
        except KeyboardInterrupt, SystemExit:
            raise
        except BaseException as failure:
            is_cut = isinstance(failure, asyncio.CancelledError) and self.task.cancelling()
            settled = _settled(Retry(reason=None if is_cut else "".join(format_exception_only(failure, show_group=True)).strip()))
            if not is_cut:
                logging.getLogger(__name__).exception("Job %s attempt %s failed", self.job.id, self.job.attempt)
        if not self.is_suspended:
            self.write({"complete": {"id": self.job.id, "delivery": self.job.delivery, "outcome": settled}})

    async def perform(self, kind: str, effect: Callable[[], Awaitable[object]] | None = None, **request: str) -> Any:
        """Ask for a recorded result, or run the effect and record its own."""
        try:
            async with self.turn:
                answer = await self.ask(kind, **request)
                if effect is not None and "result" not in answer:
                    with _handling.set(None):
                        result = await effect()
                    answer = await self.ask(kind, **request, result=result)
                return answer["result"]
        except BaseException as failure:
            cut = isinstance(failure, asyncio.CancelledError)
            self.over = self.over or (RuntimeError(f"The {kind} {next(iter(request.values()))} was cancelled before it finished") if cut else failure)
            raise

    async def ask(self, kind: str, **request: object) -> Mapping[str, Any]:
        if self.over is not None:
            raise self.over
        self.write({kind: {"delivery": self.job.delivery, **request}})
        self.asked, self.answer = kind, asyncio.get_running_loop().create_future()
        return await self.answer

    def recorded(self, answer: Mapping[str, Any]) -> None:
        """Hand over the engine's answer. A sleep or a wait without a result has suspended the job, which leaves nothing to complete."""
        if "result" in answer or self.asked == "step":
            self.answer.set_result(answer)
        else:
            self.is_suspended = True
            self.end("suspended")

    def end(self, reason: str) -> None:
        """Cancel the handler once, so that a second reason leaves its cleanup alone."""
        if not isinstance(self.over, asyncio.CancelledError):
            self.over = asyncio.CancelledError(reason)
            self.answer.cancel(reason)
            self.task.cancel(reason)


# --- [OPERATIONS] -----------------------------------------------------------------------

# --- [SENDS]


def _select[Row](connection: Connection[Any] | AsyncConnection[Any], rows: BaseRowFactory[Row], call: LiteralString, *values: object) -> Row | Coroutine[Any, Any, Row]:
    """Return the row of a call, or a coroutine for it from an asynchronous connection."""
    if isinstance(connection, Connection):
        with Cursor(connection, row_factory=rows) as cursor:
            return next(cursor.execute(call, values))

    async def selected() -> Row:
        async with AsyncCursor(connection, row_factory=rows) as cursor:
            return await anext(await cursor.execute(call, values))

    return selected()


class _SendOptions(TypedDict, total=False, closed=True):
    key: str | None
    delay: timedelta | None
    headers: Mapping[str, str]


@overload
def send(connection: Connection[Any], queue: QueueProducer | Stream, payload: object, /, **options: Unpack[_SendOptions]) -> SendReceipt: ...
@overload
def send(connection: AsyncConnection[Any], queue: QueueProducer | Stream, payload: object, /, **options: Unpack[_SendOptions]) -> Coroutine[Any, Any, SendReceipt]: ...
def send(
    connection: Connection[Any] | AsyncConnection[Any],
    queue: QueueProducer | Stream,
    payload: object,
    /,
    *,
    key: str | None = None,
    delay: timedelta | None = None,
    headers: Mapping[str, str] = frozendict(),
) -> SendReceipt | Coroutine[Any, Any, SendReceipt]:
    """Send a job or a record in the transaction of the caller's connection. Await it on an asynchronous one."""
    traced: dict[str, str] = {}
    if "opentelemetry.trace" in sys.modules:
        import_module("opentelemetry.propagate").inject(traced)
    call = "SELECT jobs.send(%s::text, %s::json, %s::text, %s::interval, %s::jsonb)::text AS id"
    return _select(connection, class_row(SendReceipt), call, queue.name, Json(payload), key, delay, Jsonb({**traced, **headers}, dumps=json.dumps))


@overload
def signal(connection: Connection[Any], queue: QueueProducer | QueueReceiver, name: str, payload: object = None, /) -> int: ...
@overload
def signal(connection: AsyncConnection[Any], queue: QueueProducer | QueueReceiver, name: str, payload: object = None, /) -> Coroutine[Any, Any, int]: ...
def signal(connection: Connection[Any] | AsyncConnection[Any], queue: QueueProducer | QueueReceiver, name: str, payload: object = None, /) -> int | Coroutine[Any, Any, int]:
    """Signal the jobs of a queue that wait for this name, now or later, in the transaction of the caller's connection. The first signal of a name stands.

    Returns:
        Number of waiting jobs that resume. A queue in another database counts none.
    """
    return _select(connection, scalar_row, "SELECT jobs.signal(%s::text, %s::text, %s::json)", queue.name, name, Json(payload))


# --- [LINES]


def _duration(value: timedelta, /) -> str:
    return f"{value // timedelta.resolution}us"


def _remaining(value: timedelta, /) -> str:
    """Encode the time until a moment. A moment that has passed is the shortest time ahead."""
    return _duration(max(value, timedelta.resolution))


def _stated(options: Mapping[str, object], /) -> dict[str, object]:
    return {name: _duration(value) if isinstance(value, timedelta) else value for name, value in options.items() if value is not None}


def _settled(outcome: object, /) -> object:
    match outcome:
        case Retry(delay=delay, reason=reason):
            return {"retry": {"delay": None if delay is None else _remaining(delay), **_reason(reason)}}
        case Failed(reason=reason):
            return {"failed": _reason(reason)}
        case _:
            return "completed"


def _reason(text: str | None, /) -> dict[str, str]:
    return {} if text is None else {"reason": text.encode(errors="backslashreplace").decode()}


# --- [WORKERS]


def _continue_trace(headers: Mapping[str, str], /) -> None:
    """Enter the sender's trace alone in this task, in a program that has loaded OpenTelemetry."""
    if "opentelemetry.trace" in sys.modules:
        current, carried = import_module("opentelemetry.context"), {name.lower(): value for name, value in headers.items()}
        current.attach(import_module("opentelemetry.propagate").extract(carried, current.Context()))


async def _serve(engine: Engine, opening: Mapping[str, Any], handler: Handler, stopping: asyncio.Future[Any], killing: asyncio.Future[Any]) -> None:
    """Run a handler for each delivery until the engine has ended and no handler is left."""
    child = await engine.start_async("internal", "work", stdin=PIPE, stdout=PIPE, limit=sys.maxsize)
    reader, writer = child.stdout, child.stdin
    if reader is None or writer is None:
        raise RuntimeError("The engine has no worker streams")
    attempts: dict[str, _Attempt] = {}
    line, ended, fault = b"", "lost", None

    def write(message: object) -> None:
        encoded = json.dumps(message, allow_nan=False, ensure_ascii=False).encode() + b"\n"
        if not writer.is_closing():
            writer.write(encoded)

    def kill(_: object = None) -> None:
        if child.returncode is None:
            child.kill()

    write(opening)
    stopping.add_done_callback(lambda _: write("shutdown"))
    killing.add_done_callback(kill)
    try:
        async with asyncio.TaskGroup() as handlers:
            try:
                while (line := await reader.readline()).endswith(b"\n"):
                    match json.loads(line):
                        case "shutdown":
                            ended = "shutdown"
                            break
                        case {"work": {"delivery": str(token), "enqueued": str(enqueued), **delivered}}:
                            attempts[token] = _Attempt(Job(**delivered, delivery=token, enqueued=datetime.fromisoformat(enqueued)), write)
                            handlers.create_task(attempts[token].run(handler), eager_start=True).add_done_callback(lambda _, token=token: attempts.pop(token))
                        case {"recorded": {"delivery": token, **answer}} if token in attempts and not attempts[token].answer.done():
                            attempts[token].recorded(answer)
                        case {"cancel": {"delivery": token, "reason": str(reason)}} if token in attempts:
                            attempts[token].end(reason)
                        case {"refused": {"delivery": token, "code": str(code)}}:
                            logging.getLogger(__name__).error("%s was refused: %s", attempts[token].job if token in attempts else f"Delivery {token}", code)
                            if token in attempts:
                                attempts[token].end(code)
                        case {"recorded": {"delivery": _}} | {"cancel": {"delivery": _}}:
                            pass
                        case _:
                            raise ValueError("The line is outside the worker protocol")
            except (TypeError, ValueError) as cause:
                fault = cause
                kill()
            finally:
                for attempt in attempts.values():
                    attempt.end(ended)
    finally:
        await child.communicate()
    match fault, ended, child.returncode:
        case None, "shutdown", 0:
            return
        case None, _, status if status == -SIGKILL and killing.done():
            return
        case None, "shutdown", _:
            detail = "after acknowledging shutdown"
        case None, _, _:
            detail = "before acknowledging shutdown"
        case _:
            detail = f"after the line {line[:200]!r}"
    raise RuntimeError(f"The worker of {opening['source']['name']} exited with status {child.returncode} {detail}") from fault


async def _run(
    source: Mapping[str, object],
    handler: Handler,
    schedules: Sequence[Schedule],
    /,
    *,
    engine: Engine | None = None,
    shutdown: asyncio.Event | None = None,
    slots: int = 1,
    handler_timeout: timedelta | None = None,
    grace: timedelta | None = None,
    retry: RetryPolicy | None = None,
    version: str | None = None,
) -> None:
    """Outlast the caller's cancellation. The first one drains the worker, the second kills its engine, and the last is raised at the end."""
    config = {"timeout": handler_timeout, "grace_period": grace, "retry": _stated(retry or {}), "version": version, "schedules": schedules or None}
    opening = {"source": source, "slots": slots, "worker": _stated(config)}
    with termination() if shutdown is None else nullcontext(shutdown) as requested:
        if requested.is_set():
            return
        engine = engine or Engine()
        owner = cast("asyncio.Task[Any]", asyncio.current_task())
        earlier, count, cancelled = owner.cancelling(), 0, None
        stopping, killing = asyncio.create_task(requested.wait()), owner.get_loop().create_future()
        serving = asyncio.create_task(_serve(engine, opening, handler, stopping, killing))
        serving.add_done_callback(lambda _: stopping.cancel())
        while not (serving.done() and stopping.done()):
            try:
                await asyncio.wait((serving, stopping))
            except asyncio.CancelledError as latest:
                cancelled, count = latest, max(count + 1, owner.cancelling() - earlier)
                for stop in (stopping, killing)[:count]:
                    stop.cancel()
        if cancelled is not None:
            raise cancelled from None if serving.cancelled() else serving.exception()
        serving.result()


async def work(queue: QueueReceiver, handler: Handler, /, *, schedules: Sequence[Schedule] = (), **options: Unpack[WorkerOptions]) -> None:
    """Run a handler for each job of a queue until SIGTERM, `shutdown` or a cancellation drains the worker.

    A handler that returns nothing completes its job, and one that raises is retried. A drain starts no further job and leaves running handlers their grace.
    Cancelling again kills the engine and waits for the cleanup of the handlers.
    """
    await _run({"url": queue.url, "pool_url": queue.pool_url, "name": queue.name}, handler, schedules, **options)


async def subscribe(stream: Stream, name: str, handler: Handler, /, *, position: int | Literal["start", "end"] = "start", **options: Unpack[WorkerOptions]) -> None:
    """Run a handler for each record of a stream, as `work` does for a queue.

    Consumers with one name share the records, and each name gets all of them. A new name begins at `position`, and a known one where it stopped.
    """
    group = {"name": f"{stream.app}/{name}", "from": {"at": position} if isinstance(position, int) else position}
    await _run({"url": stream.url, "pool_url": stream.pool_url, "name": stream.name, "group": group}, handler, (), **options)


# --- [EXPORTS] --------------------------------------------------------------------------

__all__ = ["Failed", "Handler", "Job", "QueueProducer", "QueueReceiver", "Retry", "RetryPolicy", "Schedule", "SendReceipt", "Stream", "WorkerOptions", "send", "signal", "subscribe", "work"]
