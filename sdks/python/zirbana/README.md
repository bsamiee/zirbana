# [ZIRBANA]

`zirbana` lets a team declare its backend in Python: the apps, the PostgreSQL databases, caches, buckets and queues they need, and the Linux machines that run them. `zirbana up` starts that definition on a laptop, and `zirbana apply` deploys it over SSH. Apps also use this package to send and handle jobs, and tests to get a real PostgreSQL database.

```sh
uv add zirbana
```

- Python 3.15 or later, on Linux (x64, arm64) or a Mac with Apple silicon
- Docker on your computer. [Without one](https://github.com/bsamiee/zirbana/blob/main/docs/design/development.md#06-docker), Zirbana installs it
- Psycopg to send jobs, which `uv add 'zirbana[postgres]'` installs

No version is on PyPI before the first release. Until then, [install the package from a checkout](#051-checkout).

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

`zirbana up` writes the module `app_resources` into the package of the app, and so does `zirbana generate`. `shop/shop/__main__.py` reads its connection from this module:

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

It answers `shop_db`. To [deploy](https://github.com/bsamiee/zirbana/blob/main/README.md#03-deploy), run `uv run zirbana plan production`, which shows what changes, and then `uv run zirbana apply production`.

Databases start empty under a new name, unless you state the old one in [`aliases`](https://github.com/bsamiee/zirbana/blob/main/docs/design/definition.md#021-aliases). Your computer records what is deployed in `~/.zirbana`, and no other computer can continue without that record. Name a [store](https://github.com/bsamiee/zirbana/blob/main/docs/design/definition.md#05-stores) in `state` before a second person deploys.

Apps need `zirbana` among their own dependencies only to send or handle jobs. [Shape](https://github.com/bsamiee/zirbana/blob/main/docs/SHAPE.md) explains the whole definition and lists [choices](https://github.com/bsamiee/zirbana/blob/main/docs/SHAPE.md#02-unsupported_choices) that no deployment carries out.

## [02]-[JOBS]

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

On an `AsyncConnection`, await `send`. On a connection with `autocommit`, open a transaction first, or the job stays when a later statement fails.

State the JSON Schema of the messages as `message` of the queue or stream in the definition. For a type checker, `send` then accepts that type alone, and `job.payload` of a `Job[ReceiptsMessage]` has it. The types check your code, not the jobs a queue already holds. Without a schema, both are `object`.

`work` runs an async handler for each job of a queue the app receives. Here `deliver` is a function of the app.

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

Jobs run at least once, and attempts of one job can overlap. `job.id` is the same on every attempt, so pass it to an outside service as its idempotency key.

- Raise to repeat a job after a wait, and return `Failed(reason)` to give up
- After 5 failed attempts, which can take only 15 seconds, a job is a dead letter. Set `retry` to survive longer outages
- Queues delete their dead letters after 7 days, unless `retention` states otherwise
- State a `handler_timeout`. Without one, a handler that hangs keeps its job and slot forever
- When you catch the error of a failed `job.step`, return `Failed` or `Retry`, as the attempt can no longer complete
- Let `CancelledError` pass. Handlers that catch it run on beside the next attempt
- After SIGTERM, handlers have 8 seconds to finish, or the time in `grace`. Jobs that did not finish run again
- Outside the main thread, or beside a SIGTERM handler of your own, pass an `asyncio.Event` as `shutdown` and set it to stop
- `work` raises when its database refuses it or its engine ends. Let the process exit, and its container starts again

Record each effect of a job as a step. Steps run side by side, and an effect can take steps of its own. `charge`, `label` and `mail` are async functions of the app.

```python
async def handle(job: Job) -> None:
    payment, printed = await asyncio.gather(
        job.step("charge", lambda: charge(job.payload, f"{job.id}/charge")),
        job.step("label", lambda: label(job.payload)),
    )
    await job.sleep(timedelta(hours=1))
    await job.step("mail", lambda: mail(payment, printed, f"{job.id}/mail"))
```

Pass `job.id` with the name of the step as the key of an outside service, as an effect that was not recorded runs again.

- After a retry the handler starts from its first line, and recorded steps return their result without running
- Give an inner step a name that no other step of the job has
- `sleep` and `wait` suspend the job once the steps before them are recorded. Inside an effect they are refused
- When a step fails, the ones beside it are still recorded. Later calls of `step`, `sleep` and `wait` in that attempt fail too

[Jobs and streams](https://github.com/bsamiee/zirbana/blob/main/docs/design/jobs-and-streams.md) explains queues, workflows, schedules and streams. Read it before you change the [steps](https://github.com/bsamiee/zirbana/blob/main/docs/design/jobs-and-streams.md#05-workflows) of a handler, as open jobs can fail.

## [03]-[TEST]

`fixture` creates a PostgreSQL database for one scope and deletes it at the end of the scope.

```python
import psycopg
from zirbana import postgres
from zirbana.testing import fixture


def test_finds_a_similar_word() -> None:
    with fixture(postgres(extensions=["pg_trgm"])) as db, psycopg.connect(db.pool_url) as connection:
        assert connection.execute("SELECT similarity('guest', 'guests') > 0.5").fetchone() == (True,)
```

For the tables, extensions and settings of an app, pass `fixtures.db` from its `app_resources` in place of `postgres(...)`. [Development](https://github.com/bsamiee/zirbana/blob/main/docs/design/development.md#05-fixtures) lists what a fixture contains and what it cannot test.

- Fixtures hold no rows and no queue. Test jobs and other services under `uv run zirbana exec app:shop -- <command>`
- `instance="own"` starts a server for one fixture, to count connections or change logins
- Tests that start outside the project pass `engine=Engine(directory="/srv/studio")`
- `fixture` blocks while the database starts, also in an async test

## [04]-[COMMANDS]

`Engine` runs any [command](https://github.com/bsamiee/zirbana/blob/main/cli/README.md) from a program.

```python
import json
from zirbana.engine import Engine

engine = Engine(directory="/srv/studio")
plan = engine.run("plan", "production", "--json")
plan.check_returncode()
print(json.loads(plan.stdout))
```

- `run` does not raise when a command fails, so look at its [exit status](https://github.com/bsamiee/zirbana/blob/main/cli/README.md#03-results)
- `start` returns a `Popen`, for `logs --follow` and commands that need a terminal

When you stop an `apply`, a part of its changes is made. [Repeat it](https://github.com/bsamiee/zirbana/blob/main/cli/README.md#041-apply_stopped) for the rest.

## [05]-[ENGINE]

Commands, workers and fixtures run in the engine, a native program. The wheel contains it. `executable` of an `Engine` names another one.

Update `zirbana` in the project and in each app that handles jobs together. The engine refuses a definition of another version, and a worker whose protocol differs.

### [05.1]-[CHECKOUT]

Install the package from the checkout. This compiles the engine, so run it in the [shell of the repository](https://github.com/bsamiee/zirbana/blob/main/README.md#02-run), which has Rust.

```sh
uv add --editable '/path/to/zirbana/sdks/python/zirbana[postgres]'
```

Images cannot hold a package from a folder outside the project. Run a worker on your computer instead, with `uv run zirbana exec app:mail -- python -m mail`.
