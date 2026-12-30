"""Engine that leases jobs for a program, and the attempts at those it hands out."""

import asyncio
from asyncio.subprocess import PIPE, Process
from collections.abc import Awaitable, Callable, Coroutine, Generator
from contextlib import contextmanager
from contextvars import ContextVar
from dataclasses import dataclass
from functools import partial
from itertools import count, islice
import json
import logging
from signal import SIGKILL
import sys
from traceback import format_exception_only
from typing import Any, cast, Final, Literal, NamedTuple
from zirbana.engine import Engine
lazy from zirbana._protocol import Action, Answer, CancellationReason, Envelope, Failure, Initialize, Operation, Outcome, Request, Response
lazy from zirbana.operations import JsonValue

# --- [VALUES] ---------------------------------------------------------------------------

SCOPE: Final[ContextVar[Scope | None]] = ContextVar("SCOPE", default=None)

# --- [TYPES] ----------------------------------------------------------------------------

type Handle = Callable[[Attempt], Awaitable[Outcome]]

# --- [ATTEMPTS]


class Scope(NamedTuple):
    """Attempt whose handler runs, and the step whose effect does."""

    attempt: Attempt
    within: int | None = None


class Attempt:
    """A delivery in its handler's task, and its calls to the engine."""

    def __init__(self, envelope: Envelope, write: Callable[[Request], None], /) -> None:
        """Hold the delivery until it is run."""
        self.envelope = envelope
        self.cancellation: CancellationReason | None = None
        self._write = write
        self._requests = count(1)
        self._answers: dict[int, asyncio.Future[Answer]] = {}
        self._tasks: list[asyncio.Task[Any]] = []
        self._idle = asyncio.Event()
        self._is_revoked = False

    # --- [HANDLER]

    async def run(self, handle: Handle, /) -> None:
        """Handle the delivery, and settle it once its last call has ended."""
        task, envelope = current_task(), self.envelope
        try:
            with SCOPE.set(Scope(self)), self.enter():
                outcome = await handle(self)
        except (Exception, BaseExceptionGroup, asyncio.CancelledError) as failure:
            reason = None if isinstance(failure, asyncio.CancelledError) and task.cancelling() else explained(failure)
            outcome: Outcome = {"retry": present(reason=reason)}
            if reason is not None:
                logging.getLogger("zirbana.jobs").exception("Job %s attempt %s failed", envelope["id"], envelope["attempt"])
        task.uncancel()
        await self._idle.wait()
        self._tell({"complete": {"delivery": envelope["delivery"], "outcome": outcome}})

    @contextmanager
    def enter(self) -> Generator[None]:
        """Keep the attempt open for the current task, which a cancellation reaches until it leaves.

        Raises:
            RuntimeError: If the attempt has ended.
        """
        if self._idle.is_set():
            raise RuntimeError(f"Job {self.envelope['id']} already ended")
        task = current_task()
        self._tasks.append(task)
        try:
            yield
        finally:
            self._tasks.remove(task)
            if not self._tasks:
                self._idle.set()

    # --- [CALLS]

    @contextmanager
    def call(self, within: int | None, /) -> Generator[Call]:
        """Give a call its number, keep the attempt open until it ends, and tell the engine how it ended."""
        self.proceed()
        with self.enter():
            call = Call(self, next(self._requests), within)
            end = partial(self._end, call.request)
            try:
                yield call
            except BaseException as failure:
                end(failed(failure))
                raise
            end()

    async def ask(self, request: int, action: Action, /) -> Answer:
        """Return the engine's answer, or raise its refusal."""
        self.proceed()
        answer: asyncio.Future[Answer] = asyncio.Future()
        self._answers[request] = answer
        try:
            self._tell({"call": {"delivery": self.envelope["delivery"], "request": request, "action": action}})
            received = await answer
        finally:
            del self._answers[request]
        self.proceed()
        return received

    def answered(self, request: int, answer: Answer | RuntimeError, /) -> None:
        """Hand an answer or a refusal to the call that still waits for it."""
        if (waiting := self._answers.get(request)) is None or waiting.done():
            return
        if isinstance(answer, RuntimeError):
            waiting.set_exception(answer)
        else:
            waiting.set_result(answer)

    def proceed(self) -> None:
        """Stop an attempt that lost its lease before it can start another effect.

        Raises:
            CancelledError: If the engine has taken the delivery back.
        """
        if self._is_revoked:
            raise asyncio.CancelledError(self.cancellation)

    def _end(self, request: int, failure: Failure | None = None, /) -> None:
        self._tell({"end": {"delivery": self.envelope["delivery"], "request": request, **present(failure=failure)}})

    def _tell(self, request: Request, /) -> None:
        """Write about the delivery, as long as it holds the lease."""
        if not self._is_revoked:
            self._write(request)

    # --- [CANCELLATION]

    def cancel(self, reason: CancellationReason, /) -> None:
        """Cancel the handler and its calls once, so that a second reason leaves their cleanup alone."""
        if self.cancellation is None:
            self.cancellation = reason
            for task in set(self._tasks):
                task.cancel(reason)

    def revoke(self, reason: CancellationReason, /) -> None:
        """End the attempt with its lease, and every call that still waits for an answer."""
        self._is_revoked = True
        self.cancel(reason)
        for waiting in self._answers.values():
            waiting.cancel(self.cancellation)


