"""Exercise declaration execution and the source locations it publishes."""

from collections import Counter
import json
import os
from pathlib import Path
import subprocess
import sys
from textwrap import dedent
import tomllib
import pytest

# --- [FIXTURES] -------------------------------------------------------------------------

RELEASE = tomllib.loads((Path(__file__).resolve().parents[4] / "Cargo.toml").read_text(encoding="utf-8"))["workspace"]["package"]["version"]


@pytest.fixture
def project(request: pytest.FixtureRequest, tmp_path: Path) -> Path:
    """Write the requested files into an isolated project."""
    folder = tmp_path / "project"
    for name, source in request.param.items():
        file = folder / name
        file.parent.mkdir(parents=True, exist_ok=True)
        file.write_text(dedent(source).lstrip("\n"), encoding="utf-8")
    return folder


def evaluate(project: Path, *arguments: str) -> tuple[subprocess.CompletedProcess[str], Path]:
    """Run the declaration in its project and return the process result and output directory."""
    written = project.with_name("written")
    written.mkdir()
    result = subprocess.run(
        (sys.executable, "-m", "zirbana.definition", *arguments),
        cwd=project,
        env={**os.environ, "ZIRBANA_OUTDIR": str(written)},
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        encoding="utf-8",
        timeout=15,
        check=False,
    )
    return result, written


# --- [DOCUMENT] -------------------------------------------------------------------------

@pytest.mark.parametrize(
    ("project", "document", "sites", "stdout"),
    [
        pytest.param(
            {
                "backend.py": """\
                    from collections import UserList
                    from types import MappingProxyType
                    from zirbana import app, backend, container, daemon, ephemeral, files, node, secret
                    primary, fallback = secret(), secret()
                    build = node("./catalog", env={"PRIMARY": primary, "FALLBACK": fallback, "INLINE": secret()})
                    shop = app(
                        "shop",
                        files("dist", build),
                        processes={"web": {"entry": ("node", "serve.js"), "port": 8080}},
                        settings={"catalogToken": primary, "spareToken": fallback},
                    )
                    preview = app("preview", build, needs={"catalog": shop["processes"]["web"]}, settings={"previewToken": primary, "previewFallback": fallback})
                    ingest = daemon("ingest", command=("import-feed", "daily"), env={})
                    finish = daemon("finish", command=("publish-feed",), after=UserList([ingest]))
                    env = MappingProxyType({"MODE": ""})
                    keep = MappingProxyType({"attempts": 0, "restart": None})
                    scratch = eval('container("scratch", image="busybox:1.37.0", command=(), env=env, keep=keep, lifetime=ephemeral())')
                    retained = container("retained", image="busybox:1.37.0", command=None, env=env)
                    studio = backend("studio", apps=UserList([shop, preview]), local=MappingProxyType({"containers": [scratch, retained], "daemons": [ingest, finish]}))
                    selected = studio
                    """,
            },
            {
                "backend": "studio",
                "apps": [
                    {
                        "id": "app:shop",
                        "source": {
                            "files": {
                                "folder": "dist",
                                "from": {"node": {"folder": "./catalog", "env": {"PRIMARY": "catalogToken", "FALLBACK": "spareToken", "INLINE": "secret"}}},
                            },
                        },
                        "processes": {"web": {"entry": ["node", "serve.js"], "port": 8080}},
                        "settings": {"catalogToken": "secret", "spareToken": "secret"},
                    },
                    {
                        "id": "app:preview",
                        "source": {"node": {"folder": "./catalog", "env": {"PRIMARY": "previewToken", "FALLBACK": "previewFallback", "INLINE": "secret"}}},
                        "needs": {"catalog": {"app": "app:shop", "process": "web"}},
                        "settings": {"previewToken": "secret", "previewFallback": "secret"},
                    },
                ],
                "local": {
                    "containers": [
                        {"id": "container:scratch", "image": "busybox:1.37.0", "command": [], "env": {"MODE": ""}, "keep": {"attempts": 0, "restart": None}, "lifetime": "ephemeral"},
                        {"id": "container:retained", "image": "busybox:1.37.0", "command": None, "env": {"MODE": ""}},
                    ],
                    "daemons": [
                        {"id": "daemon:ingest", "command": ["import-feed", "daily"], "env": {}},
                        {"id": "daemon:finish", "command": ["publish-feed"], "after": ["daemon:ingest"]},
                    ],
                },
            },
            [
                ((), "backend.py", 19),
                (("apps", 0), "backend.py", 6),
                (("apps", 0, "source"), "backend.py", 8),
                (("apps", 0, "source", "files", "from"), "backend.py", 5),
                (("apps", 0, "processes", "web"), "backend.py", 6),
                (("apps", 1), "backend.py", 12),
                (("apps", 1, "source"), "backend.py", 5),
                (("local", "containers", 0), "backend.py", 17),
                (("local", "containers", 1), "backend.py", 18),
                (("local", "daemons", 0), "backend.py", 13),
                (("local", "daemons", 1), "backend.py", 14),
            ],
            "",
            id="shared-build-each-apps-settings-and-original-source-lines",
        ),
        pytest.param(
            {
                "backend.py": """\
                    from enum import Enum
                    import os
                    import pickle
                    lazy from parts.studio import portfolio

                    class Stage(Enum):
                        DRAFT = "draft"

                    print(pickle.loads(pickle.dumps(Stage.DRAFT)).value)
                    os.chdir("parts")
                    """,
                "backend/__init__.py": 'raise RuntimeError("the directory shadowed backend.py")\n',
                "parts/studio.py": """\
                    from zirbana import app, backend, node, postgres

                    web = app("web", node("./web"), needs={"db": postgres()})
                    portfolio = backend("studio", apps=[web])
                    """,
            },
            {"backend": "studio", "apps": [{"id": "app:web", "source": {"node": {"folder": "./web"}}, "needs": {"db": {"postgres": {}}}}]},
            [
                ((), str(Path("parts") / "studio.py"), 4),
                (("apps", 0), str(Path("parts") / "studio.py"), 3),
                (("apps", 0, "needs", "db"), str(Path("parts") / "studio.py"), 3),
                (("apps", 0, "source"), str(Path("parts") / "studio.py"), 3),
            ],
            "draft\n",
            id="named-module-lazy-import-and-original-root-after-chdir",
        ),
    ],
    indirect=["project"],
)
def test_definition_writes_document_and_customer_source_locations(
    project: Path,
    document: dict[str, object],
    sites: list[tuple[tuple[str | int, ...], str, int]],
    stdout: str,
) -> None:
    """Relate every emitted source location to its original declaration line."""
    before = set(project.rglob("*"))
    result, written = evaluate(project, "backend.py")

    assert result.returncode == 0, result.stdout
    assert result.stdout == stdout
    assert set(project.rglob("*")) == before
    assert {file.name for file in written.iterdir()} == {"document.json", "written.json"}
    assert json.loads((written / "document.json").read_bytes()) == {"schema": RELEASE, **document}
    reported = json.loads((written / "written.json").read_bytes())
    assert Counter((tuple(path), file, line) for path, file, line in reported) == Counter(sites)


