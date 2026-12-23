"""Type-check declarations written by a Python consumer."""

import json
import os
from pathlib import Path
import subprocess
import sys
from textwrap import dedent

# --- [PUBLIC TYPES] ---------------------------------------------------------------------


def test_python_consumer_can_reference_declared_processes_and_rejects_incompatible_inputs(tmp_path: Path) -> None:
    """Accept attached process references and reject invalid builder arguments and records."""
    definition = tmp_path / "backend.py"
    source = dedent("""\
        from zirbana import Container, DaemonId, Files, Keep, app, backend, container, daemon, files, node, place, route

        web = app("web", node("./web"), processes={"http": {"port": 8080}})
        worker = app("worker", node("./worker"), needs={"catalog": web["processes"]["http"]})
        refresh = daemon("refresh", command=("refresh",))
        after_refresh = daemon("notify", command=("notify",), after=[refresh])
        exposed = route(web["processes"]["http"])
        assigned = place(web["processes"]["http"])
        retained = container("retained", image="busybox:1.37.0", keep={"restart": None})
        catalog = app("catalog", files("dist", node("./catalog")))
        studio = backend("studio", apps=[catalog, web, worker])

        positional_image = container("retained", "busybox:1.37.0")
        keyword_name = backend(backend="studio")
        daemon_without_name = daemon(command=("refresh",))
        omitted_image = container("retained")
        unknown_option = container("retained", image="busybox:1.37.0", replicas=2)
        container_dependency = daemon("notify", command=("notify",), after=[retained])
        text_dependency = daemon("notify", command=("notify",), after=["daemon:refresh"])
        invalid_policy: Keep = {"restart": "sometimes"}
        unknown_policy: Keep = {"backoff": "10s"}
        missing_folder: Files = {}
        invalid_base: Files = {"folder": "dist", "from": "bad"}
        text_identity: Container = {"id": "container:retained", "image": "busybox:1.37.0"}
        wrong_identity: Container = {"id": DaemonId("daemon:refresh"), "image": "busybox:1.37.0"}
        unattached_process = route({"port": 8080})
        """)
    definition.write_text(source, encoding="utf-8")
    result = subprocess.run(
        (sys.executable, "-m", "pyright", "--outputjson", str(definition)),
        cwd=tmp_path,
        env={**os.environ, "PYTHONPATH": str(Path(__file__).resolve().parents[4] / "sdks/python/zirbana/python")},
        capture_output=True,
        encoding="utf-8",
        timeout=30,
        check=False,
    )

    assert result.returncode == 1, result.stdout + result.stderr
    lines = source.splitlines()
    diagnostics = json.loads(result.stdout)["generalDiagnostics"]
    found = [
        (Path(entry["file"]), lines[entry["range"]["start"]["line"]].split("=")[0].split(":")[0].strip(), entry["rule"])
        for entry in diagnostics
        if entry["severity"] == "error"
    ]
    assert sorted(found) == sorted(
        (definition.resolve(), binding, rule)
        for binding, rule in {
            "positional_image": "reportCallIssue",
            "keyword_name": "reportCallIssue",
            "daemon_without_name": "reportCallIssue",
            "omitted_image": "reportCallIssue",
            "unknown_option": "reportCallIssue",
            "container_dependency": "reportArgumentType",
            "text_dependency": "reportArgumentType",
            "invalid_policy": "reportAssignmentType",
            "unknown_policy": "reportAssignmentType",
            "missing_folder": "reportAssignmentType",
            "invalid_base": "reportAssignmentType",
            "text_identity": "reportAssignmentType",
            "wrong_identity": "reportAssignmentType",
            "unattached_process": "reportArgumentType",
        }.items()
    ), result.stdout
