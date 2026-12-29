"""Send PostgreSQL jobs in the application's transaction, and handle the jobs of a queue or the records of a stream."""

import asyncio
from asyncio.subprocess import PIPE, Process
from collections.abc import Awaitable, Callable, Coroutine, Generator, Mapping, Sequence
from contextlib import AsyncExitStack, contextmanager, nullcontext
from contextvars import ContextVar
from dataclasses import dataclass, field
from datetime import datetime, timedelta
from functools import partial
from hashlib import md5
from importlib import import_module
from itertools import count, islice
import json
import logging
from signal import SIGKILL
import sys
from traceback import format_exception_only
from typing import Any, cast, Final, Literal, LiteralString, Never, NotRequired, overload, override, Required, TypedDict, Unpack
from uuid import UUID
lazy from psycopg import AsyncConnection, AsyncCursor, AsyncTransaction, Connection, Cursor
lazy from psycopg.adapt import PyFormat
lazy from psycopg.rows import BaseRowFactory, class_row, scalar_row
lazy from psycopg.types.json import Json, Jsonb
from zirbana._message import mismatch
from zirbana._protocol import PROTOCOL
from zirbana._termination import termination
from zirbana.connections import Queue, QueueReceiver, QueueSender, Receiver, Sender, Stream
from zirbana.engine import Engine
lazy from zirbana.operations import JsonValue

# --- [VALUES] ---------------------------------------------------------------------------

_SCOPE: Final[ContextVar[tuple[_Attempt, int | None] | None]] = ContextVar("scope", default=None)

# --- [TYPES] ----------------------------------------------------------------------------

# --- [ALIASES]

type EffectOutcome[Result] = EffectApplied[Result] | EffectUnknown
type Handler[Message = object] = Callable[[Job[Message]], Awaitable[Retry | Failed | None]]
type _Dispatch[Value] = Callable[[str], Awaitable[EffectOutcome[Value]]]
type _Lookup[Value] = Callable[[str, str | None], Awaitable[EffectOutcome[Value] | Literal["absent"]]]

type _Action = Mapping[Literal["open", "record"], Mapping[str, object]] | Literal["prepare", "read"]
type _Answer = _Opened | _Recorded
type _Operation = Mapping[Literal["step", "effect", "sleep", "wait"], Mapping[str, object]] | Literal["completion"]

# --- [PROTOCOL]


class _Reservation(TypedDict):
    key: str
    unknown: bool
    receipt: NotRequired[str]


class _Opened(TypedDict, closed=True):
    opened: _Reservation


class _Recorded(TypedDict, closed=True):
    recorded: JsonValue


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


@dataclass(eq=False)
class EffectUnknownError(RuntimeError):
    """An outside effect whose outcome its supplier could not confirm, with its reservation key and any receipt."""

    key: str
    receipt: str | None = None

    @override
    def __str__(self) -> str:
        """Name the effect to look up at its supplier."""
        return f"The outcome of effect {self.key} is unknown" + ("" if self.receipt is None else f", receipt {self.receipt}")


