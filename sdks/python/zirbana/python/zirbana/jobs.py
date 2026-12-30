"""Send PostgreSQL jobs in the application's transaction, handle the jobs of a queue or the records of a stream, and read a stream live."""

import asyncio
from collections.abc import Awaitable, Callable, Coroutine, Mapping, Sequence
from contextlib import AsyncExitStack, nullcontext
from dataclasses import dataclass, field
from datetime import datetime, timedelta
from functools import lru_cache, partial
from hashlib import md5
import json
import os
import sys
from typing import Any, cast, Literal, Never, overload, override, Required, TypedDict, Unpack
from uuid import UUID
lazy from jsonschema_rs import Draft202012, JsonTextValidator, ValidationError
lazy from opentelemetry import context, propagate
lazy from psycopg import AsyncConnection, AsyncTransaction, Connection
lazy from psycopg.adapt import PyFormat
lazy from psycopg.types.json import Json, Jsonb
from zirbana._psycopg import Database, finished, scalar
from zirbana._termination import termination
from zirbana._worker import Attempt, Call, encodable, lease, line, present, SCOPE, Scope, state
from zirbana.connections import Queue, QueueReceiver, QueueSender, Receiver, Sender, Stream
from zirbana.engine import Engine
lazy from zirbana._protocol import Answer, CancellationReason, Group, Operation, Outcome, PROTOCOL, Reservation, WorkerOrigin
lazy from zirbana._streams import Gap, Keepalive, Records, records, stream_cursor, StreamItem, StreamRecord
lazy from zirbana.operations import JsonValue

# --- [TYPES] ----------------------------------------------------------------------------

type EffectOutcome[Result] = EffectApplied[Result] | EffectUnknown
type Handler[Message = object] = Callable[[Job[Message]], Awaitable[Retry | Failed | None]]
type _Dispatch[Value] = Callable[[str], Awaitable[EffectOutcome[Value]]]
type _Lookup[Value] = Callable[[str, str | None], Awaitable[EffectOutcome[Value] | Literal["absent"]]]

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
    """Set how handlers run. `slots` of them run at once, `timeout` ends an attempt, and `grace_period` is the time a drain or a timeout leaves it. Without `shutdown`, SIGTERM drains, also where the program handles it itself."""

    engine: Engine | None
    shutdown: asyncio.Event | None
    slots: int
    timeout: timedelta | None
    grace_period: timedelta | None
    retry: RetryPolicy | None
    version: str | None


