"""Run the native engine from a Python program."""

from asyncio.subprocess import create_subprocess_exec, Process
from collections.abc import Mapping
from dataclasses import dataclass, field
from importlib.metadata import files, PackageNotFoundError
import os
from pathlib import Path
from subprocess import CompletedProcess, DEVNULL, Popen, run
import sys
from sysconfig import get_path
from typing import IO

# --- [TYPES] ----------------------------------------------------------------------------


def _executable() -> str | Path:
    name = __name__.partition(".")[0]
    try:
        recorded = files(name) or ()
    except PackageNotFoundError:
        return name
    return next((Path(str(file.locate())) for file in recorded if file.name == name), Path(get_path("scripts"), name))


@dataclass(frozen=True, slots=True, kw_only=True)
class Engine:
    """The native engine, and the working directory and environment its commands start in."""

    directory: str | os.PathLike[str] | None = None
    environment: Mapping[str, str] = frozendict()
    executable: str | os.PathLike[str] = field(default_factory=_executable)

    @property
    def _inherited(self) -> dict[str, str]:
        inherited = {**os.environ, **self.environment}
        return {**inherited, "PATH": os.pathsep.join(filter(None, (str(Path(sys.executable).parent), inherited.get("PATH"))))}

    def start(self, *arguments: str, stdin: int | IO[bytes] | None = None, stdout: int | IO[bytes] | None = None, stderr: int | IO[bytes] | None = None) -> Popen[bytes]:
        """Start a command on this program's own streams, or on the ones given."""
        return Popen((self.executable, *arguments), cwd=self.directory, env=self._inherited, stdin=stdin, stdout=stdout, stderr=stderr)

    async def start_async(self, *arguments: str, stdin: int | IO[bytes] | None = None, stdout: int | IO[bytes] | None = None, stderr: int | IO[bytes] | None = None) -> Process:
        """Start a command with streams that the event loop can drive."""
        return await create_subprocess_exec(self.executable, *arguments, cwd=self.directory, env=self._inherited, stdin=stdin, stdout=stdout, stderr=stderr)

    def run(self, *arguments: str, timeout: float | None = None) -> CompletedProcess[bytes]:
        """Run a command and return its exit status and both output streams as bytes."""
        return run((self.executable, *arguments), cwd=self.directory, env=self._inherited, stdin=DEVNULL, capture_output=True, check=False, timeout=timeout)


# --- [EXPORTS] --------------------------------------------------------------------------

__all__ = ["Engine"]