@dataclass(eq=False)
class CommitUnknownError(RuntimeError):
    """A transaction that lost its commit reply and could not be read back."""

    job: str
    delivery: str

    @override
    def __str__(self) -> str:
        """Name the job and delivery whose outcome to look up."""
        return f"The transaction of job {self.job}, delivery {self.delivery}, may have committed"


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
        async def record(call: _Call, _: _Reservation) -> _Answer:
            return await call.ask({"record": {"result": await effect()}})

        return await _perform(self, {"step": {"name": name}}, record, decode)

    @overload
    async def step_external[Value](self, name: str, lookup: _Lookup[Value], effect: _Dispatch[Value], /) -> JsonValue: ...
    @overload
    async def step_external[Value, Result](self, name: str, lookup: _Lookup[Value], effect: _Dispatch[Value], /, *, decode: Callable[[JsonValue], Result]) -> Result: ...
    async def step_external[Value](self, name: str, lookup: _Lookup[Value], effect: _Dispatch[Value], /, *, decode: Callable[[JsonValue], object] | None = None) -> object:
        """Look up an uncertain request by key and receipt. A draining worker or an attempt past its timeout records a result and sends no other request."""
        async def resolve(call: _Call, reservation: _Reservation) -> _Answer:
            key, saved = reservation["key"], reservation.get("receipt")
            outcome = await _certain(partial(lookup, key, saved), key, saved) if reservation["unknown"] else "absent"
            if outcome == "absent":
                await call.ask("prepare")
                outcome = await _certain(partial(effect, key), key, saved)
            record, fault = _recordable(outcome)
            answer = await _certain(lambda: call.ask({"record": record}), key, saved if outcome.receipt is None else outcome.receipt)
            if "opened" in answer:
                raise EffectUnknownError(key, answer["opened"].get("receipt")) from fault
            return answer

        return await _perform(self, {"effect": {"name": name}}, resolve, decode)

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
        async def record(call: _Call, reservation: _Reservation) -> _Answer:
            async def update(cursor: AsyncCursor[Any]) -> None:
                value = await effect(connection)
                await call.ask("prepare")
                await cursor.execute("SELECT jobs.finish_step(%s::uuid, %s::uuid, %s::uuid, %s::jsonb) IS NOT NULL", (self.id, self.delivery, reservation["key"], Jsonb(value)))

            answer = await call.transact(connection, update) or await call.ask("read")
            if "recorded" not in answer:
                raise CommitUnknownError(self.id, self.delivery)
            return answer

        return await _perform(self, {"step": {"name": name}}, record, decode)

    async def complete_in_transaction[Database: AsyncConnection[Any]](self, connection: Database, effect: Callable[[Database], Awaitable[object]], /) -> None:
        """Commit a delivery's completion and the effect's writes on an idle connection to the job's database."""
        with _call(self) as call:
            async def update(cursor: AsyncCursor[Any]) -> None:
                await effect(connection)
                if not await anext(await cursor.execute("SELECT jobs.complete(%s::uuid, %s::uuid)", (self.id, self.delivery))):
                    raise RuntimeError(f"An earlier transaction already completed job {self.id}")

            await call.open("completion")
            await call.transact(connection, update)

    async def sleep(self, duration: timedelta, /) -> None:
        """Suspend the job once the steps before are recorded. This attempt is cancelled, and one after the duration passes the sleep."""
        await _suspend(self, {"sleep": {"duration": _duration(duration)}})

    async def wait(self, name: str, /, *, timeout: timedelta) -> Any:
        """Suspend the job as `sleep` does, until its queue receives a signal of this name.

        Returns:
            Payload of the signal.

        Raises:
            TimeoutError: If no signal arrived in time.
        """
        match await _suspend(self, {"wait": {"name": name, "timeout": _duration(timeout)}}):
            case {"signal": payload}:
                return payload
            case _:
                raise TimeoutError(f"No signal {name} arrived within {timeout}")


# --- [ATTEMPTS]


class _Attempt:
    """A delivery in its handler's task, and its calls to the engine."""

    def __init__(self, job: Job[Any], write: Callable[[object], None]) -> None:
        self.job = job
        self.write = write
        self.requests = count(1)
        self.replies: dict[int, asyncio.Future[Mapping[str, Any]]] = {}
        self.tasks: list[asyncio.Task[Any]] = []
        self.idle = asyncio.Event()
        self.cancellation: str | None = None
        self.is_revoked = False

    async def run(self, handler: Handler[Any], /) -> None:
        """Send the outcome of the delivery once its last call has ended."""
        task = cast("asyncio.Task[None]", asyncio.current_task())
        if "opentelemetry.trace" in sys.modules:
            context = import_module("opentelemetry.context")
            context.attach(import_module("opentelemetry.propagate").extract(self.job.headers, context.Context()))
        try:
            with _SCOPE.set((self, None)), self.enter():
                outcome = await handler(self.job)
        except (Exception, BaseExceptionGroup, asyncio.CancelledError) as failure:
            is_cancelled = isinstance(failure, asyncio.CancelledError) and task.cancelling()
            outcome = Retry(reason=None if is_cancelled else _explained(failure))
            if not is_cancelled:
                logging.getLogger(__name__).exception("Job %s attempt %s failed", self.job.id, self.job.attempt)
        task.uncancel()
        await self.idle.wait()
        self.send("complete", outcome=_settlement(outcome))

    def send(self, kind: Literal["call", "end", "complete"], /, **fields: object) -> None:
        """Tell the engine about the delivery, as long as it holds the lease."""
        if not self.is_revoked:
            self.write({kind: {"delivery": self.job.delivery, **fields}})

    @contextmanager
    def enter(self) -> Generator[None]:
        """Keep the attempt open for the current task, which a cancellation reaches until it leaves."""
        if self.idle.is_set():
            raise RuntimeError(f"Job {self.job.id} already ended")
        task = cast("asyncio.Task[Any]", asyncio.current_task())
        self.tasks.append(task)
        try:
            yield
        finally:
            self.tasks.remove(task)
            if not self.tasks:
                self.idle.set()

    def active(self) -> None:
        """Stop an attempt that lost its lease before it can start another effect."""
        if self.is_revoked:
            raise asyncio.CancelledError(self.cancellation)

    def cancel(self, reason: str, /) -> None:
        """Cancel the handler and its calls once, so that a second reason leaves their cleanup alone."""
        if self.cancellation is None:
            self.cancellation = reason
            for task in set(self.tasks):
                task.cancel(reason)

    def revoke(self, reason: str, /) -> None:
        """End the attempt with its lease, and every call that still waits for an answer."""
        self.is_revoked = True
        self.cancel(reason)
        for waiting in self.replies.values():
            waiting.cancel(self.cancellation)


