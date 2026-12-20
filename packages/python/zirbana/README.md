# [ZIRBANA]

Declare a backend in Python and operate it with the engine included in the wheel.

## [01]-[DECLARE]

Install `zirbana` and write `backend.py` in your project directory.

```python
from zirbana import app, backend, node, postgres

studio = backend(
    "studio",
    apps=[app("portfolio", node("./apps/portfolio"), needs={"db": postgres()})],
)
```

Use `zirbana up` from the project directory to run a local session. Run `zirbana plan production --json` to inspect a declared environment named `production`.

## [02]-[OPERATE]

```python
import json
from pathlib import Path
from zirbana.engine import Engine

engine = Engine(directory=Path("/srv/studio"))
report = engine.run("plan", "production", "--json")
report.check_returncode()
plan = json.loads(report.stdout)
```

`run` returns a Python `CompletedProcess` with output bytes and the engine's status. Supply `timeout` in seconds when the operation has a deadline. The engine uses the binary installed with the package. Pass `executable` to select an installed engine explicitly.