@dataclass(frozen=True, slots=True)
class Call:
    """One operation of an attempt, from its opening to its end."""

    attempt: Attempt
    request: int
    within: int | None

    async def ask(self, action: Action, /) -> Answer:
        """Return the engine's answer about this operation."""
        return await self.attempt.ask(self.request, action)

    async def open(self, operation: Operation, /) -> Answer:
        """Open the operation inside the step whose effect asks for it."""
        return await self.ask({"open": {"operation": operation, **present(within=self.within)}})

    def recorded(self, answer: Answer, /) -> JsonValue:
        """Return the value of an answer that ends the operation.

        Raises:
            RuntimeError: If the engine has recorded nothing.
        """
        match answer:
            case {"recorded": value}:
                return value
            case _:
                raise RuntimeError(f"Request {self.request} of job {self.attempt.envelope['id']} has no recorded result")


# --- [ENGINE]


class Worker:
    """An engine that leases jobs for this program, and the attempts at those it has handed out."""

    def __init__(self, child: Process, handle: Handle, /) -> None:
        """Take a started engine and what runs for each delivery."""
        match child.stdout, child.stdin:
            case asyncio.StreamReader() as reader, asyncio.StreamWriter() as writer:
                self._reader, self._writer = reader, writer
            case _:
                raise ValueError("The engine was started without its pipes")
        self._child = child
        self._handle = handle
        self._attempts: dict[str, Attempt] = {}
        self._is_killed = False

    def stop(self) -> None:
        """Ask the engine to lease nothing more and to end once its deliveries have."""
        self._write("shutdown")

    def kill(self) -> None:
        """End the engine now, which takes every delivery from its handler."""
        self._is_killed = True
        if self._child.returncode is None:
            self._child.kill()

    async def serve(self, name: str, opening: bytes, requested: asyncio.Event, /) -> None:
        """Handle each delivery until the engine has ended and no handler is left.

        Raises:
            RuntimeError: If the engine ended by itself, or wrote what is no line of the protocol.
        """

        async def stop() -> None:
            await requested.wait()
            self.stop()

        try:
            self._writer.write(opening)
            async with asyncio.TaskGroup() as stopping:
                stopping.create_task(stop())
                async with asyncio.TaskGroup() as handlers:
                    ended = await self._read(handlers)
                stopping.cancel()
        finally:
            await self._child.communicate()
        status, fault = self._child.returncode, ended if isinstance(ended, Exception) else None
        is_expected = (ended, status) == ("shutdown", 0) or (self._is_killed and status == -SIGKILL)
        if fault is not None or not is_expected:
            raise RuntimeError(f"The worker of {name} exited with status {status}. The engine ended as {ended!r}") from fault

    async def _read(self, handlers: asyncio.TaskGroup, /) -> Literal["shutdown", "lost"] | Exception:
        """Hand each line of the engine to its attempt. Return how the engine ended, and end the attempts that are left."""
        ended: Literal["shutdown", "lost"] = "lost"
        try:
            while (text := await self._reader.readline()).endswith(b"\n"):
                response = cast("Response", json.loads(text))
                if response == "shutdown":
                    ended = "shutdown"
                    break
                self._react(response, handlers)
        except ValueError as fault:
            self.kill()
            return fault
        finally:
            for attempt in self._attempts.values():
                attempt.revoke(ended)
        return ended

    def _react(self, response: Response, handlers: asyncio.TaskGroup, /) -> None:
        """Start a handler, or answer or cancel one that runs. A line about a settled delivery comes too late."""
        match response:
            case {"work": envelope}:
                handlers.create_task(self._run(Attempt(envelope, self._write)), eager_start=True)
            case {"answer": {"delivery": delivery, "request": request, "value": answer}}:
                if attempt := self._attempts.get(delivery):
                    attempt.answered(request, answer)
            case {"refused": {"delivery": delivery, "request": request, "reason": reason}}:
                if attempt := self._attempts.get(delivery):
                    attempt.answered(request, RuntimeError(reason))
            case {"cancel": {"delivery": delivery, "reason": reason}}:
                if attempt := self._attempts.get(delivery):
                    attempt.cancel(reason)
            case {"revoke": {"delivery": delivery, "reason": reason}}:
                if attempt := self._attempts.get(delivery):
                    attempt.revoke(reason)
            case unknown:
                raise ValueError(f"The engine wrote {unknown!r}, which is no line of the worker protocol")

    async def _run(self, attempt: Attempt, /) -> None:
        """Know an attempt by its delivery while its handler runs."""
        delivery = attempt.envelope["delivery"]
        self._attempts[delivery] = attempt
        try:
            await attempt.run(self._handle)
        finally:
            del self._attempts[delivery]

    def _write(self, request: Request, /) -> None:
        """Send a line, unless the engine has gone."""
        if not self._writer.is_closing():
            self._writer.write(line(request))