@dataclass(slots=True, frozen=True)
class _Call:
    """One operation of an attempt, from its opening to its end."""

    attempt: _Attempt
    request: int
    within: int | None

    async def ask(self, action: _Action, /) -> _Answer:
        """Return the engine's answer, or raise its refusal."""
        attempt = self.attempt
        attempt.active()
        waiting = attempt.replies[self.request] = asyncio.Future[Mapping[str, Any]]()
        try:
            attempt.send("call", request=self.request, action=action)
            reply = await waiting
        finally:
            del attempt.replies[self.request]
        attempt.active()
        match reply:
            case {"reason": str(refusal)}:
                raise RuntimeError(refusal)
            case _:
                return cast("_Answer", reply["value"])

    async def open(self, operation: _Operation, /) -> _Answer:
        """Open an operation inside the step whose effect asks for it."""
        return await self.ask({"open": {**_present(within=self.within), "operation": operation}})

    def recorded(self, answer: _Answer, /) -> JsonValue:
        """Return the value of an answer that ends the operation."""
        if "recorded" not in answer:
            raise RuntimeError(f"Request {self.request} of job {self.attempt.job.id} has no recorded result")
        return answer["recorded"]

    async def transact(self, connection: AsyncConnection[Any], update: Callable[[AsyncCursor[Any]], Awaitable[None]], /) -> _Answer | None:
        """Join the job and app writes. A commit whose reply was lost is read back and returned, or its failure raised."""
        job, commit = self.attempt.job, AsyncExitStack[bool | None]()
        async with AsyncExitStack[bool | None]() as scope:
            transaction = await scope.enter_async_context(connection.transaction())
            if transaction.savepoint_name not in {None, ""}:
                raise RuntimeError("A job transaction starts on an idle connection")
            async with connection.cursor(row_factory=scalar_row) as cursor:
                await cursor.execute("SELECT jobs.open_operation(%s::uuid, %s::uuid)", (job.id, job.delivery))
                self.attempt.active()
                await update(cursor)
            self.attempt.active()
            commit = scope.pop_all()
        try:
            await commit.aclose()
        except (Exception, asyncio.CancelledError) as lost:
            if (_state(lost) or "08")[:2] not in {"08", "57", "58", "XX"}:
                raise
            try:
                answer = await self.ask("read")
            except (RuntimeError, asyncio.CancelledError) as cause:
                raise CommitUnknownError(job.id, job.delivery) from BaseExceptionGroup("Commit and recovery failed", [lost, cause])
            if "recorded" not in answer:
                raise
            if isinstance(lost, asyncio.CancelledError) and (task := asyncio.current_task()):
                task.uncancel()
                task.cancel(*lost.args)
            return answer
        if transaction.status is not AsyncTransaction.Status.COMMITTED:
            raise RuntimeError(f"Transaction of job {job.id} did not commit")
        return None


# --- [OPERATIONS] -----------------------------------------------------------------------

# --- [WORKFLOWS]


@contextmanager
def _call(job: Job[Any], /) -> Generator[_Call]:
    """Give a workflow call its number, keep its attempt open until it ends, and tell the engine how it ended."""
    attempt, within = _SCOPE.get() or (None, None)
    if attempt is None or attempt.job.delivery != job.delivery:
        raise RuntimeError(f"Job {job.id} can only be suspended or take a step in its own handler")
    attempt.active()
    with attempt.enter():
        call = _Call(attempt, next(attempt.requests), within)
        try:
            yield call
        except BaseException as failure:
            attempt.send("end", request=call.request, failure=_failure(failure))
            raise
        attempt.send("end", request=call.request)


