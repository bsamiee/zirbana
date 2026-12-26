# [ZIRBANA]

`zirbana` lets a team declare its backend in Python: the apps, the PostgreSQL databases, caches, buckets and queues they need, and the Linux machines that run them. `zirbana up` starts that definition on a laptop, and `zirbana apply` deploys it over SSH. Apps also use this package to send and handle jobs, and tests to get a real PostgreSQL database.

Download the [installation bundle](https://github.com/bsamiee/zirbana/blob/main/README.md#01-start) with GitHub CLI. For Python, use `uv` to install the command from the matching wheel. Set `platform` to `linux-x64`, `linux-arm64` or `darwin-arm64`.

```sh
uv tool install --python 3.15 "$bundle"/wheels/engine-"$platform"/*.whl
export PATH="$(uv tool dir --bin):$PATH"
export ZIRBANA_ENGINE_ASSETS="$bundle/engines"
```

- Python 3.15 or later, on Linux (x64, arm64) or a Mac with Apple silicon
- Docker on your computer. [Without one](https://github.com/bsamiee/zirbana/blob/main/docs/design/development.md#06-docker), Zirbana installs it
- Psycopg to send jobs or commit worker writes, included with the `postgres` extra

Use `zirbana` outside an active virtual environment to run `backend.py` with the tool's Python. To import the SDK from an app on both macOS and Linux, add `find-links = ["vendor/zirbana"]` to `[tool.uv]` in `pyproject.toml`. Keep the wheels and lockfile in the repository.

```sh
mkdir -p vendor/zirbana
cp "$bundle"/wheels/engine-*/*.whl vendor/zirbana/
uv add "zirbana[postgres]==$version"
```

To develop the SDK itself, [install it from a checkout](#051-checkout).

## [01]-[DECLARE]

Write `backend.py` in the folder of your project. `project` is the backend, here with one app and its database.

```python
from zirbana import app, backend, connection_field, environment, machine, postgres, python, ssh

shop = app(
    "shop",
    python("./shop"),
    resources={"db": postgres()},
    env={"DATABASE_URL": connection_field("db", "poolUrl")},
    processes={"web": {"entry": ["python", "-m", "shop"], "port": 8080}},
)
host = machine("web", ssh(host="203.0.113.7"))

project = backend("studio", shop, environment("production", host))
```

Database clients can read `DATABASE_URL` from the environment. Write `connection_field("db", "poolUrl", app=shop)` in a container or daemon that uses the shop's login.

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
zirbana up
curl http://127.0.0.1:8080/
```

It answers `shop_db`. To [deploy](https://github.com/bsamiee/zirbana/blob/main/README.md#04-deploy), run `zirbana plan production` to see what changes, then `zirbana apply production`.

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
        send(db, get_receipts(), {"order": order}, delay=timedelta(minutes=5), key=order, key_retention=timedelta(days=1))
```

On an `AsyncConnection`, await `send`. On a connection with `autocommit`, open a transaction first, or the job stays when a later statement fails.

Queues reserve `key` while a job is unfinished. Set `key_retention` to preserve the reservation after success, failure or cancellation, even past payload expiry. Duplicate sends return the original job ID in the receiving database. Forwarded sends return the outbox ID before the receiver checks for duplicates. Streams use keys for ordering and reject `key_retention`.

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

Jobs run at least once, and attempts of one job can overlap. For a single delivery, pass `job.id` to a supplier that deduplicates requests for the full retry period.

- Raise to repeat a job after a wait, and return `Failed(reason)` to give up
- After 5 failed attempts, which can take only 15 seconds, a job is a dead letter. Set `retry` to survive longer outages
- Dead letters stay until an operator releases them or monitoring releases them after alert delivery
- Released letters expire after the queue's `retention` from failure, seven days by default. Unresolved effects keep the letter from expiring
- Use the queue, `--job` and `--finished` from `queue dead` to replay, release or discard a failure
- `queue replay` resets attempts and keeps the job ID and steps. Cancellation or another job's reservation of the key blocks replay
- Resolve pending effects with the supplier before `queue discard` deletes their keys and receipts
- Seeking a stream back replaces delivery history and can repeat effects
- State a `handler_timeout`. Without one, a handler that hangs keeps its job and slot forever
- When you catch the error of a failed `job.step`, return `Failed` or `Retry`, as the attempt can no longer complete
- Let `CancelledError` pass. Handlers that catch it run on beside the next attempt
- After SIGTERM, handlers have 8 seconds to finish, or the time in `grace`. Jobs that did not finish run again
- Outside the main thread, or beside a SIGTERM handler of your own, pass an `asyncio.Event` as `shutdown` and set it to stop
- `work` raises when its database refuses it or its engine ends. Let the process exit, and its container starts again

Record work as steps. Ordinary steps can run side by side and call other steps. Here `quote`, `label` and `mail` are async functions of the app.

```python
async def handle(job: Job) -> None:
    price, printed = await asyncio.gather(
        job.step("quote", lambda: quote(job.payload)),
        job.step("label", lambda: label(job.payload)),
    )
    await job.sleep(timedelta(hours=1))
    await job.step("mail", lambda: mail(price, printed, job.idempotency_key("mail")))
```

`job.idempotency_key(name)` gives the same key anywhere in this job, including inside nested steps and across retries. Give each distinct request a distinct name.

- Retries restart the handler and read recorded results. Ordinary steps can repeat if the worker dies before recording them
- Calls of each name count within their enclosing step. Replaying a recorded parent skips its children
- Unfinished parents must read their recorded children again before finishing
- `sleep` and `wait` suspend the job once the steps before them are recorded. Inside an effect they are refused
- When a step fails, the ones beside it are still recorded. Later calls of `step`, `sleep` and `wait` in that attempt fail too

`step_in_transaction` records a result with the app's writes. Make `complete_in_transaction` the last operation to commit final writes with job completion. Both require the database that holds the job. Here Shop declares a private queue beside its orders table.

```python
from zirbana import postgres, queue

resources = {
    "db": postgres(),
    "receipts": queue(message={"type": "object", "properties": {"order": {"type": "string"}}, "required": ["order"]}),
}
```

Give each operation an idle psycopg `AsyncConnection`. Use the supplied connection for every write and let the SDK commit or roll back.

```python
import asyncio
from psycopg import AsyncConnection
from shop.app_resources import ReceiptsMessage, get_db, get_receipts
from shop.payments import charge_order, find_charge
from zirbana.jobs import Job, work


async def handle(job: Job[ReceiptsMessage]) -> None:
    order = job.payload["order"]

    async def reserve(transaction: AsyncConnection) -> None:
        await transaction.execute("UPDATE orders SET reserved = true WHERE id = %s", (order,))

    async with await AsyncConnection.connect(get_db().pool_url) as connection:
        await job.step_in_transaction("reserve", connection, reserve)

    payment = await job.step_external("charge", find_charge, lambda key: charge_order(order, key))

    async def complete(transaction: AsyncConnection) -> None:
        await transaction.execute("UPDATE orders SET receipt = %s WHERE id = %s", (payment["id"], order))

    async with await AsyncConnection.connect(get_db().pool_url) as connection:
        await job.complete_in_transaction(connection, complete)


asyncio.run(work(get_receipts(), handle))
```

`step_external` reserves a key for this occurrence of the step under its parent before calling `charge_order`. Pass that key to the supplier. After an interruption, `find_charge` receives the same key and any saved receipt. It must also work when the worker lost the reply before saving a receipt.

- You can call `step_external` inside `step` or `step_in_transaction`. Rolling back the database transaction leaves the supplier request in place
- Successful lookups skip dispatch. Supplier callbacks cannot run nested steps, sleeps or waits
- Return `EffectApplied(result, receipt)` for an applied charge. The receipt is optional
- Return `EffectUnknown(receipt)` to retry lookup with any saved receipt. `EffectUnknownError` reports the key and receipt
- Return `"absent"` only when lookup confirms no request exists and repeating the request is safe
- Timeouts and expired supplier records leave the outcome unknown
- New jobs get new effect keys. Keep one charge per order in application data if resubmissions can outlive the queue key
- After a lost commit reply, the SDK reads back the step or completion
- Let the worker retry after `CommitUnknownError`, which identifies the job and delivery if the lookup fails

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

- Fixtures hold no rows and no queue. Test jobs and other services under `zirbana exec app:shop -- <command>`
- `instance="own"` starts a server for one fixture, to count connections or change logins
- Tests that start outside the project pass `engine=Engine(directory="/srv/studio")`
- `fixture` blocks while the database starts, also in an async test

## [04]-[COMMANDS]

`Engine.invoke` takes typed operation arguments and returns a result or a failure with any partial result. Project commands search upward from `directory` for the nearest definition. This example starts a deployment and follows its run.

```python
import asyncio
from zirbana.engine import Engine
from zirbana.operations import APPLY, RUN_FOLLOW

async def main() -> None:
    engine = Engine(directory="/srv/studio")
    started = await engine.invoke(APPLY, {"environment": "production", "detach": True})
    if started["status"] == "failed":
        print(started["failure"])
    elif started["result"]["kind"] == "receipt":
        run = started["result"]["value"]
        print(run)
        followed = await engine.invoke(RUN_FOLLOW, {"id": run["id"], "environment": run["environment"]}, on_progress=print)
        print(followed["result"]["status"] if followed["status"] == "completed" else followed["failure"])

asyncio.run(main())
```

- Import operation constants and types from `zirbana.operations`
- Read `failure["diagnostics"]` for messages and source positions
- `failure.get("run")` identifies an accepted run. Use `RUN_RESUME` if the worker failed to start
- For `EXEC`, `CONNECT` and `LOGS`, inspect `result["exitCode"]`, `result["signal"]` and `result["interruption"]` even on a completed call
- Keep `environment` and `id` for `RUN_FOLLOW`, `RUN_RESUME` and `RUN_CANCEL`
- Cancelling a follow stops the call and leaves the worker running. Use `RUN_CANCEL` to request a stop
- Read `status["state"]` in a completed follow. When it is `"failed"`, read `status["failure"].get("partial")`
- `on_progress` receives changes in order. To follow again, pass the last processed `runEvent` sequence as `after`
- While `UP` follows local edits, a `session` event carries the current processes and ports in `event["value"]`
- `run` returns the exit status and bytes of a [command](https://github.com/bsamiee/zirbana/blob/main/cli/README.md)
- `start` returns a `Popen`, for `logs --follow` and commands that need a terminal

## [05]-[ENGINE]

Commands, workers and fixtures run in the engine, a native program. The wheel contains it. `executable` of an `Engine` names another one.

See [definition versions](https://github.com/bsamiee/zirbana/blob/main/docs/design/definition.md) for SDK releases the engine reads. Keep packages that handle jobs on the worker protocol of their engine.

### [05.1]-[CHECKOUT]

Install the package from the checkout. This compiles the engine, so run it in the [shell of the repository](https://github.com/bsamiee/zirbana/blob/main/README.md#03-run), which has Rust.

```sh
uv add --editable '/path/to/zirbana/sdks/python/zirbana[postgres]'
```

Images cannot hold a package from a folder outside the project. Run a worker on your computer instead, with `uv run zirbana exec app:mail -- python -m mail`.