class _SendOptions(TypedDict, total=False, closed=True):
    key: str | None
    key_retention: timedelta | None
    delay: timedelta | None
    deadline: timedelta | None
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
class Steps[Message = object]:
    """One attempt at a job of a queue or a record of a stream, as the effect of a step sees it. It takes steps of its own, and cannot suspend or complete the job."""

    id: str
    delivery: str = field(repr=False)
    attempt: int
    enqueued: datetime
    deadline: datetime | None = None
    """Instant at which the job ends as a dead letter, whatever its attempts, sleeps and waits are doing."""
    position: int | None = None
    """Place of a record in its stream. A job has none."""
    headers: Mapping[str, str] = field(repr=False)
    payload: Message = field(repr=False)

    @property
    def cancellation(self) -> CancellationReason | None:
        """Why the running attempt was cancelled: `timeout` of the attempt, `expired` deadline of the job, `shutdown`, `lost` lease or `suspended` job."""
        return None if (scope := SCOPE.get()) is None else scope.attempt.cancellation

    def idempotency_key(self, name: str, /) -> str:
        """Return the same key for this name across all steps and attempts of the job."""
        return str(UUID(bytes=md5(f"{self.id}/key:{name}".encode(), usedforsecurity=False).digest()))

    @overload
    async def step(self, name: str, effect: Callable[[Steps[Message]], Awaitable[object]], /) -> JsonValue: ...
    @overload
    async def step[Result](self, name: str, effect: Callable[[Steps[Message]], Awaitable[object]], /, *, decode: Callable[[JsonValue], Result]) -> Result: ...
    async def step(self, name: str, effect: Callable[[Steps[Message]], Awaitable[object]], /, *, decode: Callable[[JsonValue], object] | None = None) -> object:
        """Return the recorded JSON or decode it on every attempt. A lost attempt can repeat an effect whose result it did not record."""

        async def record(call: Call, _: Reservation) -> Answer:
            return await call.ask({"record": {"result": cast("JsonValue", await effect(self))}})

        return await _perform(self, {"step": {"name": name}}, record, decode)

    @overload
    async def step_external[Value](self, name: str, lookup: _Lookup[Value], effect: _Dispatch[Value], /) -> JsonValue: ...
    @overload
    async def step_external[Value, Result](self, name: str, lookup: _Lookup[Value], effect: _Dispatch[Value], /, *, decode: Callable[[JsonValue], Result]) -> Result: ...
    async def step_external[Value](self, name: str, lookup: _Lookup[Value], effect: _Dispatch[Value], /, *, decode: Callable[[JsonValue], object] | None = None) -> object:
        """Look up an uncertain request by key and receipt. A draining worker or an attempt past its timeout records a result and sends no other request."""

        async def resolve(call: Call, reservation: Reservation) -> Answer:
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
    async def step_in_transaction[App: AsyncConnection[Any]](self, name: str, connection: App, effect: Callable[[Steps[Message], App], Awaitable[object]], /) -> JsonValue: ...
    @overload
    async def step_in_transaction[App: AsyncConnection[Any], Result](
        self, name: str, connection: App, effect: Callable[[Steps[Message], App], Awaitable[object]], /, *, decode: Callable[[JsonValue], Result]
    ) -> Result: ...
    async def step_in_transaction[App: AsyncConnection[Any]](
        self, name: str, connection: App, effect: Callable[[Steps[Message], App], Awaitable[object]], /, *, decode: Callable[[JsonValue], object] | None = None
    ) -> object:
        """Commit a recorded step together with the effect's writes on an idle connection to the job's database."""

        async def record(call: Call, reservation: Reservation) -> Answer:
            async def update() -> None:
                result = Jsonb(await effect(self, connection))
                await call.ask("prepare")
                await scalar(connection, t"SELECT jobs.finish_step({self.id}::uuid, {self.delivery}::uuid, {reservation['key']}::uuid, {result}) IS NOT NULL")

            answer = await _commit(call, connection, update) or await call.ask("read")
            if "recorded" not in answer:
                raise CommitUnknownError(self.id, self.delivery)
            return answer

        return await _perform(self, {"step": {"name": name}}, record, decode)


@dataclass(frozen=True, slots=True, kw_only=True)
class Job[Message = object](Steps[Message]):
    """One attempt at a job of a queue or a record of a stream, as its handler sees it."""

    async def sleep(self, duration: timedelta, /) -> None:
        """Suspend the job once the steps before are recorded. This attempt is cancelled, and one after the duration passes the sleep."""
        await _suspend(self, {"sleep": {"duration": _duration(duration)}})

    async def wait(self, name: str, /, *, timeout: timedelta) -> JsonValue:
        """Suspend the job as `sleep` does, until its queue receives a signal of this name.

        Returns:
            Payload of the signal.

        Raises:
            TimeoutError: If no signal arrived in time.
        """
        match await _suspend(self, {"wait": {"name": name, "timeout": _duration(timeout)}}):
            case {"signal": payload}:
                return cast("JsonValue", payload)
            case _:
                raise TimeoutError(f"No signal {name} arrived within {timeout}")

    async def complete_in_transaction[App: AsyncConnection[Any]](self, connection: App, effect: Callable[[App], Awaitable[object]], /) -> None:
        """Commit a delivery's completion and the effect's writes on an idle connection to the job's database. Nothing of the job runs after it."""
        scope = _scope(self)
        with scope.attempt.call(scope.within) as call:

            async def update() -> None:
                await effect(connection)
                if not await scalar(connection, t"SELECT jobs.complete({self.id}::uuid, {self.delivery}::uuid)"):
                    raise RuntimeError(f"An earlier transaction already completed job {self.id}")

            await call.open("completion")
            await _commit(call, connection, update)


# --- [OPERATIONS] -----------------------------------------------------------------------

# --- [WORKFLOWS]