async def _perform(
    job: Job[Any], operation: _Operation, effect: Callable[[_Call, _Reservation], Awaitable[_Answer]], decode: Callable[[JsonValue], object] | None, /,
) -> object:
    """Return the recorded result of a step, or run its effect and record one."""
    with _call(job) as call:
        answer = await call.open(operation)
        if "opened" in answer:
            with _SCOPE.set((call.attempt, call.request)):
                answer = await effect(call, answer["opened"])
        recorded = call.recorded(answer)
        return recorded if decode is None else decode(recorded)


async def _suspend(job: Job[Any], operation: _Operation, /) -> JsonValue:
    """Pass a sleep or a wait that is over. An open one cancels the attempt."""
    with _call(job) as call:
        return call.recorded(await call.open(operation))


async def _certain[Value](ask: Callable[[], Awaitable[Value]], key: str, receipt: str | None, /) -> Value:
    """Return what a supplier or the engine answers. A failure names the effect to look up."""
    try:
        return await ask()
    except (Exception, asyncio.CancelledError) as cause:
        raise EffectUnknownError(key, receipt) from cause


def _recordable[Result](outcome: EffectOutcome[Result], /) -> tuple[Mapping[str, object], Exception | None]:
    """Return what to record of a supplier's reply. A result that JSON cannot hold is left out and explained."""
    receipt = _present(receipt=outcome.receipt)
    match outcome:
        case EffectApplied(result):
            try:
                _line(result)
            except (TypeError, ValueError, OverflowError, RecursionError) as fault:
                return receipt, fault
            return {"result": result, **receipt}, None
        case EffectUnknown():
            return receipt, None


# --- [SENDS]


def _select[Row](connection: Connection[Any] | AsyncConnection[Any], rows: BaseRowFactory[Row], call: LiteralString, *values: object) -> Row | Coroutine[Any, Any, Row]:
    """Return the row of a call, or a coroutine for it from an asynchronous connection."""
    if isinstance(connection, Connection):
        return next(Cursor(connection, row_factory=rows).execute(call, values))

    async def selected() -> Row:
        return await anext(await AsyncCursor(connection, row_factory=rows).execute(call, values))

    return selected()


def _written(connection: Connection[Any] | AsyncConnection[Any], name: str, payload: object, message: Mapping[str, Any] | None = None, /) -> str:
    """Write a payload as its connection does. A number that JSON cannot hold is refused, and so is what a declared schema does not admit."""
    def refuse(constant: str) -> Never:
        raise ValueError(f"Cannot send to {name}: JSON holds no {constant}")

    dumper = connection.adapters.get_dumper(Json, PyFormat.TEXT)(Json)
    written = bytes(dumper.dump(Json(payload)) or b"").decode()
    decoded = json.loads(written, parse_constant=refuse)
    if message is not None and (refusal := mismatch(message, message, decoded)) is not None:
        raise ValueError(f"Cannot send to {name}: {refusal}")
    return written


@overload
def send[Message](connection: Connection[Any], queue: Sender[Message], payload: Message, /, **options: Unpack[_SendOptions]) -> SendReceipt: ...
@overload
def send[Message](connection: AsyncConnection[Any], queue: Sender[Message], payload: Message, /, **options: Unpack[_SendOptions]) -> Coroutine[Any, Any, SendReceipt]: ...
def send[Message](connection: Connection[Any] | AsyncConnection[Any], queue: Sender[Message], payload: Message, /, **options: Unpack[_SendOptions]) -> object:
    """Send a job or a record in the caller's transaction, awaited on an asynchronous connection. A payload that JSON or the declared schema does not admit raises `ValueError` before."""
    written = _written(connection, queue.name, payload, queue.message)
    traced: dict[str, str] = {}
    if "opentelemetry.trace" in sys.modules:
        import_module("opentelemetry.propagate").inject(traced)
    call = "SELECT jobs.send(%s::text, %s::json, %s::text, %s::interval, %s::jsonb, %s::interval)::text AS id"
    return _select(connection, class_row(SendReceipt), call, queue.name, written, options.get("key"), options.get("delay"), Jsonb({**traced, **options.get("headers", {})}), options.get("key_retention"))


