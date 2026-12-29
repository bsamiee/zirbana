"""Run the native engine from a Python program."""

from collections.abc import Awaitable, Callable, Mapping
from contextlib import suppress
from dataclasses import dataclass, field
import os
from pathlib import Path
from subprocess import CompletedProcess, DEVNULL, PIPE, Popen, TimeoutExpired
import sys
from typing import cast, IO, TypedDict, Unpack
lazy from asyncio import create_task, gather, StreamReader, StreamWriter
lazy from asyncio.subprocess import create_subprocess_exec, Process
lazy from importlib.metadata import distribution, PackageNotFoundError
lazy from json import dumps, loads
lazy from uuid import UUID
lazy from zirbana.operations import _PROGRESS_PREFIX, Operation, OperationResult, Progress, RUN_CANCEL, RUN_FOLLOW, RUN_RESUME, RunFollowInput

# --- [TYPES] ----------------------------------------------------------------------------


class _Streams(TypedDict, total=False):
    stdin: int | IO[bytes] | None
    stdout: int | IO[bytes] | None
    stderr: int | IO[bytes] | None


class OperationError(RuntimeError):
    """The engine stopped before it returned an operation result."""

    def __init__(self, operation: str, status: int, diagnostics: str, follow: RunFollowInput | None) -> None:
        """Keep the exit status, diagnostic output and any position from which to follow the run."""
        self.operation = operation
        self.status = status
        self.diagnostics = diagnostics
        self.follow = follow
        details = f"\n{diagnostics}" if diagnostics else ""
        super().__init__(f"Operation {operation} ended with {status} before returning a result{details}")


def _executable() -> Path:
    """Find the binary the wheel installed, through its record or in the `bin` folder of a `--target` install."""
    name = __name__.partition(".")[0]
    try:
        installed = distribution(name)
        recorded = (Path(str(file.locate())) for file in installed.files or () if file.name == name)
        return next(filter(Path.is_file, (*recorded, Path(str(installed.locate_file("bin")), name))))
    except PackageNotFoundError, StopIteration:
        raise FileNotFoundError(f"No engine is installed with the package `{name}`. Install its wheel, or name an engine with `Engine(executable=...)`") from None


def _drained(child: Popen[bytes]) -> tuple[bytes, bytes]:
    """Read both streams until the engine stops, whatever a process it started still holds open."""
    while True:
        stopped = child.poll() is not None
        try:
            return child.communicate(timeout=1)
        except TimeoutExpired as pending:
            if stopped:
                return bytes(pending.output or b""), bytes(pending.stderr or b"")


@dataclass(frozen=True, slots=True, kw_only=True)
class Engine:
    """The native engine, and the working directory and environment its commands start in."""

    directory: str | os.PathLike[str] | None = None
    environment: Mapping[str, str] = frozendict()
    executable: str | os.PathLike[str] = field(default_factory=_executable)

    @property
    def _environment(self) -> dict[str, str]:
        path = self.environment.get("PATH", os.environ.get("PATH", os.defpath))
        return {**os.environ, **self.environment, "PATH": os.pathsep.join((str(Path(sys.executable).parent), path))}

    def start(self, *arguments: str, **streams: Unpack[_Streams]) -> Popen[bytes]:
        """Start a command on this program's own streams, or on the ones given."""
        return Popen((self.executable, *arguments), cwd=self.directory, env=self._environment, **streams)

    async def start_async(self, *arguments: str, limit: int = 2**16, **streams: Unpack[_Streams]) -> Process:
        """Start a command with streams that the event loop can drive. `limit` is the longest line its readers accept."""
        return await create_subprocess_exec(self.executable, *arguments, cwd=self.directory, env=self._environment, limit=limit, **streams)

    def run(self, *arguments: str, timeout: float | None = None) -> CompletedProcess[bytes]:
        """Run a command and return its exit status and both output streams as bytes. Past `timeout` seconds, ask it to stop and wait until it has."""
        with self.start(*arguments, stdin=DEVNULL, stdout=PIPE, stderr=PIPE) as child:
            try:
                output, errors = child.communicate(timeout=timeout)
            except BaseException as cause:
                child.terminate()
                ended = _drained(child)
                if isinstance(cause, TimeoutExpired):
                    cause.output, cause.stderr = ended
                raise
            return CompletedProcess(child.args, child.returncode, output, errors)

    async def invoke[Input, Output](
        self,
        operation: Operation[Input, Output],
        arguments: Input,
        /,
        *,
        on_progress: Callable[[Progress], Awaitable[None] | None] | None = None,
    ) -> OperationResult[Output]:
        """Call an operation and deliver its progress while it runs. Cancelling the await ends this invocation."""
        request = dumps(arguments, allow_nan=False).encode()
        initial = cast("RunFollowInput", arguments).copy() if operation.name in {RUN_FOLLOW.name, RUN_CANCEL.name, RUN_RESUME.name} else None
        child = await self.start_async("--progress", "none" if on_progress is None else "json", "internal", "operation", operation.name, stdin=PIPE, stdout=PIPE, stderr=PIPE, limit=sys.maxsize)
        writer, output, errors = cast("tuple[StreamWriter, StreamReader, StreamReader]", (child.stdin, child.stdout, child.stderr))
        response = create_task(output.read())
        progress = create_task(_operations_progress(errors, on_progress, initial))
        try:
            with suppress(BrokenPipeError, ConnectionResetError):
                writer.write(request)
                await writer.drain()
            writer.close()
            result, (diagnostics, follow) = await gather(response, progress)
            status = await child.wait()
        except BaseException:
            with suppress(ProcessLookupError):
                child.terminate()
            response.cancel()
            progress.cancel()
            await gather(response, progress, return_exceptions=True)
            await child.communicate()
            raise
        try:
            reply: object = loads(result)
            _result(reply)
        except (ValueError, RecursionError) as error:
            raise OperationError(operation.name, status, diagnostics, follow) from error
        return cast("OperationResult[Output]", reply)