def _scope(job: Steps[Any], /) -> Scope:
    """Return the attempt and the step around a call. The engine decides what may run there, as a pause may not inside a step."""
    if (scope := SCOPE.get()) is None or scope.attempt.envelope["delivery"] != job.delivery:
        raise RuntimeError(f"Job {job.id} can only be suspended or take a step in its own handler")
    return scope


async def _perform(job: Steps[Any], operation: Operation, effect: Callable[[Call, Reservation], Awaitable[Answer]], decode: Callable[[JsonValue], object] | None, /) -> object:
    """Return the recorded result of a step, or run its effect and record one."""
    scope = _scope(job)
    with scope.attempt.call(scope.within) as call:
        answer = await call.open(operation)
        if "opened" in answer:
            with SCOPE.set(Scope(call.attempt, call.request)):
                answer = await effect(call, answer["opened"])
        recorded = call.recorded(answer)
        return recorded if decode is None else decode(recorded)


async def _suspend(job: Job[Any], operation: Operation, /) -> JsonValue:
    """Pass a sleep or a wait that is over. An open one cancels the attempt."""
    scope = _scope(job)
    with scope.attempt.call(scope.within) as call:
        return call.recorded(await call.open(operation))


async def _certain[Value](ask: Callable[[], Awaitable[Value]], key: str, receipt: str | None, /) -> Value:
    """Return what a supplier or the engine answers. A failure names the effect to look up."""
    try:
        return await ask()
    except (Exception, asyncio.CancelledError) as cause:
        raise EffectUnknownError(key, receipt) from cause


def _recordable[Value](outcome: EffectOutcome[Value], /) -> tuple[Any, Exception | None]:
    """Return what to record of a supplier's reply. A result that JSON cannot hold is left out and explained."""
    receipt = present(receipt=outcome.receipt)
    match outcome:
        case EffectApplied(result):
            try:
                line(result)
            except (TypeError, ValueError, OverflowError, RecursionError) as fault:
                return receipt, fault
            return {"result": result, **receipt}, None
        case EffectUnknown():
            return receipt, None


# --- [TRANSACTIONS]


async def _commit(call: Call, connection: AsyncConnection[Any], update: Callable[[], Awaitable[None]], /) -> Answer | None:
    """Join the job and app writes. A commit whose reply was lost is read back and returned, or its failure raised."""
    envelope, commit = call.attempt.envelope, AsyncExitStack[bool | None]()
    job, delivery = envelope["id"], envelope["delivery"]
    async with AsyncExitStack[bool | None]() as scope:
        transaction = await scope.enter_async_context(connection.transaction())
        if transaction.savepoint_name not in {None, ""}:
            raise RuntimeError("A job transaction starts on an idle connection")
        await scalar(connection, t"SELECT jobs.open_operation({job}::uuid, {delivery}::uuid)")
        call.attempt.proceed()
        await update()
        call.attempt.proceed()
        commit = scope.pop_all()
    try:
        await commit.aclose()
    except (Exception, asyncio.CancelledError) as lost:
        if (state(lost) or "08")[:2] not in {"08", "57", "58", "XX"}:
            raise
        try:
            answer = await call.ask("read")
        except (RuntimeError, asyncio.CancelledError) as cause:
            raise CommitUnknownError(job, delivery) from BaseExceptionGroup("Commit and recovery failed", [lost, cause])
        if "recorded" not in answer:
            raise
        if isinstance(lost, asyncio.CancelledError) and (task := asyncio.current_task()):
            task.uncancel()
            task.cancel(*lost.args)
        return answer
    if transaction.status is not AsyncTransaction.Status.COMMITTED:
        raise RuntimeError(f"Transaction of job {job} did not commit")
    return None


# --- [SENDS]


@lru_cache
def _validator(schema: str, /) -> JsonTextValidator:
    return JsonTextValidator(schema, draft=Draft202012, mask="[redacted]", offline=True)


