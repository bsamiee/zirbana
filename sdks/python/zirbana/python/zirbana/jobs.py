"""Send PostgreSQL jobs in the application's transaction and run queue handlers."""

import asyncio
from asyncio.subprocess import PIPE, Process
from collections.abc import AsyncIterator, Awaitable, Callable, Iterable, Mapping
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


async def _events(pipe: asyncio.StreamReader) -> AsyncIterator[object]:
    pending = b""
    while block := await pipe.read(64 * 1024):
        *lines, pending = (pending + block).split(b"\n")
        for line in lines:
            yield json.loads(line)
    if pending:
        raise RuntimeError("The queue worker ended during a delivery message")


def _duration(value: timedelta) -> str:
    return f"{value // timedelta(microseconds=1)}us"


async def _exchange(child: Process, handler: Callable[[Job], Awaitable[None]], options: Mapping[str, object], stopping: Awaitable[object]) -> bool:
    writer, reader = child.stdin, child.stdout
    if writer is None or reader is None:
        raise RuntimeError("The queue worker has no pipes")
    running: dict[str, asyncio.Task[None]] = {}

    def write(message: object) -> None:
        writer.write(json.dumps(message, allow_nan=False).encode("utf-8") + b"\n")

    async def attempt(job: Job) -> None:
        completed = False
        with suppress(asyncio.CancelledError):
            try:
                await handler(job)
                completed = True
            except Exception:
                logging.getLogger(__name__).exception("Job %s attempt %s failed", job.id, job.attempt)
        task = asyncio.current_task()
        outcome = "completed" if completed and not (task and task.cancelling()) else {"retry": {"delay": None}}
        write({"complete": {"id": job.id, "delivery": job.delivery, "outcome": outcome}})

    async def drain() -> None:
        await stopping
        write("shutdown")

    def cancel(tasks: Iterable[asyncio.Task[None]], reason: str) -> None:
        for task in tasks:
            if not task.cancelling():
                task.cancel(reason)

    draining = asyncio.create_task(drain())
    acknowledged = False
    try:
        write(options)
        async for event in _events(reader):
            match event:
                case "shutdown":
                    acknowledged = True
                    break
                case {"work": delivered}:
                    job = Job(**delivered)
                    running[job.delivery] = asyncio.create_task(attempt(job))
                    running[job.delivery].add_done_callback(lambda _, delivery=job.delivery: running.pop(delivery, None))
                    await asyncio.sleep(0)
                case {"cancel": {"delivery": delivery, "reason": str(reason)}}:
                    cancel(filter(None, (running.get(delivery),)), reason)
                case _:
                    raise RuntimeError("The queue worker sent an unexpected delivery message")
        return acknowledged
    except BaseException:
        with suppress(ProcessLookupError):
            child.kill()
        raise
    finally:
        draining.cancel()
        tasks = tuple(running.values())
        cancel(tasks, "shutdown" if acknowledged else "worker disconnected")
        try:
            await child.communicate()
        finally:
            await asyncio.gather(draining, *tasks, return_exceptions=True)


async def work(
    queue: QueueReceiver,
    handler: Callable[[Job], Awaitable[None]],
    /,
    *,
    engine: Engine | None = None,
    shutdown: asyncio.Event | None = None,
    slots: int = 1,
    handler_timeout: timedelta | None = None,
    retry: Retry | None = None,
    version: str | None = None,
) -> None:
    """Run up to `slots` handlers at once. Drain on shutdown or cancellation. Cancelling again stops the engine and waits for handler cleanup."""
    if shutdown is not None and shutdown.is_set():
        return
    if queue.store != "postgres" or queue.role not in {"receiver", "private"}:
        raise ValueError(f"Queue {queue.name} needs PostgreSQL receiver access")
    executable = Engine() if engine is None else engine
    cancellation = asyncio.Event()
    options = {
        "source": {"queue": {"url": queue.url, "pool_url": queue.pool_url, "name": queue.name}},
        "slots": slots,
        "worker": {
            "timeout": _duration(handler_timeout) if handler_timeout is not None else None,
            "retry": {key: _duration(value) if isinstance(value, timedelta) else value for key, value in (retry or {}).items()},
            "version": version,
        },
    }
    child: Process | None = None
    forced = False

    async def stopping() -> None:
        stops = [asyncio.create_task(stop.wait()) for stop in (cancellation, shutdown) if stop is not None]
        try:
            await asyncio.wait(stops, return_when=asyncio.FIRST_COMPLETED)
        finally:
            for stop in stops:
                stop.cancel()

    async def run() -> None:
        nonlocal child
        if cancellation.is_set():
            return
        child = await executable.start_async("internal", "work", stdin=PIPE, stdout=PIPE)
        acknowledged = await _exchange(child, handler, options, stopping())
        if child.returncode and not (forced and child.returncode == -signal.SIGKILL):
            raise RuntimeError(f"Queue {queue.name} worker exited with status {child.returncode}")
        if not acknowledged and not forced:
            raise RuntimeError(f"Queue {queue.name} worker exited before acknowledging shutdown")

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