# --- [OPERATIONS] -----------------------------------------------------------------------


def _result(reply: object) -> None:
    match reply:
        case {"status": "completed", "result": _}:
            return
        case {"status": "failed"}:
            _phase(reply)
        case _:
            raise ValueError


async def _operations_progress(stream: StreamReader, on_progress: Callable[[Progress], Awaitable[None] | None] | None, follow: RunFollowInput | None) -> tuple[str, RunFollowInput | None]:
    if on_progress is None:
        return (await stream.read()).decode(errors="replace").rstrip(), follow
    prefix = _PROGRESS_PREFIX.encode()
    diagnostics = bytearray()
    async for line in stream:
        if not line.startswith(prefix):
            diagnostics.extend(line)
            continue
        if on_progress is None:
            continue
        try:
            event: object = loads(line[len(prefix) :])
            position = _position(event, follow)
        except ValueError, RecursionError:
            on_progress = None
            continue
        action = on_progress(cast("Progress", event))
        if action is not None:
            await action
        follow = position
    return diagnostics.decode(errors="replace").rstrip(), follow


def _position(event: object, follow: RunFollowInput | None) -> RunFollowInput | None:
    match event:
        case {"kind": "session", "value": dict()} | {"kind": "bucketRestore", "address": str(), "conditions": dict()}:
            return follow
        case {"kind": "slackRetry", "receiver": str(), "delivery": str(), "occurrence": str(), "part": int(part)} if _counter(part, 0, 2**32):
            return follow
        case {"kind": "change", "address": str(), "phase": phase}:
            _phase(phase)
            return follow
        case {"kind": "run" | "runEvent", "id": str(run), "environment": str(environment)}:
            if follow is None:
                run = str(UUID(run))
            elif follow.get("environment", "local") != environment or (follow["id"] != run and UUID(follow["id"]) != UUID(run)):
                raise ValueError
            match event:
                case {"kind": "run"}:
                    return {**(follow or {}), "id": run, "environment": environment}
                case {"sequence": int(sequence), "attempt": int(attempt), "at": str(), "address": str(), "phase": phase} if (
                    _counter(attempt) and _counter(sequence) and (follow is None or sequence == (follow.get("after") or 0) + 1)
                ):
                    _phase(phase)
                    return {"id": run, "environment": environment, "after": sequence}
                case _:
                    raise ValueError
        case _:
            raise ValueError


def _phase(phase: object) -> None:
    match phase:
        case {"status": "started", "request": str(request), "resumed": bool()}:
            UUID(request)
            return
        case {"status": "completed"} | {"status": "submitted", "object": str() | None}:
            return
        case {"status": "failed", "failure": {"class": str(), "message": str(), "cancelled": bool(), "diagnostics": list(), "next": dict() | None}}:
            return
        case {"status": "waiting" | "withheld", "needs": list() as needs} if all(isinstance(address, str) for address in needs):
            match phase:
                case {"status": "withheld"} | {"retryIn": None}:
                    return
                case {"retryIn": {"secs": int(seconds), "nanos": int(nanos)}} if _counter(seconds, 0) and _counter(nanos, 0, 10**9):
                    return
                case _:
                    raise ValueError
        case _:
            raise ValueError


def _counter(value: int, minimum: int = 1, limit: int = 2**64) -> bool:
    return not isinstance(value, bool) and minimum <= value < limit


# --- [EXPORTS] --------------------------------------------------------------------------

__all__ = ["Engine", "OperationError"]
