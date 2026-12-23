"""Invoke the native engine from a Python program."""

from collections.abc import Mapping
from dataclasses import dataclass
from importlib.metadata import files, PackageNotFoundError
import os
from pathlib import Path
from subprocess import CompletedProcess, DEVNULL, run
import sys
from sysconfig import get_path

# --- [OPERATIONS] ----------------------------------------------------------------------


def _executable() -> Path:
    name = __name__.partition(".")[0]
    try:
        recorded = files(name) or ()
    except PackageNotFoundError:
        recorded = ()
    return next(
        (Path(str(file.locate())) for file in recorded if file.name == name),
        Path(get_path("scripts"), name),
    )


@dataclass(frozen=True, slots=True, kw_only=True)
class Engine:
    """The native engine and the working directory and environment its commands inherit."""

    directory: str | os.PathLike[str] | None = None
    executable: str | os.PathLike[str] | None = None
    environment: Mapping[str, str] | None = None

    def run(self, *arguments: str, timeout: float | None = None) -> CompletedProcess[bytes]:
        """Run a command and return its exit status and both output streams as bytes."""
        binary = self.executable if self.executable is not None else _executable()
        inherited = {**os.environ, **(self.environment or {})}
        path = os.pathsep.join(filter(None, (str(Path(sys.executable).parent), inherited.get("PATH"))))
        return run(
            (binary, *arguments),
            cwd=self.directory,
            env={**inherited, "PATH": path},
            stdin=DEVNULL,
            capture_output=True,
            check=False,
            timeout=timeout,
        )
