# [ZIRBANA]

`zirbana` lets a team declare its backend in Python: the apps, the PostgreSQL databases, caches, buckets and queues they need, and the Linux machines that run them. `zirbana up` starts that definition on a laptop, and `zirbana apply` deploys it over SSH. Apps also use this package to send and handle jobs, and tests to get a real PostgreSQL database.

```sh
uv add zirbana
```

- Python 3.15 or later, on Linux (x64, arm64) or a Mac with Apple silicon
- Docker for everything that runs on your computer. [Without one](https://github.com/bsamiee/zirbana/blob/main/docs/design/development.md#06-docker), Zirbana installs it
- [Engine](#06-engine), a native program which the wheel contains and which provides the `zirbana` command
- Psycopg to send jobs, which `uv add 'zirbana[postgres]'` installs

No version is on PyPI before the first release. Until then, [install the package from a checkout](#061-checkout).

## [01]-[DECLARE]

Write `backend.py` in the folder of your project. `project` is the backend, here with one app and its database.

```python
from zirbana import app, backend, environment, machine, postgres, python, ssh

shop = app(
    "shop",
    python("./shop"),
    resources={"db": postgres()},
    processes={"web": {"entry": ["python", "-m", "shop"], "port": 8080}},
)
host = machine("web", ssh(host="203.0.113.7"))

project = backend("studio", shop, environment("production", host))
```

In `shop/shop/__main__.py`, the app reads its connection from a module that Zirbana generates:

```python
from http.server import BaseHTTPRequestHandler, HTTPServer
import os
import psycopg
from shop.app_resources import get_db


class Handler(BaseHTTPRequestHandler):
    def do_GET(self) -> None:
        with psycopg.connect(get_db().pool_url) as db:
            name = db.info.dbname
        self.send_response(200)
        self.end_headers()
        self.wfile.write(name.encode())


HTTPServer(("0.0.0.0", int(os.environ["PORT"])), Handler).serve_forever()
```

`shop` is a uv project that depends on `psycopg[binary]`, and `uv.lock` stands in its folder or above. Start everything, and ask the app from a second terminal:

```sh
uv run zirbana up
curl http://127.0.0.1:8080/
```

It answers `shop_db`. [Deployment](https://github.com/bsamiee/zirbana/blob/main/README.md#03-deploy) to the machine takes its SSH key and `uv run zirbana apply production`.

Suppliers have a module each, such as `from zirbana import aws`. [Shape](https://github.com/bsamiee/zirbana/blob/main/docs/SHAPE.md) explains the whole definition.

## [02]-[APP_ACCESS]

`zirbana generate` writes `app_resources/__init__.py` into the package of each app, and `up` does so before it starts them. The module imports nothing from this package, so an app needs `zirbana` among its own dependencies only to send or handle jobs.

- Readers such as `get_db()` name every variable that is missing. `uv run zirbana exec app:shop -- <command>` runs a program with all of them
- With `postgres(queries="./queries")`, `cursor.execute(*queries.db.search(term))` runs `search.sql` on a Psycopg `RawCursor`

## [03]-[JOBS]

Pass the connection with the open transaction to `send`. Its rows and the job commit together, or neither does.

```python
from datetime import timedelta
import psycopg
from shop.app_resources import get_db, get_receipts
from zirbana.jobs import send


def place_order(order: str) -> None:
    with psycopg.connect(get_db().pool_url) as db:
        db.execute("INSERT INTO orders (id) VALUES (%s)", (order,))
        send(db, get_receipts(), {"order": order}, delay=timedelta(minutes=5))
```

On an `AsyncConnection`, await `send` and `signal`. If the connection is lost during the commit, look for the row before you repeat the transaction. When it is there, the job is too.

`work` runs an async handler for each job of a queue the app receives, up to `slots` at once. Here `deliver` is a function of the app.

```python
import asyncio
from datetime import timedelta
from mail.app_resources import get_receipts
from mail.delivery import deliver
from zirbana.jobs import Job, work


async def handle(job: Job) -> None:
    await deliver(job.payload, idempotency_key=job.id)


asyncio.run(work(get_receipts(), handle, slots=10, handler_timeout=timedelta(minutes=2)))
```

Jobs run at least once. When a worker dies after the mail left and before the database recorded it, the job runs again. `job.id` is the same on every attempt, so pass it to an outside service as its idempotency key. [Jobs and streams](https://github.com/bsamiee/zirbana/blob/main/docs/design/jobs-and-streams.md) covers retries, workflows, schedules and streams, and what a change of a handler does to open jobs.

- Handlers that return nothing complete their job. An exception repeats it after a wait, with the error as its reason
- Return `Retry(timedelta(minutes=10))` to choose the wait, or `Failed(reason)` to keep the job as a dead letter without another attempt
- Handlers are cancelled when `handler_timeout` passed, a shutdown ran out of time or another worker took the job. The job runs again, even if the handler completes
- State a `handler_timeout`. Without one, a handler that hangs keeps its slot forever
- After SIGTERM, running handlers have 8 seconds to finish, which `grace` changes. A second one ends the process
- Pass an `asyncio.Event` as `shutdown` to start this shutdown yourself. Outside the main thread, or beside a SIGTERM handler of your own, `work` needs it
- Cancelling `work` starts the same shutdown. Cancelling it again kills the engine and waits for the cleanup of the handlers
- `work` returns after that shutdown. It raises when the database refuses it or its engine ends, so let the process exit and start again
- `job.step(name, effect)` takes an async function and returns what JSON keeps of the result, so a tuple comes back as a list
- Attempts cannot complete after a step whose effect raised. If you catch its error, return `Failed` or `Retry`
- `job.wait(name, timeout=...)` returns the payload of the signal and raises `TimeoutError` without one
- When the program uses OpenTelemetry, a handler runs in the trace of its sender

## [04]-[TEST]

`fixture` creates a PostgreSQL database for one scope and deletes it at the end of the scope. It works in every test runner.

```python
import psycopg
from zirbana import postgres
from zirbana.testing import fixture


def test_finds_a_similar_word() -> None:
    with fixture(postgres(extensions=["pg_trgm"])) as db, psycopg.connect(db.pool_url) as connection:
        assert connection.execute("SELECT similarity('guest', 'guests') > 0.5").fetchone() == (True,)
```

For the tables, extensions and settings of an app, pass `fixtures.db` from its `app_resources` in place of `postgres(...)`.

Fixtures of one test process share a server, each with its own database. The server holds its data in memory with `fsync` off, so no fixture can test a crash. [Development](https://github.com/bsamiee/zirbana/blob/main/docs/design/development.md#05-fixtures) lists what a fixture contains.

- Fixtures hold no rows and no queue, so `send` fails in them. Run such a test under `uv run zirbana exec app:shop -- <command>`
- `instance="own"` starts a server for one fixture, to count connections or change logins
- `FixtureError` holds the reason of the engine when it refuses a fixture, with its `code` and `data`
- Tests that start outside the project pass `engine=Engine(directory="/srv/studio")`
- `fixture` blocks while the database starts, also in an async test

## [05]-[OPERATE]

`Engine` runs any [command](https://github.com/bsamiee/zirbana/blob/main/cli/README.md) from a program.

```python
import json
from zirbana.engine import Engine

engine = Engine(directory="/srv/studio")
plan = engine.run("plan", "production", "--json")
plan.check_returncode()
print(json.loads(plan.stdout))
```

- `run` returns both output streams as bytes and the [exit status](https://github.com/bsamiee/zirbana/blob/main/cli/README.md#03-results), also of a command that failed
- Past `timeout` seconds, `run` asks the engine to stop, waits until it has and raises `TimeoutExpired` with what it wrote
- Repeat an `apply` that was stopped. It [continues with what is missing](https://github.com/bsamiee/zirbana/blob/main/cli/README.md#041-apply_stopped)
- `start` returns a `Popen` on the program's own streams, for `logs --follow` and commands that need a terminal. `start_async` returns an `asyncio` process
- `environment` adds variables to those of the program
- `Engine` runs `backend.py` with the Python of the program, as it puts the folder of that interpreter first on `PATH`

## [06]-[ENGINE]

`work`, `fixture` and `Engine` all start the engine. They take the first of these:
1. `executable` of the `Engine`, as a path or a name on `PATH`
2. `zirbana` as the installed wheel recorded it, in the `bin` folder of the environment
3. `bin/zirbana` in the target of `pip install --target`

Without one, `Engine()` raises `FileNotFoundError`. It does not look for `zirbana` on `PATH` by itself.

Package and engine have one version. The engine refuses a definition of another version, and a worker when the protocol between the two differs. A worker runs the engine from the environment of its own image, so update `zirbana` in the project and in each app that handles jobs together.

### [06.1]-[CHECKOUT]

Install the package from the checkout. This compiles the engine, so run it in the [shell of the repository](https://github.com/bsamiee/zirbana/blob/main/README.md#02-run), which has Rust.

```sh
uv add --editable '/path/to/zirbana/sdks/python/zirbana[postgres]'
```

Images cannot hold a package from a folder outside the project. Run a worker on your computer instead, with `uv run zirbana exec app:mail -- python -m mail`.