# --- [REFUSALS] -------------------------------------------------------------------------

@pytest.mark.parametrize(
    ("project", "arguments", "diagnostic"),
    [
        pytest.param(
            {"backend.py": 'raise RuntimeError("an unnamed definition ran")\n'},
            (),
            "no definition named: the engine starts this runner with the file it runs as its last argument",
            id="runner-requires-a-definition-path",
        ),
        pytest.param(
            {"backend.py": 'from zirbana import daemon\nprint("loading jobs")\njob = daemon("job", command=("collect",))\n'},
            ("backend.py",),
            "loading jobs\n`backend.py` declares no backend: no module-level value is one `backend(...)` returned",
            id="only-an-application-component",
        ),
        pytest.param(
            {
                "backend.py": """\
                    from zirbana import backend
                    studio = backend("studio")
                    preview = backend("preview")
                    """,
            },
            ("backend.py",),
            "`backend.py` declares 2 backends, `studio`, `preview`, where a definition declares one",
            id="two-distinct-declarations",
        ),
        pytest.param(
            {
                "backend.py": """\
                    from zirbana import app, backend, node
                    shop = app("shop", node("./shop"))
                    studio = backend("studio", apps=[shop])
                    shop["settings"] = {"loop": studio}
                    """,
            },
            ("backend.py",),
            "`backend.py` declares a backend JSON cannot hold: the value at `['apps'][0]['settings']['loop']` holds itself",
            id="cycle-in-a-nested-application-setting",
        ),
    ],
    indirect=["project"],
)
def test_runner_refuses_the_specific_definition_without_publishing_either_file(project: Path, arguments: tuple[str, ...], diagnostic: str) -> None:
    """Refuse an invalid declaration before publishing either output."""
    result, written = evaluate(project, *arguments)

    assert (result.returncode, result.stdout, list(written.iterdir())) == (1, f"{diagnostic}\n", [])


@pytest.mark.parametrize(
    ("project", "cause", "status"),
    [
        pytest.param(
            {
                "backend.py": 'from tasks import publish\nprint("running export")\npublish()\n',
                "tasks.py": 'def publish():\n    raise RuntimeError("catalog export failed")\n',
            },
            "RuntimeError: catalog export failed",
            1,
            id="imported-handler-throws-after-buffered-output",
        ),
        pytest.param(
            {"backend.py": "from zirbana import machines\n"},
            "ImportError: cannot import name 'machines'",
            1,
            id="unavailable-sdk-import",
        ),
        pytest.param(
            {"backend.py": 'from zirbana import backend\nstudio = backend("studio"\n'},
            "SyntaxError: '(' was never closed",
            1,
            id="cannot-compile-backend-source",
        ),
        pytest.param(
            {
                "backend.py": """\
                    import sys
                    sys.excepthook = lambda kind, error, _: print(f"reported {kind.__name__}: {error}", file=sys.stderr)
                    raise RuntimeError("catalog export failed")
                    """,
            },
            "reported RuntimeError: catalog export failed",
            1,
            id="project-exception-hook",
        ),
        pytest.param(
            {"backend.py": 'from zirbana import place\nplace({"entry": ["serve.js"]})\n'},
            "TypeError: place(): `thing` takes container, daemon, or instance as a builder returned it, a row as a builder returned it, or postgres, bucket, cache, kv, stream, or identity uncalled, and was given {'entry': ['serve.js']}",
            1,
            id="unattached-process-row",
        ),
        pytest.param(
            {"backend.py": 'from zirbana import backend\nstudio = backend("studio")\nprint("catalog export cancelled")\nraise SystemExit(23)\n'},
            "catalog export cancelled",
            23,
            id="explicit-exit-before-publication",
        ),
    ],
    indirect=["project"],
)
def test_failed_definition_preserves_native_python_status_and_output(project: Path, cause: str, status: int) -> None:
    """Preserve the native exit status and diagnostic when a definition fails."""
    before = set(project.rglob("*"))
    result, written = evaluate(project, "backend.py")
    native = subprocess.run(
        (sys.executable, "-B", "backend.py"),
        cwd=project,
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        encoding="utf-8",
        timeout=15,
        check=False,
    )

    assert (native.returncode, result.returncode) == (status, status), result.stdout
    assert result.stdout == native.stdout
    assert cause in result.stdout
    assert list(written.iterdir()) == []
    assert set(project.rglob("*")) == before
