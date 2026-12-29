"""Send PostgreSQL jobs in the application's transaction, and handle the jobs of a queue or the records of a stream."""

import asyncio
from asyncio.subprocess import PIPE
from collections.abc import Awaitable, Callable, Coroutine, Generator, Mapping, Sequence
from contextlib import contextmanager, nullcontext
from contextvars import ContextVar
from dataclasses import dataclass, field
from datetime import datetime, timedelta
from hashlib import md5
from importlib import import_module
from itertools import count
import json
import logging
from signal import SIGKILL
import sys
from traceback import format_exception_only
from typing import Any, cast, Final, Literal, LiteralString, overload, Protocol, Required, TypedDict, Unpack
from uuid import UUID
lazy from psycopg import AsyncConnection, AsyncCursor, AsyncTransaction, Connection, Cursor, DatabaseError
lazy from psycopg.rows import BaseRowFactory, class_row, scalar_row
lazy from psycopg.types.json import Json, Jsonb
from zirbana._protocol import PROTOCOL
from zirbana._termination import termination
from zirbana.engine import Engine
lazy from zirbana.operations import JsonValue

# --- [VALUES] ---------------------------------------------------------------------------

_CURRENT_STEP: Final[ContextVar[tuple[_Attempt, int | None] | None]] = ContextVar("performing", default=None)

# --- [TYPES] ----------------------------------------------------------------------------

# --- [ALIASES]

type EffectOutcome[Result] = EffectApplied[Result] | EffectUnknown
type Handler[Message = object] = Callable[[Job[Message]], Awaitable[Retry | Failed | None]]
type Queue[Message = object] = _Queue[Message, Literal["private"]]
type QueueProducer[Message = object] = _Queue[Message, Literal["sender", "private"]]
type QueueReceiver[Message = object] = _Queue[Message, Literal["receiver", "private"]]
type _Dispatch[Value] = Callable[[str], Awaitable[EffectOutcome[Value]]]
type _Kind = Literal["step", "wait", "sleep"]
type _Lookup[Value] = Callable[[str, str | None], Awaitable[EffectOutcome[Value] | Literal["absent"]]]

# --- [CONNECTIONS]


class _Source[Message](Protocol):
    @property
    def name(self) -> str: ...
    @property
    def url(self) -> str: ...
    @property
    def pool_url(self) -> str: ...

    def _message(self, message: Message, /) -> Message: ...


class _Queue[Message, Role](_Source[Message], Protocol):
    @property
    def role(self) -> Role: ...


class Stream[Message = object](_Source[Message], Protocol):
    """A stream whose app names its consumer groups."""

    @property
    def app(self) -> str:
        """The application that owns the stream."""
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


class _SendOptions(TypedDict, total=False, closed=True):
    key: str | None
    key_retention: timedelta | None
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


@dataclass(frozen=True, slots=True)
class EffectApplied[Result]:
    """Result and receipt of an effect the supplier applied."""

    result: Result
    receipt: str | None = None


@dataclass(frozen=True, slots=True)
class EffectUnknown:
    """Uncertain outcome and any receipt the supplier gave for it."""

    receipt: str | None = None


class EffectUnknownError(RuntimeError):
    """An outside effect whose outcome its supplier could not confirm."""

    def __init__(self, key: str, receipt: str | None = None) -> None:
        """Record the reservation key and any receipt available for recovery."""
        self.key = key
        self.receipt = receipt
        super().__init__(f"The outcome of effect {key} is unknown" + ("" if receipt is None else f", receipt {receipt}"))


class CommitUnknownError(RuntimeError):
    """A transaction that lost its commit reply and could not be read back."""

    def __init__(self, job: str, delivery: str) -> None:
        """Identify the job and delivery whose transaction outcome remains unknown."""
        self.job = job
        self.delivery = delivery
        super().__init__(f"The transaction of job {job}, delivery {delivery}, may have committed")


