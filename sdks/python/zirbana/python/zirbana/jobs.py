"""Send PostgreSQL jobs in the application's transaction and run queue handlers."""

import asyncio
from asyncio.subprocess import PIPE, Process
from collections.abc import AsyncIterator, Awaitable, Callable, Mapping
from contextlib import suppress
from dataclasses import dataclass, field
from datetime import timedelta
import json
import logging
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
    def role(self) -> Literal["sender", "private"]: ...


class QueueReceiver(_Queue, Protocol):
    """A declared queue with its lease and notification connections."""

    @property
    def role(self) -> Literal["receiver", "private"]: ...

    @property
    def url(self) -> str: ...

    @property
    def pool_url(self) -> str: ...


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
    if queue.store != "postgres" or queue.role not in ("sender", "private"):
        raise ValueError(f"Queue {queue.name} needs PostgreSQL sender access")
    async with connection.cursor(row_factory=class_row(SendReceipt)) as cursor:
        await cursor.execute(
            "SELECT jobs.send(%s::text, %s::json, %s::text, %s::interval, %s::jsonb)::text AS id",
            (queue.name, Json(payload), key, delay, Jsonb(dict(headers))),
        )
        return await anext(cursor)


async def _write(pipe: asyncio.StreamWriter, message: Mapping[str, object]) -> None:
    pipe.write(json.dumps(message, allow_nan=False).encode("utf-8") + b"\n")
    await pipe.drain()


async def _messages(pipe: asyncio.StreamReader) -> AsyncIterator[object]:
    pending = bytearray()
    while block := await pipe.read(64 * 1024):
        *lines, tail = block.split(b"\n")
        if lines:
            pending.extend(lines[0])
            yield json.loads(pending)
            for line in lines[1:]:
                yield json.loads(line)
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
) -> bool:
    writer, reader = child.stdin, child.stdout
    if writer is None or reader is None:
        with suppress(ProcessLookupError):
            child.kill()
        await child.communicate()
        raise RuntimeError("The queue worker has no pipes")
    messages = _messages(reader)
    following = asyncio.ensure_future(anext(messages, None))
    requested = tuple(asyncio.create_task(stop.wait()) for stop in stops)
    stopping = requested
    running: _Running | None = None
    acknowledged = False
    try:
        await _write(writer, options)
        while True:
            tasks = tuple(filter(None, (following, running.task if running else None, *stopping)))
            ready, _ = await asyncio.wait(tasks, return_when=asyncio.FIRST_COMPLETED)
            if following in ready:
                event = following.result()
                match event:
                    case "shutdown" | None:
                        acknowledged = event == "shutdown"
                        return acknowledged
                    case {"work": delivered} if running is None:
                        job = Job(**delivered)
                        running = _Running(job, asyncio.create_task(_handle(job, handler)))
                    case {"cancel": {"id": identifier, "delivery": delivery, "reason": str(reason)}}:
                        if running is not None and (identifier, delivery) == (running.job.id, running.job.delivery):
                            running.cancel(reason)
                    case _:
                        raise RuntimeError("The queue worker sent an unexpected delivery message")
                following = asyncio.ensure_future(anext(messages, None))
            if any(task in ready for task in stopping):
                stopping = ()
                await _write(writer, {"shutdown": {}})
            if running is not None and running.task in ready:
                await _write(writer, running.completion())
                running = None
    finally:
        pending = (following, *requested)
        for task in pending:
            task.cancel()
        if running is not None:
            running.cancel("shutdown" if acknowledged else "worker disconnected")
        writer.close()
        await asyncio.gather(*pending, return_exceptions=True)
        await child.communicate()
        if running is not None:
            await asyncio.gather(running.task, return_exceptions=True)


async def work(
    queue: QueueReceiver,
    handler: Callable[[Job], Awaitable[None]],
    /,
    *,
    engine: Engine | None = None,
    shutdown: asyncio.Event | None = None,
    timeout: timedelta | None = None,
    retry: Retry | None = None,
    version: str | None = None,
) -> None:
    """Handle deliveries until shutdown and wait for the engine to settle held work."""
    if shutdown is not None and shutdown.is_set():
        return
    if queue.role not in ("receiver", "private"):
        raise ValueError(f"Queue {queue.name} needs receiver access")
    executable = Engine() if engine is None else engine
    cancellation = asyncio.Event()
    stops = (cancellation,) if shutdown is None else (cancellation, shutdown)
    options = {
        "source": {"queue": {"store": queue.store, "url": queue.url, "pool_url": queue.pool_url, "name": queue.name}},
        "timeout": _duration(timeout) if timeout is not None else None,
        "retry": {key: _duration(value) if isinstance(value, timedelta) else value for key, value in (retry or {}).items()},
        "version": version,
    }

    async def run() -> None:
        if any(stop.is_set() for stop in stops):
            return
        child = await executable._start_async("internal", "work", stdin=PIPE, stdout=PIPE)
        acknowledged = await _drive(child, handler, options, stops)
        match (acknowledged, child.returncode):
            case (True, 0):
                return
            case (False, 0):
                raise RuntimeError(f"Queue {queue.name} worker exited before acknowledging shutdown")
            case (_, status):
                raise RuntimeError(f"Queue {queue.name} worker exited with status {status}")

    worker = asyncio.create_task(run())
    try:
        await asyncio.shield(worker)
    except asyncio.CancelledError as cancelled:
        cancellation.set()
        try:
            await worker
        except Exception as failure:
            raise cancelled from failure
        raise


# --- [EXPORTS] --------------------------------------------------------------------------

__all__ = ["Job", "QueueProducer", "QueueReceiver", "Retry", "SendReceipt", "send", "work"]