@overload
def signal(connection: Connection[Any], queue: Queue[Any] | QueueSender[Any] | QueueReceiver[Any], name: str, payload: object = None, /) -> int: ...
@overload
def signal(connection: AsyncConnection[Any], queue: Queue[Any] | QueueSender[Any] | QueueReceiver[Any], name: str, payload: object = None, /) -> Coroutine[Any, Any, int]: ...
def signal(connection: Connection[Any] | AsyncConnection[Any], queue: Queue[Any] | QueueSender[Any] | QueueReceiver[Any], name: str, payload: object = None, /) -> object:
    """Signal the jobs of a queue that wait for this name, now or later, in the transaction of the caller's connection. The first signal of a name stands.

    Returns:
        Number of waiting jobs that resume. A queue in another database counts none.
    """
    return _select(connection, scalar_row, "SELECT jobs.signal(%s::text, %s::text, %s::json)", queue.name, name, _written(connection, queue.name, payload))


# --- [WORKER_PROTOCOL]


def _present(**fields: object) -> dict[str, object]:
    return {name: value for name, value in fields.items() if value is not None}


def _settlement(outcome: Retry | Failed | None, /) -> object:
    match outcome:
        case Failed(reason):
            return {"failed": _present(reason=_text(reason))}
        case Retry(delay, reason):
            return {"retry": _present(delay=_duration(delay), reason=_text(reason))}
        case None:
            return "completed"


def _failure(failure: BaseException, /) -> dict[str, object]:
    """Tell the engine why a call failed, with the state of the statement that a changed workflow is known by."""
    reason = None if isinstance(failure, asyncio.CancelledError) else _text(_explained(failure))
    return _present(reason=reason, code=_state(failure))


def _state(failure: BaseException, /) -> str | None:
    """Return the state of a refused statement, also under the error that an app or its driver wraps it in."""
    match getattr(failure, "sqlstate", None):
        case str(state):
            return state
        case _:
            cause = failure.__cause__ or (None if failure.__suppress_context__ else failure.__context__)
            grouped = failure.exceptions if isinstance(failure, BaseExceptionGroup) else ()
            return next(filter(None, map(_state, filter(None, (*grouped, cause)))), None)


def _line(message: object, default: Callable[[Any], object] | None = None, /) -> bytes:
    return json.dumps(message, allow_nan=False, ensure_ascii=False, default=default).encode() + b"\n"


def _duration(value: timedelta | None, /) -> str | None:
    return None if value is None else f"{value // timedelta.resolution}us"


def _explained(failure: BaseException, /) -> str:
    return "".join(format_exception_only(failure, show_group=True)).strip()


def _text(value: str | None, /) -> str | None:
    return None if value is None else value.encode(errors="backslashreplace").decode()


# --- [WORKERS]