class _AlreadyCompletedError(Exception):
    """Roll back effects for a delivery whose completion already committed."""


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

    def idempotency_key(self, name: str, /) -> str:
        """Return the same key for this name across all steps and attempts of the job."""
        return str(UUID(bytes=md5(f"{self.id}/key:{name}".encode(), usedforsecurity=False).digest()))

    @overload
    async def step(self, name: str, effect: Callable[[], Awaitable[object]], /) -> JsonValue: ...
    @overload
    async def step[Result](self, name: str, effect: Callable[[], Awaitable[object]], /, *, decode: Callable[[JsonValue], Result]) -> Result: ...
    async def step(self, name: str, effect: Callable[[], Awaitable[object]], /, *, decode: Callable[[JsonValue], object] | None = None) -> object:
        """Return the recorded JSON or decode it on every attempt. A lost attempt can repeat an effect whose result it did not record."""
        async def record(step: _Operation, _: Mapping[str, Any]) -> JsonValue:
            return (await step.ask(result=await effect()))["result"]

        return await _perform(self, "step", name, record, decode=decode)

    @overload
    async def step_external[Value](self, name: str, lookup: _Lookup[Value], effect: _Dispatch[Value], /) -> JsonValue: ...
    @overload
    async def step_external[Value, Result](self, name: str, lookup: _Lookup[Value], effect: _Dispatch[Value], /, *, decode: Callable[[JsonValue], Result]) -> Result: ...
    async def step_external[Value](self, name: str, lookup: _Lookup[Value], effect: _Dispatch[Value], /, *, decode: Callable[[JsonValue], object] | None = None) -> object:
        """Look up an uncertain request by key and receipt. A draining worker can record a result but cannot dispatch another request."""
        async def resolve(step: _Operation, opened: Mapping[str, Any]) -> JsonValue:
            reservation = opened["effect"]
            key, previous = reservation["key"], reservation.get("receipt")
            receipt = previous
            encoding: Exception | None = None
            try:
                result = await lookup(key, previous) if reservation["unknown"] else "absent"
                if result == "absent":
                    step.attempt.active()
                    if step.attempt.draining():
                        raise asyncio.CancelledError
                    result = await effect(key)
                if result.receipt is not None:
                    receipt = result.receipt
                if isinstance(result, EffectApplied):
                    try:
                        return (await step.ask(result=result.result, receipt=receipt))["result"]
                    except (TypeError, ValueError, OverflowError, RecursionError) as error:
                        encoding = error
                if receipt != previous:
                    saved = await step.ask(receipt=receipt)
                    if "result" in saved:
                        return saved["result"]
            except (Exception, asyncio.CancelledError) as cause:
                if encoding is not None:
                    raise EffectUnknownError(key, receipt) from BaseExceptionGroup("Result encoding and receipt storage failed", [encoding, cause])
                raise EffectUnknownError(key, receipt) from cause
            raise EffectUnknownError(key, receipt) from encoding

        return await _perform(self, "step", name, resolve, external=True, decode=decode)

    @overload
    async def step_in_transaction[Database: AsyncConnection[Any]](self, name: str, connection: Database, effect: Callable[[Database], Awaitable[object]], /) -> JsonValue: ...
    @overload
    async def step_in_transaction[Database: AsyncConnection[Any], Result](
        self, name: str, connection: Database, effect: Callable[[Database], Awaitable[object]], /, *, decode: Callable[[JsonValue], Result],
    ) -> Result: ...
    async def step_in_transaction[Database: AsyncConnection[Any]](
        self, name: str, connection: Database, effect: Callable[[Database], Awaitable[object]], /, *, decode: Callable[[JsonValue], object] | None = None,
    ) -> object:
        """Commit a recorded step together with the effect's writes on an idle connection to the job's database."""
        async def record(step: _Operation, opened: Mapping[str, Any]) -> JsonValue:
            return await step.attempt.transact(connection, effect, (step, opened["step"]))

        return await _perform(self, "step", name, record, decode=decode)

    async def complete_in_transaction[Database: AsyncConnection[Any]](self, connection: Database, effect: Callable[[Database], Awaitable[object]], /) -> None:
        """Commit a delivery's completion and the effect's writes on an idle connection to the job's database."""
        with _track(self) as (attempt, _):
            attempt.completion = Retry()
            await attempt.ask("check", next(attempt.requests), {})
            await attempt.transact(connection, effect)
            attempt.completion = "completed"

    async def sleep(self, duration: timedelta, /) -> None:
        """Suspend the job once the steps before are recorded. This attempt is cancelled, and one after the duration passes the sleep."""
        await _perform(self, "sleep", delay=duration)

    async def wait(self, name: str, /, *, timeout: timedelta) -> Any:
        """Suspend the job as `sleep` does, until its queue receives a signal of this name.

        Returns:
            Payload of the signal.

        Raises:
            TimeoutError: If no signal arrived in time.
        """
        match await _perform(self, "wait", name, delay=timeout):
            case {"signal": payload}:
                return payload
            case _:
                raise TimeoutError(f"No signal {name} arrived within {timeout}")