def _written(connection: Database, name: str, payload: object, message: Mapping[str, Any] | None = None, /) -> str:
    """Write a payload as its connection does. A number that JSON cannot hold is refused, and so is what a declared schema does not admit."""

    def refuse(constant: str) -> Never:
        raise ValueError(f"Cannot send to {name}: JSON holds no {constant}")

    dumper = connection.adapters.get_dumper(Json, PyFormat.TEXT)(Json)
    written = bytes(dumper.dump(Json(payload)) or b"").decode()
    json.loads(written, parse_constant=refuse)
    if message is not None:
        try:
            _validator(json.dumps(message)).validate(written)
        except ValidationError as mismatch:
            place = "".join(f"/{str(part).replace('~', '~0').replace('/', '~1')}" for part in mismatch.instance_path)
            raise ValueError(f"Cannot send to {name}: payload{place}: {mismatch.message}") from None
        except ValueError as unreadable:
            raise ValueError(f"Cannot send to {name}: payload: {unreadable}") from None
    return written


@overload
def send[Message](connection: Connection[Any], queue: Sender[Message], payload: Message, /, **options: Unpack[_SendOptions]) -> SendReceipt: ...
@overload
def send[Message](connection: AsyncConnection[Any], queue: Sender[Message], payload: Message, /, **options: Unpack[_SendOptions]) -> Coroutine[Any, Any, SendReceipt]: ...
def send[Message](connection: Database, queue: Sender[Message], payload: Message, /, **options: Unpack[_SendOptions]) -> object:
    """Send a job or a record in the caller's transaction, awaited on an asynchronous connection. A payload that JSON or the declared schema does not admit raises `ValueError` before.

    Args:
        connection: Connection whose transaction the job commits with.
        queue: Queue or stream to send to.
        payload: Message, which JSON can hold.
        **options: `key` to send a job once or to order records, `delay` before the first attempt, `deadline` over all attempts, delays and waits, and `headers`.

    Returns:
        ID of the job, or of the record or message that stands for it.
    """
    written = _written(connection, queue.name, payload, queue.message)
    sending = _send(connection, queue.name, written, options)
    return finished(sending) if isinstance(connection, Connection) else sending


async def _send(connection: Database, name: str, written: str, options: _SendOptions, /) -> SendReceipt:
    key, delay, retention, deadline = options.get("key"), options.get("delay"), options.get("key_retention"), options.get("deadline")
    headers = Jsonb(_traced(options.get("headers", {})))
    return SendReceipt(id=str(await scalar(connection, t"SELECT jobs.send({name}::text, {written}::json, {key}::text, {delay}::interval, {headers}, {retention}::interval, {deadline}::interval)")))


@overload
def signal(connection: Connection[Any], queue: Queue[Any] | QueueSender[Any] | QueueReceiver[Any], name: str, payload: object = None, /) -> int: ...
@overload
def signal(connection: AsyncConnection[Any], queue: Queue[Any] | QueueSender[Any] | QueueReceiver[Any], name: str, payload: object = None, /) -> Coroutine[Any, Any, int]: ...
def signal(connection: Database, queue: Queue[Any] | QueueSender[Any] | QueueReceiver[Any], name: str, payload: object = None, /) -> object:
    """Signal the jobs of a queue that wait for this name, now or later, in the transaction of the caller's connection. The first signal of a name stands.

    Returns:
        Number of waiting jobs that resume. A queue in another database counts none.
    """
    signalling = scalar(connection, t"SELECT jobs.signal({queue.name}::text, {name}::text, {_written(connection, queue.name, payload)}::json)")
    return finished(signalling) if isinstance(connection, Connection) else signalling


# --- [TRACES]


def _traced(headers: Mapping[str, str], /) -> dict[str, str]:
    """Return headers with the current trace of a program that uses OpenTelemetry."""
    trace = dict[str, str]()
    if "opentelemetry.trace" in sys.modules:
        propagate.inject(trace)
    return {**trace, **headers}


def _continue_trace(headers: Mapping[str, str], /) -> None:
    """Run the rest of this task in the trace of the sender, whose headers can have any case."""
    if "opentelemetry.trace" in sys.modules:
        context.attach(propagate.extract({name.lower(): value for name, value in headers.items()}, context.Context()))


# --- [WORKERS]


