"""Run the native engine from a Python program."""

from collections.abc import Mapping
from dataclasses import dataclass, field
import os
from pathlib import Path
from subprocess import CompletedProcess, DEVNULL, PIPE, Popen
import sys
from typing import IO, TypedDict, Unpack
lazy from asyncio.subprocess import create_subprocess_exec, Process
lazy from importlib.metadata import distribution, PackageNotFoundError

# --- [TYPES] ----------------------------------------------------------------------------


class _Streams(TypedDict, total=False):
    stdin: int | IO[bytes] | None
    stdout: int | IO[bytes] | None
    stderr: int | IO[bytes] | None


def _executable() -> Path:
    """Find the binary the wheel installed, through its record or in the `bin` folder of a `--target` install. From a source checkout, `PATH` holds it."""
    name = __name__.partition(".")[0]
    try:
        installed = distribution(name)
    except PackageNotFoundError:
        return Path(name)
    recorded = (Path(str(file.locate())) for file in installed.files or () if file.name == name)
    return next(filter(Path.is_file, recorded), Path(str(installed.locate_file("bin")), name))


@dataclass(frozen=True, slots=True, kw_only=True)
class Engine:
    """The native engine, and the working directory and environment its commands start in."""

    directory: str | os.PathLike[str] | None = None
    environment: Mapping[str, str] = frozendict()
    executable: str | os.PathLike[str] = field(default_factory=_executable)

    @property
    def _inherited(self) -> dict[str, str]:
        inherited = {**os.environ, **self.environment}
        return {**inherited, "PATH": os.pathsep.join((str(Path(sys.executable).parent), inherited.get("PATH", os.defpath)))}

    def start(self, *arguments: str, **streams: Unpack[_Streams]) -> Popen[bytes]:
        """Start a command on this program's own streams, or on the ones given."""
        return Popen((self.executable, *arguments), cwd=self.directory, env=self._inherited, **streams)

    async def start_async(self, *arguments: str, limit: int = 2**16, **streams: Unpack[_Streams]) -> Process:
        """Start a command with streams that the event loop can drive. `limit` is the longest line its readers accept."""
        return await create_subprocess_exec(self.executable, *arguments, cwd=self.directory, env=self._inherited, limit=limit, **streams)

    def run(self, *arguments: str, timeout: float | None = None) -> CompletedProcess[bytes]:
        """Run a command and return its exit status and both output streams as bytes. Past `timeout` seconds, ask it to stop and wait until it has."""
        with self.start(*arguments, stdin=DEVNULL, stdout=PIPE, stderr=PIPE) as child:
            try:
                output, errors = child.communicate(timeout=timeout)
            except BaseException:
                child.terminate()
                child.communicate()
                raise
            return CompletedProcess(child.args, child.returncode, output, errors)


# --- [EXPORTS] --------------------------------------------------------------------------

__all__ = ["Engine"]
