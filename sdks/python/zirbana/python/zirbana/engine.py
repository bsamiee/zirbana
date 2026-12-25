"""Run the native engine from a Python program."""

from collections.abc import Mapping
from dataclasses import dataclass, field
import os
from pathlib import Path
from subprocess import CompletedProcess, DEVNULL, PIPE, Popen, TimeoutExpired
import sys
from typing import IO, TypedDict, Unpack
lazy from asyncio.subprocess import create_subprocess_exec, Process
lazy from importlib.metadata import distribution, PackageNotFoundError

# --- [TYPES] ----------------------------------------------------------------------------


class _Streams(TypedDict, total=False):
    stdin: int | IO[bytes] | None
    stdout: int | IO[bytes] | None
    stderr: int | IO[bytes] | None


class _AsyncStreams(_Streams, total=False):
    limit: int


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
    def _inherited(self) -> dict[str, str]:
        inherited = {**os.environ, **self.environment}
        interpreter = str(Path(sys.executable).parent) if sys.executable else None
        return {**inherited, "PATH": os.pathsep.join(filter(None, (interpreter, inherited.get("PATH"))))}

    def start(self, *arguments: str, **streams: Unpack[_Streams]) -> Popen[bytes]:
        """Start a command on this program's own streams, or on the ones given."""
        return Popen((self.executable, *arguments), cwd=self.directory, env=self._inherited, **streams)

    async def start_async(self, *arguments: str, **streams: Unpack[_AsyncStreams]) -> Process:
        """Start a command with streams that the event loop can drive. `limit` is the longest line its readers accept."""
        return await create_subprocess_exec(self.executable, *arguments, cwd=self.directory, env=self._inherited, **streams)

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


# --- [EXPORTS] --------------------------------------------------------------------------

__all__ = ["Engine"]