# --- [OPERATIONS] -----------------------------------------------------------------------

# --- [WORKERS]


async def lease(engine: Engine, opening: Initialize, handle: Handle, requested: asyncio.Event, /) -> None:
    """Handle deliveries until a request to stop. The first cancellation of the caller drains the worker, and the second kills its engine."""
    if requested.is_set():
        return
    first = line(opening)
    worker = Worker(await engine.start_async("internal", "work", stdin=PIPE, stdout=PIPE, limit=sys.maxsize), handle)
    await outlast(worker.serve(opening["source"]["name"], first, requested), worker.stop, worker.kill)


async def outlast(work: Coroutine[Any, Any, None], /, *responses: Callable[[], None]) -> None:
    """Let work end after the caller was cancelled. Each request gets the next response, and the last is raised once the work has ended."""
    owner, serving = current_task(), asyncio.create_task(work, eager_start=True)
    remaining, requests, cancelled = iter(responses), owner.cancelling(), None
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


def current_task() -> asyncio.Task[Any]:
    """Return the task that runs.

    Raises:
        RuntimeError: If a coroutine is driven without a task, which nothing could cancel.
    """
    if (task := asyncio.current_task()) is None:
        raise RuntimeError("A job is handled in a task of asyncio")
    return task


# --- [MESSAGES]


def line(message: object, /) -> bytes:
    """Encode a message as the engine reads it, which JSON and UTF-8 can hold."""
    return json.dumps(message, allow_nan=False, ensure_ascii=False).encode() + b"\n"


def present(**fields: object) -> Any:
    """Return the fields that have a value."""
    return {name: value for name, value in fields.items() if value is not None}


def failed(failure: BaseException, /) -> Failure:
    """Tell the engine why a call failed, with the state of the statement that a changed workflow is known by."""
    return cast("Failure", present(reason=None if isinstance(failure, asyncio.CancelledError) else explained(failure), code=state(failure)))


def state(failure: BaseException, /) -> str | None:
    """Return the state of a refused statement, also under the error that an app or its driver wraps it in."""
    match getattr(failure, "sqlstate", None):
        case str(code):
            return code
        case _:
            cause = failure.__cause__ or (None if failure.__suppress_context__ else failure.__context__)
            grouped = failure.exceptions if isinstance(failure, BaseExceptionGroup) else ()
            return next(filter(None, map(state, filter(None, (*grouped, cause)))), None)


def explained(failure: BaseException, /) -> str:
    """Return the text of a failure and of those it groups."""
    return encodable("".join(format_exception_only(failure, show_group=True)).strip())


def encodable(text: str, /) -> str:
    """Escape what UTF-8 cannot hold, such as half of a surrogate pair."""
    return text.encode(errors="backslashreplace").decode()


# --- [EXPORTS] --------------------------------------------------------------------------

__all__ = ()