class _Worker:
    """An engine that leases jobs for this program, and the attempts it has handed out."""

    def __init__(self, child: Process) -> None:
        self.child = child
        self.reader, self.writer = cast("tuple[asyncio.StreamReader, asyncio.StreamWriter]", (child.stdout, child.stdin))
        self.attempts: dict[str, _Attempt] = {}
        self.is_killed = False

    def write(self, message: object, /) -> None:
        """Send a line, unless the engine has gone."""
        if not self.writer.is_closing():
            self.writer.write(_line(message))

    def kill(self) -> None:
        """End the engine now, which takes every delivery from its handler."""
        self.is_killed = True
        if self.child.returncode is None:
            self.child.kill()

    async def serve(self, name: str, opening: bytes, handler: Handler[Any], requested: asyncio.Event, /) -> None:
        """Run a handler for each delivery until the engine has ended and no handler is left."""
        async def stop() -> None:
            await requested.wait()
            self.write("shutdown")

        try:
            self.writer.write(opening)
            async with asyncio.TaskGroup() as stopping:
                stopping.create_task(stop())
                async with asyncio.TaskGroup() as handlers:
                    ended = await self.read(handler, handlers)
                stopping.cancel()
        finally:
            await self.child.communicate()
        status, fault = self.child.returncode, ended if isinstance(ended, Exception) else None
        is_expected = (ended, status) == ("shutdown", 0) or (self.is_killed and status == -SIGKILL)
        if fault is not None or not is_expected:
            raise RuntimeError(f"The worker of {name} exited with status {status}. The engine ended as {ended!r}") from fault

    async def read(self, handler: Handler[Any], handlers: asyncio.TaskGroup, /) -> Literal["shutdown", "lost"] | Exception:
        """Hand each line of the engine to its attempt. Return how the engine ended, and end the attempts that are left."""
        ended: Literal["shutdown", "lost"] = "lost"
        try:
            while line := await self.reader.readline():
                message = json.loads(line) if line.endswith(b"\n") else None
                if message == "shutdown":
                    ended = "shutdown"
                    break
                self.react(message, handler, handlers)
        except (TypeError, ValueError) as fault:
            self.kill()
            return fault
        finally:
            for attempt in self.attempts.values():
                attempt.revoke(ended)
        return ended

    def react(self, message: Any, handler: Handler[Any], handlers: asyncio.TaskGroup, /) -> None:
        """Start a handler, or answer or cancel one that runs."""
        match message:
            case {"work": {"enqueued": str(enqueued), **delivered}}:
                handlers.create_task(self.handle(_Attempt(Job(**delivered, enqueued=datetime.fromisoformat(enqueued)), self.write), handler), eager_start=True)
            case {"answer": {"delivery": token, "request": request} as reply} | {"refused": {"delivery": token, "request": request} as reply}:
                if (attempt := self.attempts.get(token)) and (waiting := attempt.replies.get(request)) and not waiting.done():
                    waiting.set_result(reply)
            case {"cancel": {"delivery": token, "reason": reason}}:
                if attempt := self.attempts.get(token):
                    attempt.cancel(reason)
            case {"revoke": {"delivery": token, "reason": reason}}:
                if attempt := self.attempts.get(token):
                    attempt.revoke(reason)
            case _:
                raise ValueError(f"The engine wrote {message!r}, which is no line of the worker protocol")

    async def handle(self, attempt: _Attempt, handler: Handler[Any], /) -> None:
        """Know an attempt by its delivery while its handler runs."""
        self.attempts[attempt.job.delivery] = attempt
        try:
            await attempt.run(handler)
        finally:
            del self.attempts[attempt.job.delivery]


async def _drain(work: Coroutine[Any, Any, None], *responses: Callable[[], None]) -> None:
    """Outlast the caller's cancellation. Each request gets the next response, and the last is raised once the work has ended."""
    owner = cast("asyncio.Task[Any]", asyncio.current_task())
    serving, remaining, requests, cancelled = asyncio.create_task(work, eager_start=True), iter(responses), owner.cancelling(), None
    while not serving.done():
        try:
            await asyncio.wait((serving,))
        except asyncio.CancelledError as latest:
            cancelled = latest
            for respond in islice(remaining, owner.cancelling() - requests):
                respond()
            requests = owner.cancelling()
    if cancelled is not None:
        raise cancelled from None if serving.cancelled() else serving.exception()
    serving.result()


async def _run[Message](source: Receiver[Message] | Stream[Message], handler: Handler[Message], options: WorkerOptions, /, schedules: Sequence[Schedule] = (), **group: object) -> None:
    """Serve until a request to stop. The first cancellation of the caller drains the worker, and the second kills its engine."""
    shutdown = options.get("shutdown")
    settings = {"message": source.message, "timeout": options.get("handler_timeout"), "grace_period": options.get("grace"), "retry": options.get("retry"), "version": options.get("version"), "schedules": tuple(schedules) or None}
    opening = {
        "protocol": PROTOCOL,
        "source": {"url": source.url, "pool_url": source.pool_url, "name": source.name, **group},
        "slots": options.get("slots", 1),
        "worker": _present(**settings),
    }
    with termination() if shutdown is None else nullcontext(shutdown) as requested:
        if requested.is_set():
            return
        first = _line(opening, _duration)
        child = await (options.get("engine") or Engine()).start_async("internal", "work", stdin=PIPE, stdout=PIPE, limit=sys.maxsize)
        worker = _Worker(child)
        await _drain(worker.serve(source.name, first, handler, requested), partial(worker.write, "shutdown"), worker.kill)


async def work[Message](queue: Receiver[Message], handler: Handler[Message], /, *, schedules: Sequence[Schedule] = (), **options: Unpack[WorkerOptions]) -> None:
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

__all__ = ["CommitUnknownError", "EffectApplied", "EffectOutcome", "EffectUnknown", "EffectUnknownError", "Failed", "Handler", "Job", "Retry", "RetryPolicy", "Schedule", "SendReceipt", "WorkerOptions", "send", "signal", "subscribe", "work"]
