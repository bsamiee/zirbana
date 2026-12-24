"""Send PostgreSQL jobs in the application's transaction and run queue handlers."""

import asyncio
from asyncio.subprocess import PIPE, Process
from collections.abc import AsyncIterator, Awaitable, Callable, Mapping
from contextlib import suppress
from dataclasses import dataclass, field
from datetime import timedelta
import json
import logging
import signal
from typing import Literal, Protocol, TypedDict
lazy from psycopg import AsyncConnection
lazy from psycopg.rows import class_row
lazy from psycopg.types.json import Json, Jsonb
from zirbana.engine import Engine

# --- [TYPES] ----------------------------------------------------------------------------


class _Queue(Protocol):
    @property
    def store(self) -> str: ...

    @property
    def name(self) -> str: ...


class QueueProducer(_Queue, Protocol):
    """A declared PostgreSQL queue with sender access."""

    @property
    def role(self) -> Literal["sender", "private"]:
        """Access granted to the sending application."""
        ...


class QueueReceiver(_Queue, Protocol):
    """A declared queue with its lease and notification connections."""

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


class Retry(TypedDict, total=False):
    """Set the attempt limit and the bounds of its backoff."""

    attempts: int
    initial: timedelta
    cap: timedelta
    jitter: bool


@dataclass(frozen=True, slots=True, kw_only=True)
class SendReceipt:
    """The job or outbox ID assigned by the sending database."""

    id: str


@dataclass(frozen=True, slots=True, kw_only=True)
class Job:
    """One attempt yielded by the queue worker."""

    id: str
    delivery: str = field(repr=False)
    attempt: int
    enqueued: str
    headers: Mapping[str, str] = field(repr=False)
    payload: object = field(repr=False)


@dataclass(slots=True)
class _Running:
    job: Job
    task: asyncio.Task[bool]
    retry: bool = False

    def cancel(self, reason: str) -> None:
        if not self.retry:
            self.retry = True
            self.task.cancel(reason)

    def completion(self) -> dict[str, object]:
        completed = not self.retry and not self.task.cancelled() and self.task.result()
        return {"complete": {"id": self.job.id, "delivery": self.job.delivery, "outcome": "completed" if completed else {"retry": {"delay": None}}}}


# --- [OPERATIONS] -----------------------------------------------------------------------


async def send[Row](
    connection: AsyncConnection[Row],
    queue: QueueProducer,
    payload: object,
    /,
    *,
    key: str | None = None,
    delay: timedelta | None = None,
    headers: Mapping[str, str] = frozendict(),
) -> SendReceipt:
    """Insert a job or outbox entry using the caller's open connection."""
    if queue.store != "postgres" or queue.role not in {"sender", "private"}:
        raise ValueError(f"Queue {queue.name} needs PostgreSQL sender access")
    async with connection.cursor(row_factory=class_row(SendReceipt)) as cursor:
        await cursor.execute(
            "SELECT jobs.send(%s::text, %s::json, %s::text, %s::interval, %s::jsonb)::text AS id",
            (queue.name, Json(payload), key, delay, Jsonb(dict(headers), dumps=json.dumps)),
        )
        return await anext(cursor)


async def _write(pipe: asyncio.StreamWriter, message: Mapping[str, object]) -> None:
    with suppress(BrokenPipeError, ConnectionResetError):
        pipe.write(json.dumps(message, allow_nan=False).encode("utf-8") + b"\n")
        await pipe.drain()


async def _frames(pipe: asyncio.StreamReader) -> AsyncIterator[bytearray]:
    pending = bytearray()
    while block := await pipe.read(64 * 1024):
        *lines, tail = block.split(b"\n")
        for line in lines:
            pending.extend(line)
            yield pending
            pending = bytearray()
        pending.extend(tail)
    if pending:
        raise RuntimeError("The queue worker ended during a delivery message")


async def _handle(job: Job, handler: Callable[[Job], Awaitable[None]]) -> bool:
    try:
        await handler(job)
    except Exception:
        logging.getLogger(__name__).exception("Job %s attempt %s failed", job.id, job.attempt)
        return False
    return True


def _duration(value: timedelta) -> str:
    return f"{value // timedelta(microseconds=1)}us"