class _Attempt:
    """A delivery in its handler's task, and its calls to the engine."""

    def __init__(self, job: Job[Any], write: Callable[[object], None], draining: Callable[[], bool]) -> None:
        self.job = job
        self.write = write
        self.draining = draining
        self.requests = count(1)
        self.answers: dict[int, asyncio.Future[Mapping[str, Mapping[str, JsonValue]]]] = {}
        self.tasks: set[asyncio.Task[Any]] = set()
        self.drained = asyncio.Event()
        self.cancellation: str | None = None
        self.completion: Retry | Literal["completed", "diverged"] | None = None

    async def run(self, handler: Handler[Any]) -> None:
        """Send the outcome of the delivery once its last call has ended."""
        task = cast("asyncio.Task[None]", asyncio.current_task())
        self.tasks.add(task)
        _CURRENT_STEP.set((self, None))
        try:
            if "opentelemetry.trace" in sys.modules:
                context = import_module("opentelemetry.context")
                context.attach(import_module("opentelemetry.propagate").extract(self.job.headers, context.Context()))
            try:
                outcome = await handler(self.job)
            finally:
                self.tasks.discard(task)
                if self.tasks:
                    await self.drained.wait()
        except KeyboardInterrupt, SystemExit:
            raise
        except BaseException as failure:
            cancelled = isinstance(failure, asyncio.CancelledError) and task.cancelling()
            outcome = Retry(reason=None if cancelled else _explained(failure))
            if not cancelled:
                logging.getLogger(__name__).exception("Job %s attempt %s failed", self.job.id, self.job.attempt)
        if self.cancellation == "suspended":
            return
        if outcome is None and (self.cancellation is not None or task.cancelling()):
            outcome = Retry()
        self.write({"complete": {"id": self.job.id, "delivery": self.job.delivery, "outcome": self._settle(outcome)}})

    def _settle(self, outcome: Retry | Failed | None) -> object:
        if isinstance(self.completion, str):
            return self.completion
        match outcome or self.completion:
            case Failed(reason):
                return {"failed": _reason(reason)}
            case Retry(delay, reason):
                return {"retry": {"delay": _duration(delay), **_reason(reason)}}
            case None:
                return "completed"

    def active(self) -> None:
        """Stop a cancelled attempt before it can start another effect."""
        task = asyncio.current_task()
        if self.cancellation is not None or (task is not None and task.cancelling()):
            raise asyncio.CancelledError(self.cancellation)

    async def ask(self, kind: Literal["ask", "check", "completed"], request: int, terms: Mapping[str, object], /) -> Mapping[str, JsonValue]:
        """Return the engine's answer to a call, or raise its refusal."""
        self.active()
        pending: asyncio.Future[Mapping[str, Mapping[str, JsonValue]]] = asyncio.Future()
        self.answers[request] = pending
        try:
            self.write({kind: {"delivery": self.job.delivery, "request": request, **terms}})
            answer = await pending
            self.active()
            match answer:
                case {"refused": {"reason": str(reason)}}:
                    raise RuntimeError(reason)
                case {"recorded": {"delivery": _, "request": _, **recorded}} if "refused" not in answer:
                    return recorded
                case _:
                    raise RuntimeError(f"Cannot read the answer to request {request} for job {self.job.id}")
        finally:
            del self.answers[request]

    async def transact[Database: AsyncConnection[Any]](
        self, connection: Database, effect: Callable[[Database], Awaitable[object]], step: tuple[_Operation, str] | None = None, /,
    ) -> JsonValue:
        """Join the job and app writes, and resolve a lost commit reply through the engine."""
        lease = (self.job.id, self.job.delivery)
        ready, failure = False, None
        try:
            async with connection.transaction() as transaction:
                if transaction.savepoint_name not in {None, ""}:
                    raise RuntimeError("A job transaction starts on an idle connection")
                async with connection.cursor(row_factory=scalar_row) as cursor:
                    await cursor.execute("SELECT jobs.open_operation(%s::uuid, %s::uuid)", lease)
                    self.active()
                    value = await effect(connection)
                    self.active()
                    try:
                        match step:
                            case operation, identity:
                                await self.ask("check", next(self.requests), {"within": operation.request})
                                await cursor.execute("SELECT jobs.finish_step(%s::uuid, %s::uuid, %s::uuid, %s::jsonb) IS NOT NULL", (*lease, identity, Jsonb(value)))
                            case None:
                                if not await anext(await cursor.execute("SELECT jobs.complete(%s::uuid, %s::uuid)", lease)):
                                    raise _AlreadyCompletedError
                    except DatabaseError as cause:
                        if cause.sqlstate == "JB004":
                            self.completion = "diverged"
                        raise
                self.active()
                ready = True
        except _AlreadyCompletedError:
            return None
        except (Exception, asyncio.CancelledError) as cause:
            if not ready:
                raise
            failure = cause
        else:
            if transaction.status is not AsyncTransaction.Status.COMMITTED:
                raise RuntimeError(f"Transaction of job {self.job.id} did not commit")
            if step is None:
                return None
        try:
            answer = await self.ask("completed", next(self.requests), {}) if step is None else await step[0].ask()
        except (Exception, asyncio.CancelledError) as cause:
            if failure is None:
                raise
            raise CommitUnknownError(*lease) from BaseExceptionGroup("Commit and recovery failed", [failure, cause])
        match step, answer:
            case (_, _), {"result": _}:
                return answer["result"]
            case None, {"result": True}:
                return None
            case _:
                raise failure or CommitUnknownError(*lease)

    def end(self, reason: str) -> None:
        """Cancel the handler and its calls once, so that a second reason leaves their cleanup alone."""
        if self.cancellation is None:
            self.cancellation = reason
            for task in self.tasks:
                task.cancel(reason)


