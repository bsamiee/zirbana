"""Exercise the Python engine through an actual child process."""

import json
import os
from pathlib import Path
import subprocess
import sys
from textwrap import dedent
import pytest
from zirbana.engine import Engine

# --- [TESTS] ----------------------------------------------------------------------------


def test_engine_run_preserves_arguments_context_streams_and_exit_status(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    """Keep original arguments, merged environment, working directory and raw output."""
    directory = tmp_path / "studio workspace"
    directory.mkdir()
    executable = tmp_path / "engine executable"
    executable.symlink_to(sys.executable)
    command = dedent("""\
        import json
        import os
        from pathlib import Path
        import sys

        facts = {
            "args": sys.argv[1:],
            "cwd": str(Path.cwd()),
            "mode": os.environ["ZIRBANA_TEST_MODE"],
            "region": os.environ["ZIRBANA_TEST_REGION"],
            "path": os.environ["PATH"],
            "stdin": sys.stdin.buffer.read().hex(),
        }
        sys.stdout.buffer.write(json.dumps(facts).encode("utf-8"))
        sys.stderr.buffer.write(b"engine status: \\xff")
        sys.exit(37)
        """)
    monkeypatch.setenv("ZIRBANA_TEST_MODE", "default")
    monkeypatch.setenv("ZIRBANA_TEST_REGION", "west")
    path = str(tmp_path / "additional executables")
    engine = Engine(directory=directory, executable=executable, environment={"PATH": path, "ZIRBANA_TEST_MODE": "production"})

    result = engine.run("-c", command, "plan", "region with spaces", "--json", "", timeout=15)

    assert (result.returncode, result.stderr) == (37, b"engine status: \xff")
    assert isinstance(result.stdout, bytes)
    assert json.loads(result.stdout) == {
        "args": ["plan", "region with spaces", "--json", ""],
        "cwd": str(directory.resolve()),
        "mode": "production",
        "region": "west",
        "path": os.pathsep.join((str(Path(sys.executable).parent), path)),
        "stdin": "",
    }


def test_started_command_writes_to_the_given_streams_as_it_runs(tmp_path: Path) -> None:
    """Exchange lines with a command before it ends."""
    engine = Engine(directory=tmp_path, executable=sys.executable)
    command = "import os\nprint(os.getcwd(), flush=True)\nprint(input()[::-1])"

    with engine.start("-c", command, stdin=subprocess.PIPE, stdout=subprocess.PIPE) as process:
        assert process.stdin is not None
        assert process.stdout is not None
        assert process.stdout.readline() == f"{tmp_path.resolve()}\n".encode()
        process.stdin.write(b"studio\n")
        process.stdin.close()
        assert process.stdout.read() == b"oiduts\n"
    assert process.returncode == 0


def test_engine_deadline_terminates_and_reaps_the_started_process(tmp_path: Path) -> None:
    """Report partial output and leave no waitable child after timeout."""
    deadline = 2
    command = dedent(f"""\
        import os
        import sys
        from threading import Event

        print(os.getpid(), flush=True)
        print("operation started", file=sys.stderr, flush=True)
        Event().wait({deadline * 3})
        """)
    engine = Engine(directory=tmp_path, executable=sys.executable)

    with pytest.raises(subprocess.TimeoutExpired) as expired:
        engine.run("-c", command, timeout=deadline)

    assert expired.value.cmd == (sys.executable, "-c", command)
    assert expired.value.timeout == deadline
    assert expired.value.stderr == b"operation started\n"
    assert isinstance(expired.value.stdout, bytes)
    with pytest.raises(ChildProcessError):
        os.waitpid(int(expired.value.stdout), os.WNOHANG)