async def _drive(
    child: Process,
    handler: Callable[[Job], Awaitable[None]],
    options: Mapping[str, object],
    stops: tuple[asyncio.Event, ...],
    /,
) -> bool | None:
    writer, reader = child.stdin, child.stdout
    requested = {asyncio.create_task(stop.wait()) for stop in stops}
    stopping = requested
    following = None
    running: _Running | None = None
    acknowledged = None
    try:
        if writer is None or reader is None:
            raise RuntimeError("The queue worker has no pipes")
        if any(stop.is_set() for stop in stops):
            return None
        messages = _frames(reader)
        following = asyncio.ensure_future(anext(messages, None))
        await _write(writer, options)
        while True:
            tasks = tuple(filter(None, (following, running.task if running else None, *stopping)))
            ready, _ = await asyncio.wait(tasks, return_when=asyncio.FIRST_COMPLETED)
            if following in ready:
                frame = following.result()
                if frame is None:
                    acknowledged = False
                    break
                match json.loads(frame):
                    case "shutdown":
                        acknowledged = True
                        break
                    case {"work": delivered} if running is None:
                        job = Job(**delivered)
                        running = _Running(job, asyncio.create_task(_handle(job, handler)))
                    case {"cancel": {"id": identifier, "delivery": delivery, "reason": str(reason)}}:
                        if running is not None and (identifier, delivery) == (running.job.id, running.job.delivery):
                            running.cancel(reason)
                    case _:
                        raise RuntimeError("The queue worker sent an unexpected delivery message")
                following = asyncio.ensure_future(anext(messages, None))
            if stopping.intersection(ready):
                stopping = set()
                await _write(writer, {"shutdown": {}})
            if running is not None and running.task in ready:
                await _write(writer, running.completion())
                running = None
        return acknowledged
    finally:
        if acknowledged is None:
            with suppress(ProcessLookupError):
                child.kill()
        pending = (*requested, following) if following is not None else tuple(requested)
        for task in pending:
            task.cancel()
        if running is not None:
            running.cancel("shutdown" if acknowledged is True else "worker disconnected")
        await asyncio.gather(*pending, return_exceptions=True)
        try:
            await child.communicate()
        finally:
            if running is not None:
                await asyncio.gather(running.task, return_exceptions=True)


async def work(
    queue: QueueReceiver,
    handler: Callable[[Job], Awaitable[None]],
    /,
    *,
    engine: Engine | None = None,
    shutdown: asyncio.Event | None = None,
    handler_timeout: timedelta | None = None,
    retry: Retry | None = None,
    version: str | None = None,
) -> None:
    """Drain on shutdown or cancellation. Cancelling again stops the engine and waits for handler cleanup."""
    if shutdown is not None and shutdown.is_set():
        return
    if queue.store != "postgres" or queue.role not in {"receiver", "private"}:
        raise ValueError(f"Queue {queue.name} needs PostgreSQL receiver access")
    executable = Engine() if engine is None else engine
    cancellation = asyncio.Event()
    stops = (cancellation,) if shutdown is None else (cancellation, shutdown)
    options = {
        "source": {"queue": {"url": queue.url, "pool_url": queue.pool_url, "name": queue.name}},
        "worker": {
            "timeout": _duration(handler_timeout) if handler_timeout is not None else None,
            "retry": {key: _duration(value) if isinstance(value, timedelta) else value for key, value in (retry or {}).items()},
            "version": version,
        },
    }

    child: Process | None = None
    forced = False

    async def run() -> None:
        nonlocal child
        if any(stop.is_set() for stop in stops):
            return
        child = await executable.start_async("internal", "work", stdin=PIPE, stdout=PIPE)
        acknowledged = await _drive(child, handler, options, stops)
        match (acknowledged, child.returncode):
            case (True | None, 0):
                return
            case (False, 0):
                raise RuntimeError(f"Queue {queue.name} worker exited before acknowledging shutdown")
            case (_, status) if (forced or acknowledged is None) and status == -signal.SIGKILL:
                return
            case (_, status):
                raise RuntimeError(f"Queue {queue.name} worker exited with status {status}")

    owner = asyncio.current_task()
    prior = owner.cancelling() if owner else 0
    worker = asyncio.create_task(run())
    interruption = None
    while not worker.done():
        try:
            await asyncio.wait((worker,))
        except asyncio.CancelledError as cancelled:
            repeated = interruption is not None or (owner is not None and owner.cancelling() > prior + 1)
            if repeated and not forced and child is not None and child.returncode is None:
                with suppress(ProcessLookupError):
                    child.kill()
                    forced = True
            cancellation.set()
            interruption = cancelled
    if interruption is not None:
        raise interruption from worker.exception()
    worker.result()


# --- [EXPORTS] --------------------------------------------------------------------------

__all__ = ["Job", "QueueProducer", "QueueReceiver", "Retry", "SendReceipt", "send", "work"]