@dataclass(slots=True, frozen=True)
class _Operation:
    attempt: _Attempt
    request: int
    kind: _Kind
    name: str
    options: Mapping[str, object]

    async def ask(self, *, receipt: str | None = None, **fields: object) -> Mapping[str, JsonValue]:
        if receipt is not None:
            fields["receipt"] = receipt
        answer = await self.attempt.ask("ask", self.request, {"operation": {"kind": self.kind, "name": self.name}, **self.options, **fields})
        match self.kind, answer:
            case "step", {"step": str()} if "result" not in answer:
                return answer
            case ("step", {"result": _}) | ("sleep", {"result": True}) | ("wait", {"result": {"signal": _} | "timeout"}) if len(answer) == 1:
                return answer
            case _:
                raise RuntimeError(f"Cannot decode the recorded {self.kind} result for job {self.attempt.job.id}")


# --- [OPERATIONS] -----------------------------------------------------------------------

# --- [WORKFLOWS]


@contextmanager
def _track(job: Job[Any], /) -> Generator[tuple[_Attempt, int | None]]:
    """Keep a workflow call alive until it ends or the attempt is cancelled."""
    attempt, within = _CURRENT_STEP.get() or (None, None)
    if attempt is None or attempt.job.delivery != job.delivery:
        raise RuntimeError(f"Job {job.id} can only be suspended or take a step in its own handler")
    attempt.active()
    if attempt.completion is not None or not attempt.tasks:
        raise RuntimeError(f"Job {job.id} already requested completion")
    task = cast("asyncio.Task[Any]", asyncio.current_task())
    if task in attempt.tasks:
        yield attempt, within
        return
    attempt.tasks.add(task)
    try:
        yield attempt, within
    finally:
        attempt.tasks.discard(task)
        if not attempt.tasks:
            attempt.drained.set()


async def _perform(
    job: Job[Any],
    kind: _Kind,
    name: str = "sleep",
    effect: Callable[[_Operation, Mapping[str, Any]], Awaitable[JsonValue]] | None = None,
    /,
    *,
    delay: timedelta | None = None,
    external: Literal[True] | None = None,
    decode: Callable[[JsonValue], object] | None = None,
) -> object:
    """Ask for a recorded result, or run the effect and record its own."""
    with _track(job) as (attempt, within):
        request = next(attempt.requests)
        call = {"delivery": job.delivery, "request": request}
        options = {"within": within, "delay": _duration(delay), "external": external}
        operation = _Operation(attempt, request, kind, name, {key: value for key, value in options.items() if value is not None})
        try:
            answer = await operation.ask()
            if effect is not None and "step" in answer:
                with _CURRENT_STEP.set((attempt, request)):
                    recorded = await effect(operation, answer)
            else:
                recorded = answer["result"]
            value = recorded if decode is None else decode(recorded)
        except BaseException as failure:
            if attempt.cancellation is None:
                reason = None if isinstance(failure, asyncio.CancelledError) else _explained(failure)
                attempt.write({"failed": {**call, **_reason(reason)}})
            raise
        attempt.write({"decoded": call})
        return value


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
    call = "SELECT jobs.send(%s::text, %s::json, %s::text, %s::interval, %s::jsonb, %s::interval)::text AS id"
    return _select(connection, class_row(SendReceipt), call, queue.name, Json(payload), options.get("key"), options.get("delay"), Jsonb({**traced, **options.get("headers", {})}), options.get("key_retention"))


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


