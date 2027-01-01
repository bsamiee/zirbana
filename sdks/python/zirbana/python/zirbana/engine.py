"""Run the native engine from a Python program."""

from collections.abc import Awaitable, Callable, Mapping
from contextlib import suppress
from dataclasses import dataclass, field
import os
from pathlib import Path
from subprocess import CompletedProcess, DEVNULL, PIPE, Popen, TimeoutExpired
import sys
from typing import Any, cast, IO, overload, override, TypedDict, Unpack
lazy from asyncio import create_task, gather, StreamReader, StreamWriter
lazy from asyncio.subprocess import create_subprocess_exec, Process
lazy from importlib.metadata import distribution, PackageNotFoundError
lazy from json import dumps, loads
lazy from zirbana.operations import Backend, Operation, OperationResult, Progress, PROGRESS_PREFIX, RUN_CANCEL, RUN_FOLLOW, RUN_RESUME, RunFollowInput, SuggestedCall

# --- [TYPES] ----------------------------------------------------------------------------

type _Follow = RunFollowInput | None


class _Streams(TypedDict, total=False):
    stdin: int | IO[bytes] | None
    stdout: int | IO[bytes] | None
    stderr: int | IO[bytes] | None


@dataclass(eq=False)
class EngineError(RuntimeError):
    """The engine ended before it had done what it was started for: an operation, the work of a queue or the lease of a fixture."""

    subject: str
    status: int
    """Exit status, or the negative number of the signal that ended the engine. Status 75 says that trying again can help."""
    diagnostics: str = ""
    """What an operation wrote beside its result. Workers and fixtures write to the standard error of this program."""
    follow: _Follow = None
    """Position from which to follow the run that an operation began or named."""

    @override
    def __str__(self) -> str:
        """Name what the engine was started for, how it ended and why."""
        return f"{self.subject} ended with status {self.status}. {self.diagnostics or self.__cause__ or 'It wrote the cause to standard error'}"


@dataclass(slots=True)
class _ErrorStream:
    """What an operation writes beside its result: diagnostics, and its run up to the last event that the program has processed."""

    follow: _Follow
    diagnostics: bytearray = field(default_factory=bytearray)

    async def read(self, stream: StreamReader, on_progress: Callable[[Progress], Awaitable[None] | None] | None, /) -> None:
        """Deliver each event, and keep every other line. An event that cannot be read is passed over."""
        prefix = PROGRESS_PREFIX.encode()
        async for line in stream:
            if on_progress is None or not line.startswith(prefix):
                self.diagnostics.extend(line)
            elif (event := _decode(line.removeprefix(prefix))) is not None:
                self.follow = _name(self.follow, event)
                if (processing := on_progress(cast("Progress", event))) is not None:
                    await processing
                self.follow = _advance(self.follow, event)

    def lost(self, operation: str, status: int, /) -> EngineError:
        """Return the failure of an operation that ended without a result."""
        return EngineError(f"Operation {operation}", status, self.diagnostics.decode(errors="replace").rstrip(), self.follow)


def _executable() -> Path:
    """Find the binary the wheel installed, through its record or in the `bin` folder of a `--target` install."""
    name = __name__.partition(".")[0]
    try:
        installed = distribution(name)
        recorded = (Path(str(file.locate())) for file in installed.files or () if file.name == name)
        return next(filter(Path.is_file, (*recorded, Path(str(installed.locate_file("bin")), name))))
    except PackageNotFoundError, StopIteration:
        raise FileNotFoundError(f"No engine is installed with the package `{name}`. Install its wheel, or name an engine with `Engine(executable=...)`") from None


