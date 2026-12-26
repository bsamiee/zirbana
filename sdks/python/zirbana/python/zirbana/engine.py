"""Run the native engine from a Python program."""

from collections.abc import Awaitable, Callable, Mapping
from contextlib import suppress
from dataclasses import dataclass, field
from io import DEFAULT_BUFFER_SIZE
import os
from pathlib import Path
from subprocess import CompletedProcess, DEVNULL, PIPE, Popen, TimeoutExpired
import sys
from typing import cast, IO, TypedDict, Unpack
lazy from asyncio import create_task, gather, StreamReader, StreamWriter
lazy from asyncio.subprocess import create_subprocess_exec, Process
lazy from importlib.metadata import distribution, PackageNotFoundError
lazy from json import dumps, JSONDecodeError, loads
lazy from zirbana.operations import _PROGRESS_PREFIX, Operation, OperationResult, Progress

# --- [TYPES] ----------------------------------------------------------------------------


class _Streams(TypedDict, total=False):
    stdin: int | IO[bytes] | None
    stdout: int | IO[bytes] | None
    stderr: int | IO[bytes] | None


class OperationError(RuntimeError):
    """The engine stopped before it returned an operation result."""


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
        request = dumps(arguments).encode()
        child = await self.start_async("--progress", "none" if on_progress is None else "json", "internal", "operation", operation.name, stdin=PIPE, stdout=PIPE, stderr=PIPE)
        writer, output, errors = cast("tuple[StreamWriter, StreamReader, StreamReader]", (child.stdin, child.stdout, child.stderr))
        response = create_task(output.read())
        progress = create_task(_operations_progress(errors, on_progress))
        try:
            with suppress(BrokenPipeError, ConnectionResetError):
                writer.write(request)
                await writer.drain()
            writer.close()
            result, diagnostics = await gather(response, progress)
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
            return cast("OperationResult[Output]", loads(result))
        except (JSONDecodeError, UnicodeDecodeError) as error:
            details = f"\n{diagnostics}" if diagnostics else ""
            raise OperationError(f"Operation {operation.name} ended with {status} before returning a result{details}") from error


async def _operations_progress(stream: StreamReader, on_progress: Callable[[Progress], Awaitable[None] | None] | None) -> str:
    if on_progress is None:
        return (await stream.read()).decode(errors="replace").rstrip()
    prefix = _PROGRESS_PREFIX.encode()
    pending = bytearray()
    diagnostics: list[bytes] = []
    while chunk := await stream.read(DEFAULT_BUFFER_SIZE):
        *lines, tail = chunk.split(b"\n")
        for line in lines:
            pending.extend(line)
            if pending.startswith(prefix):
                action = on_progress(cast("Progress", loads(pending[len(prefix) :])))
                if action is not None:
                    await action
            else:
                diagnostics.append(bytes(pending))
            pending.clear()
        pending.extend(tail)
    return b"\n".join((*diagnostics, pending)).decode(errors="replace").rstrip()


# --- [EXPORTS] --------------------------------------------------------------------------

__all__ = ["Engine", "OperationError"]