# --- [WORKER_PROTOCOL]


def _line(message: object, default: Callable[[Any], object] | None = None, /) -> bytes:
    return json.dumps(message, allow_nan=False, ensure_ascii=False, default=default).encode() + b"\n"


def _duration(value: timedelta | None, /) -> str | None:
    return None if value is None else f"{value // timedelta.resolution}us"


def _explained(failure: BaseException, /) -> str:
    return "".join(format_exception_only(failure, show_group=True)).strip()


def _reason(text: str | None, /) -> dict[str, str]:
    return {} if text is None else {"reason": text.encode(errors="backslashreplace").decode()}


# --- [WORKERS]


async def _serve(engine: Engine, opening: Mapping[str, Any], handler: Handler[Any], stopping: asyncio.Future[Any], killing: asyncio.Future[Any], draining: Callable[[], bool]) -> None:
    """Run a handler for each delivery until the engine has ended and no handler is left."""
    first = _line(opening, _duration)
    child = await engine.start_async("internal", "work", stdin=PIPE, stdout=PIPE, limit=sys.maxsize)
    reader, writer = cast("tuple[asyncio.StreamReader, asyncio.StreamWriter]", (child.stdout, child.stdin))
    attempts: dict[str, _Attempt] = {}
    line, ended, fault = b"", "lost", None

    def write(message: object) -> None:
        if not writer.is_closing():
            writer.write(_line(message))

    try:
        killing.add_done_callback(lambda _: child.kill() if child.returncode is None else None)
        writer.write(first)
        await writer.drain()
        stopping.add_done_callback(lambda _: write("shutdown"))
        async with asyncio.TaskGroup() as handlers:
            try:
                while line := await reader.readline():
                    message = json.loads(line) if line.endswith(b"\n") else None
                    match message:
                        case "shutdown":
                            ended = "shutdown"
                            break
                        case {"work": {"delivery": str(token), "enqueued": str(enqueued), **delivered}}:
                            attempts[token] = _Attempt(Job(**delivered, delivery=token, enqueued=datetime.fromisoformat(enqueued)), write, draining)
                            handlers.create_task(attempts[token].run(handler), eager_start=True).add_done_callback(lambda _, token=token: attempts.pop(token))
                        case {"recorded": {"delivery": token, "request": request}} | {"refused": {"delivery": token, "request": request}}:
                            if (attempt := attempts.get(token)) and (asked := attempt.answers.get(request)) and not asked.done():
                                asked.set_result(message)
                        case {"cancel": {"delivery": token, "reason": reason}}:
                            if attempt := attempts.get(token):
                                attempt.end(reason)
                        case _:
                            raise ValueError("The line is outside the worker protocol")
            except (TypeError, ValueError) as cause:
                fault = cause
                killing.cancel()
            finally:
                for attempt in attempts.values():
                    attempt.end(ended)
    except ConnectionError:
        killing.cancel()
        raise
    finally:
        await child.communicate()
    is_killed = killing.done() and child.returncode == -SIGKILL
    if fault is not None or not (is_killed or (ended == "shutdown" and child.returncode == 0)):
        raise RuntimeError(f"The worker of {opening['source']['name']} exited with status {child.returncode}. Last read: {line[:200]!r}") from fault


async def _run[Message](source: _Source[Message], handler: Handler[Message], options: WorkerOptions, /, schedules: Sequence[Schedule] = (), **group: object) -> None:
    """Outlast the caller's cancellation. The first one drains the worker, the second kills its engine, and the last is raised at the end."""
    shutdown = options.get("shutdown")
    config = {"timeout": options.get("handler_timeout"), "grace_period": options.get("grace"), "retry": options.get("retry"), "version": options.get("version"), "schedules": tuple(schedules) or None}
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

        def draining() -> bool:
            return requested.is_set() or stopping.done() or owner.cancelling() > earlier

        serving = asyncio.create_task(_serve(engine, opening, handler, stopping, killing, draining))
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

__all__ = ["CommitUnknownError", "EffectApplied", "EffectOutcome", "EffectUnknown", "EffectUnknownError", "Failed", "Handler", "Job", "Queue", "QueueProducer", "QueueReceiver", "Retry", "RetryPolicy", "Schedule", "SendReceipt", "Stream", "WorkerOptions", "send", "signal", "subscribe", "work"]
