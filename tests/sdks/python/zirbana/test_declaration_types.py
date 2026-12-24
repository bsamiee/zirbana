"""Type-check declarations written by a Python consumer."""

import json
from pathlib import Path
import subprocess
from textwrap import dedent

# --- [TESTS] ----------------------------------------------------------------------------


def test_python_consumer_can_reference_declared_processes_and_rejects_incompatible_inputs(tmp_path: Path) -> None:
    """Accept attached process references and reject invalid builder arguments and records."""
    definition = tmp_path / "backend.py"
    source = dedent("""\
        from zirbana import Container, DaemonId, Files, Keep, app, backend, container, daemon, environment, files, machine, node, place, route, ssh

        web = app("web", node("./web"), processes={"http": {"port": 8080}})
        worker = app("worker", node("./worker"), resources={"catalog": web["processes"]["http"]})
        refresh = daemon("refresh", command=("refresh",))
        after_refresh = daemon("notify", command=("notify",), after=[refresh])
        exposed = route(web["processes"]["http"])
        assigned = place(web["processes"]["http"])
        retained = container("retained", image="busybox:1.37.0", keep={"restart": None})
        catalog = app("catalog", files("dist", node("./catalog")))
        host = machine("host", ssh(host="server.example", user="deploy"))
        production = environment("production", host, retained, apps=[web, worker])
        project = backend("studio", catalog, web, worker, production)
        """)
    invalid = (
        ('positional_image = container("retained", "busybox:1.37.0")', "missing-argument", "too-many-positional-arguments"),
        ('keyword_name = backend(backend="studio")', "positional-only-parameter-as-kwarg"),
        ('daemon_without_name = daemon(command=("refresh",))', "missing-argument"),
        ('omitted_image = container("retained")', "missing-argument"),
        ('unknown_option = container("retained", image="busybox:1.37.0", replicas=2)', "unknown-argument"),
        ('container_dependency = daemon("notify", command=("notify",), after=[retained])', "invalid-argument-type"),
        ('text_dependency = daemon("notify", command=("notify",), after=["daemon:refresh"])', "invalid-argument-type"),
        ('invalid_policy: Keep = {"restart": "sometimes"}', "invalid-argument-type"),
        ('unknown_policy: Keep = {"backoff": "10s"}', "unknown-typed-dict-constructor-key"),
        ("missing_folder: Files = {}", "missing-typed-dict-key"),
        ('invalid_base: Files = {"folder": "dist", "from": "bad"}', "invalid-argument-type"),
        ('text_identity: Container = {"id": "container:retained", "image": "busybox:1.37.0"}', "invalid-argument-type"),
        ('wrong_identity: Container = {"id": DaemonId("daemon:refresh"), "image": "busybox:1.37.0"}', "invalid-argument-type"),
        ('unattached_process = route({"port": 8080})', "invalid-argument-type"),
    )
    definition.write_text(source + "".join(f"{line}\n" for line, *_ in invalid), encoding="utf-8")
    result = subprocess.run(("ty", "check", "--output-format", "sarif", definition), cwd=tmp_path, capture_output=True, encoding="utf-8", timeout=30, check=False)
    assert result.returncode == 1, result.stdout + result.stderr
    assert not result.stderr, result.stderr

    found = [
        (location["artifactLocation"]["uri"], location["region"]["startLine"], entry["level"], entry["ruleId"])
        for run in json.loads(result.stdout)["runs"]
        for entry in run["results"]
        for location in (entry["locations"][0]["physicalLocation"],)
    ]
    uri = definition.resolve().as_uri()
    expected = [(uri, index, "error", rule) for index, (_, *rules) in enumerate(invalid, len(source.splitlines()) + 1) for rule in rules]
    assert sorted(found) == sorted(expected), result.stdout