def _stopped(child: Popen[bytes]) -> tuple[bytes, bytes]:
    """Ask the engine to stop, and read both streams until it has, whatever a process it started still holds open."""
    child.terminate()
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
            except TimeoutExpired as expired:
                expired.output, expired.stderr = _stopped(child)
                raise
            except BaseException:
                _stopped(child)
                raise
            return CompletedProcess(child.args, child.returncode, output, errors)

    @overload
    async def invoke[Input, Output](
        self, call: Operation[Input, Output], arguments: Input, /, *, definition: Backend | None = None, on_progress: Callable[[Progress], Awaitable[None] | None] | None = None
    ) -> OperationResult[Output]: ...

    @overload
    async def invoke(self, call: SuggestedCall, /, *, definition: Backend | None = None, on_progress: Callable[[Progress], Awaitable[None] | None] | None = None) -> OperationResult[object]: ...

    async def invoke(
        self, call: Operation[Any, Any] | SuggestedCall, arguments: Any = None, /, *, definition: Backend | None = None, on_progress: Callable[[Progress], Awaitable[None] | None] | None = None
    ) -> OperationResult[Any]:
        """Call an operation, or make the call that a failure suggests as `next`, and deliver its progress while it runs.

        `definition`, as `CONFIG` returns it, takes the place of the one in `directory`. Cancelling the await ends this invocation.

        Returns:
            What the operation completed with, or its failure. An engine that ends without either raises an `EngineError`.
        """
        operation, arguments = (call, arguments) if isinstance(call, Operation) else (Operation(call["name"]), call["arguments"])
        request = dumps(arguments if definition is None else {**arguments, "in": {**(arguments.get("in") or {}), "definition": definition}}, allow_nan=False).encode()
        told = _ErrorStream(cast("RunFollowInput", arguments).copy() if operation.name in {RUN_FOLLOW.name, RUN_CANCEL.name, RUN_RESUME.name} else None)
        child = await self.start_async("--progress", "none" if on_progress is None else "json", "internal", "operation", operation.name, stdin=PIPE, stdout=PIPE, stderr=PIPE, limit=sys.maxsize)
        writer, output, errors = _pipes(child)
        response, progress = create_task(output.read()), create_task(told.read(errors, on_progress))
        try:
            with suppress(BrokenPipeError, ConnectionResetError):
                writer.write(request)
                await writer.drain()
            writer.close()
            result, _ = await gather(response, progress)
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
            return _reply(operation, result)
        except (ValueError, RecursionError) as error:
            raise told.lost(operation.name, status) from error


# --- [OPERATIONS] -----------------------------------------------------------------------


def _pipes(child: Process, /) -> tuple[StreamWriter, StreamReader, StreamReader]:
    match child.stdin, child.stdout, child.stderr:
        case StreamWriter() as writer, StreamReader() as output, StreamReader() as errors:
            return writer, output, errors
        case _:
            raise ValueError("The engine was started without its three pipes")


def _reply[Output](operation: Operation[Any, Output], text: bytes, /) -> OperationResult[Output]:
    """Return the result of an operation, which completed or failed."""
    match loads(text):
        case {"status": "completed", "result": _} | {"status": "failed", "failure": _} as reply:
            return cast("OperationResult[Output]", reply)
        case unknown:
            raise ValueError(f"The engine answered {operation.name} with {unknown!r}, which is no result")


def _decode(text: bytes) -> object:
    try:
        return loads(text)
    except ValueError, RecursionError:
        return None


def _name(follow: _Follow, event: object) -> _Follow:
    match event:
        case {"kind": "run", "id": str(run), "environment": str(environment)}:
            return {"id": run, "environment": environment} if follow is None else {**follow, "id": run, "environment": environment}
        case _:
            return follow


def _advance(follow: _Follow, event: object) -> _Follow:
    match event:
        case {"kind": "runEvent", "id": str(run), "sequence": int(sequence)} if follow is not None and run == follow["id"] and sequence == (follow.get("after") or 0) + 1:
            return {**follow, "after": sequence}
        case _:
            return follow


# --- [EXPORTS] --------------------------------------------------------------------------

__all__ = ["Engine", "EngineError"]