async def work[Message](queue: Receiver[Message], handler: Handler[Message], /, *, schedules: Sequence[Schedule] = (), **options: Unpack[WorkerOptions]) -> None:
    """Run a handler for each job of a queue until SIGTERM, `shutdown` or a cancellation drains the worker.

    A handler that returns nothing completes its job, and one that raises is retried. A drain starts no further job and leaves running handlers their grace period.
    Cancelling again kills the engine and waits for the cleanup of the handlers.
    """
    await _run(queue, handler, options, schedules)


async def subscribe[Message](stream: Stream[Message], name: str, handler: Handler[Message], /, *, from_: int | Literal["start", "end"] = "start", **options: Unpack[WorkerOptions]) -> None:
    """Run a handler for each record of a stream, as `work` does for a queue.

    Consumers with one name share the records, and each name gets all of them. A new name begins at `from_`, and a known one where it stopped.
    """
    await _run(stream, handler, options, group={"name": f"{stream.app}/{name}", "from": {"at": from_} if isinstance(from_, int) else from_})


async def _run[Message](source: Receiver[Message] | Stream[Message], handler: Handler[Message], options: WorkerOptions, /, schedules: Sequence[Schedule] = (), group: Group | None = None) -> None:
    retry, shutdown = options.get("retry"), options.get("shutdown")
    settings = present(
        message=source.message,
        timeout=_duration(options.get("timeout")),
        grace_period=_duration(options.get("grace_period")),
        retry=None if retry is None else {**retry, **present(initial=_duration(retry.get("initial")), cap=_duration(retry.get("cap")))},
        version=options.get("version"),
        origin=_origin(),
        replica=os.environ.get("ZIRBANA_REPLICA"),
        schedules=[*schedules] or None,
    )

    async def handle(attempt: Attempt) -> Outcome:
        _continue_trace(attempt.envelope["headers"])
        return _settlement(await handler(_job(attempt)))

    with termination() if shutdown is None else nullcontext(shutdown) as requested:
        await lease(
            options.get("engine") or Engine(),
            {"protocol": PROTOCOL, "source": {"url": source.url, "pool_url": source.pool_url, "name": source.name, **present(group=group)}, "worker": settings, **present(slots=options.get("slots"))},
            handle,
            requested,
        )


def _origin() -> WorkerOrigin | None:
    """Return the process and the release this program runs for, which a named environment states together."""
    match os.environ:
        case {"ZIRBANA_PROCESS": str(process), "ZIRBANA_RELEASE": str(release)}:
            return {"process": process, "release": release}
        case _:
            return None


def _job(attempt: Attempt, /) -> Job[Any]:
    envelope = attempt.envelope
    deadline = envelope.get("deadline")
    return Job(
        id=envelope["id"],
        delivery=envelope["delivery"],
        attempt=envelope["attempt"],
        position=envelope.get("position"),
        headers=envelope["headers"],
        payload=envelope["payload"],
        enqueued=datetime.fromisoformat(envelope["enqueued"]),
        deadline=None if deadline is None else datetime.fromisoformat(deadline),
    )


def _settlement(outcome: Retry | Failed | None, /) -> Outcome:
    match outcome:
        case Failed(reason):
            return {"failed": present(reason=None if reason is None else encodable(reason))}
        case Retry(delay, reason):
            return {"retry": present(delay=_duration(delay), reason=None if reason is None else encodable(reason))}
        case None:
            return "completed"


@overload
def _duration(value: timedelta, /) -> str: ...
@overload
def _duration(value: timedelta | None, /) -> str | None: ...
def _duration(value: timedelta | None, /) -> str | None:
    """Write a duration as whole microseconds."""
    return None if value is None else f"{value // timedelta.resolution}us"


# --- [EXPORTS] --------------------------------------------------------------------------

__all__ = [
    "CancellationReason",
    "CommitUnknownError",
    "EffectApplied",
    "EffectOutcome",
    "EffectUnknown",
    "EffectUnknownError",
    "Failed",
    "Gap",
    "Handler",
    "Job",
    "Keepalive",
    "Records",
    "Retry",
    "RetryPolicy",
    "Schedule",
    "SendReceipt",
    "Steps",
    "StreamItem",
    "StreamRecord",
    "WorkerOptions",
    "records",
    "send",
    "signal",
    "stream_cursor",
    "subscribe",
    "work",
]
