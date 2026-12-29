"""Run the native engine from a Python program."""

from collections.abc import Awaitable, Callable, Mapping
from contextlib import suppress
from dataclasses import dataclass, field
import os
from pathlib import Path
from subprocess import CompletedProcess, DEVNULL, PIPE, Popen, TimeoutExpired
import sys
from typing import cast, IO, override, TypedDict, Unpack
lazy from asyncio import create_task, gather, StreamReader, StreamWriter
lazy from asyncio.subprocess import create_subprocess_exec, Process
lazy from importlib.metadata import distribution, PackageNotFoundError
lazy from json import dumps, loads
lazy from zirbana.operations import _PROGRESS_PREFIX, Backend, Operation, OperationResult, Progress, RUN_CANCEL, RUN_FOLLOW, RUN_RESUME, RunFollowInput

# --- [TYPES] ----------------------------------------------------------------------------


class _Streams(TypedDict, total=False):
    stdin: int | IO[bytes] | None
    stdout: int | IO[bytes] | None
    stderr: int | IO[bytes] | None


class OperationError(RuntimeError):
    """The engine stopped before it returned an operation result."""

    def __init__(self, operation: str, status: int, diagnostics: str, follow: RunFollowInput | None) -> None:
        """Keep the exit status, diagnostic output and any position from which to follow the run."""
        super().__init__(operation, status, diagnostics, follow)
        self.operation = operation
        self.status = status
        self.diagnostics = diagnostics
        self.follow = follow

    @override
    def __str__(self) -> str:
        """Name the operation and its exit status, with the diagnostics below."""
        return f"Operation {self.operation} ended with {self.status} before returning a result" + (f"\n{self.diagnostics}" if self.diagnostics else "")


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
        self, operation: Operation[Input, Output], arguments: Input, /, *, definition: Backend | None = None, on_progress: Callable[[Progress], Awaitable[None] | None] | None = None
    ) -> OperationResult[Output]:
        """Call an operation and deliver its progress while it runs. `definition`, as `CONFIG` returns it, takes the place of the one in `directory`. Cancelling the await ends this invocation."""
        request = "\n".join(dumps(value, allow_nan=False) for value in (arguments, definition) if value is not None).encode()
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
        case {"status": "failed", "failure": _}:
            return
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
        event = _decode(line[len(prefix) :])
        if event is None:
            continue
        follow = _name(follow, event)
        position = _advance(follow, event)
        action = on_progress(cast("Progress", event))
        if action is not None:
            await action
        follow = position
    return diagnostics.decode(errors="replace").rstrip(), follow


def _decode(text: bytes) -> object:
    try:
        return loads(text)
    except ValueError, RecursionError:
        return None


def _name(follow: RunFollowInput | None, event: object) -> RunFollowInput | None:
    match event:
        case {"kind": "run", "id": str(run), "environment": str(environment)}:
            return {**(follow or {}), "id": run, "environment": environment}
        case _:
            return follow


def _advance(follow: RunFollowInput | None, event: object) -> RunFollowInput | None:
    match event:
        case {"kind": "runEvent", "id": str(run), "sequence": int(sequence)} if follow is not None and run == follow["id"] and sequence == (follow.get("after") or 0) + 1:
            return {**follow, "after": sequence}
        case _:
            return follow


# --- [EXPORTS] --------------------------------------------------------------------------

__all__ = ["Engine", "OperationError"]
