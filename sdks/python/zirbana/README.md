# [ZIRBANA]

`zirbana` lets teams declare apps, PostgreSQL databases, caches, buckets, queues and Linux machines in Python. Apps use the SDK to send and handle jobs. Tests lease the real services of an app, or the app itself.

`zirbana up` runs apps and their dependencies locally. `zirbana apply` keeps local services, containers and daemons running after the command ends. `zirbana apply production` deploys the example backend over SSH.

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
from zirbana import app, backend, environment, machine, postgres, python, ssh

db = postgres()
shop = app(
    "shop",
    python("./shop"),
    resources={"db": db},
    env={"DATABASE_URL": db.pool_url},
    processes={"web": {"entry": ["python", "-m", "shop"], "port": 8080}},
)
host = machine("web", ssh(host="203.0.113.7"))

project = backend("studio", shop, environment("production", host))
```

Database clients can read `DATABASE_URL` from the environment. Builders return handles, and a handle has a property for each [value](https://github.com/bsamiee/zirbana/blob/main/docs/design/definition.md#041-program_values) its object supplies, such as `db.host` or `shop.processes["web"].url`. Give the handle to other builders where they take the object itself.

- Join values with a t-string, as in `t"{db.host}:{db.port}"`. An f-string raises `TypeError`, as the values are unknown until the program runs
- Give a setting a handle with `setting("Guestbook")` to use its value elsewhere
- When several apps hold one handle, select it from one of them outside these apps, as in `shop.resource(db).pool_url` or `shop.setting(title)`
- Read a secret with `secret("STRIPE_KEY")`. In the settings of an app, `secret()` reads the entry named after the app and the key

`zirbana up` writes the package `app_resources` into that of the app, and so does `zirbana generate`. `shop/shop/__main__.py` reads its connection from there:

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

`shop` is a uv project that depends on `psycopg[binary]`, and `uv.lock` stands in its folder or above. Start everything:

```sh
zirbana up
```

It prints the URL of each app in this checkout, as in `app:shop/process:web ready at http://web.shop.studio-1ea034288973.localhost:21877`. Open it in a browser or with `curl`, and it answers `shop_db`. To [deploy](https://github.com/bsamiee/zirbana/blob/main/README.md#04-deploy), replace `203.0.113.7` with your Linux host and set `ZIRBANA_MACHINE_WEB_KEY` to the SSH private key. Run `zirbana plan production` to preview changes. `zirbana apply production` plans again and deploys.

Databases start empty under a new name unless you state the old one in [`aliases`](https://github.com/bsamiee/zirbana/blob/main/docs/design/definition.md#021-aliases). By default, deployment records stay in `~/.zirbana/store` on this computer. To share an existing deployment, finish [`zirbana state move`](https://github.com/bsamiee/zirbana/blob/main/cli/README.md#047-teammate_needs_access) before changing `state`. An empty store can cause duplicate orders for managed machines.

Database readers work without `zirbana`. Install it in the app for jobs, fixtures, engine calls or a library that takes connections. Once the project depends on it, its readers return the records of `zirbana.connections`, so the library imports `RelationalDatabase` or `Sender` from there and needs no other package. [Shape](https://github.com/bsamiee/zirbana/blob/main/docs/SHAPE.md) explains the whole definition and lists [unsupported choices](https://github.com/bsamiee/zirbana/blob/main/docs/SHAPE.md#02-unsupported_choices).

## [02]-[JOBS]

In `backend.py`, pass `resources=shop_resources` to the shop's `app` call to add a private queue.

```python
from zirbana import Request, postgres, queue

shop_resources: dict[str, Request] = {
    "db": postgres(structure="./sql"),
    "receipts": queue(message={"type": "object", "properties": {"order": {"type": "string"}}, "required": ["order"]}),
}
```

Declare the table in `shop/sql/orders.sql`. Run `zirbana up` to install the schema and queue locally and generate the readers.

```sql
CREATE TABLE public.orders (id text PRIMARY KEY, reserved boolean, receipt text);
```

Pass the connection with the open transaction to `send`. The order and the local job or outbox entry commit together. If the commit reply is lost, look up the order before repeating the transaction.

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

Set `message` on a queue or stream to a JSON Schema that defines the payload type for `send` and `Job`. A payload that the schema refuses raises a `ValueError` with its path and reason in `send`, before PostgreSQL sees it. One that was stored under another schema fails before your handler runs and is retried. Without a schema the type is `object`.

`work` runs an async handler for each job of a queue the app receives. Here `deliver` is a function of the app.

```python
import asyncio
from datetime import timedelta
from shop.app_resources import get_receipts
from shop.app_resources.messages import ReceiptsMessage
from shop.delivery import deliver
from zirbana.jobs import Job, work


async def handle(job: Job[ReceiptsMessage]) -> None:
    await deliver(job.payload, idempotency_key=job.id)


asyncio.run(work(get_receipts(), handle, slots=10, handler_timeout=timedelta(minutes=2)))
```

Jobs run at least once, and attempts of one job can overlap. Pass `job.id` to a supplier that deduplicates requests for the full retry period.

- Raise to repeat a job after a wait, and return `Failed(reason)` to give up
- After 5 failed attempts, which can take only 15 seconds, a job is a dead letter. Set `retry` to survive longer outages
- When you catch the error of a failed `job.step`, return `Failed` or `Retry`, as the attempt can no longer complete
- Set `handler_timeout` to limit each attempt. Let `asyncio.CancelledError` propagate after cleanup
- What a handler records and returns within `grace` after its timeout still counts
- Durations are sent as whole microseconds. `timedelta()` is a wait of zero, and `None` leaves the option to the engine
- `slots` counts handlers. Requests that one handler makes at once share its slot, so limit them yourself
- `job.enqueued` is the time the job arrived, also on a later attempt. Compare it with an age limit to skip stale jobs
- Seeking a stream back replaces delivery history and can repeat effects

### [02.1]-[SHUTDOWN]

By default, the first SIGTERM drains workers and restores the default signal action. Outside the main thread or with your own SIGTERM handler, pass an `asyncio.Event` as `shutdown` to `work` or `subscribe` and set it to drain.

Draining stops new leases and gives active handlers `grace` to finish (eight seconds by default). The drain itself cancels them only after that. For a longer wait use `sleep` or `wait`, which suspend the job and let the worker go. Cancelling the worker task requests a drain. Cancelling it again kills the engine. The worker still waits for handler cleanup before raising `CancelledError`. A handler that suppresses cancellation can delay shutdown indefinitely and overlap a retry.

### [02.2]-[WORKFLOWS]

Record work as steps. Ordinary steps can run side by side and call other steps. Here the app provides async functions `quote`, `label` and `mail` and the readers for their results.

`step`, `step_in_transaction` and `step_external` return the stored `zirbana.operations.JsonValue`. A tuple becomes a list even on the first attempt. Pass a synchronous `decode` function to return an app type. It reads the stored JSON on each attempt, including replay. If it raises, the step fails and the recorded result remains available for retry.

```python
async def handle(job: Job[ReceiptsMessage]) -> None:
    price, printed = await asyncio.gather(
        job.step("quote", lambda: quote(job.payload), decode=read_price),
        job.step("label", lambda: label(job.payload), decode=read_label),
    )
    await job.sleep(timedelta(hours=1))
    await job.step("mail", lambda: mail(price, printed, job.idempotency_key("mail")))
```

`job.idempotency_key(name)` gives the same key anywhere in this job, including inside nested steps and across retries. Give each distinct request a distinct name.

- Retries restart the handler and read recorded results. Ordinary steps can repeat if the worker dies before recording them
- Calls of the same kind and name count within their enclosing step. Replaying a recorded parent skips its children
- Unfinished parents must read their recorded children again before finishing
- Handlers that branch on the time or another reading can take another branch on a retry. Record the reading in a step
- `sleep` and `wait` suspend the job once the steps before them are recorded. Inside an effect they are refused
- When a step fails, completed steps stay recorded and the attempt blocks later steps, sleeps and waits

`step_in_transaction` records a result with the app's writes. Make `complete_in_transaction` the last operation to commit final writes with job completion. Both require the database that holds the job.

Give each operation an idle Psycopg `AsyncConnection`. The SDK opens a top-level transaction and refuses a savepoint inside an existing transaction. Use the supplied connection for every write and let the SDK commit or roll back.

```python
import asyncio
from psycopg import AsyncConnection
from shop.app_resources import get_db, get_receipts
from shop.app_resources.messages import ReceiptsMessage
from shop.payments import charge_order, find_charge
from zirbana.jobs import Job, work
from zirbana.operations import JsonValue


def payment_id(value: JsonValue) -> str:
    match value:
        case {"id": str(receipt)}:
            return receipt
        case _:
            raise ValueError("The recorded payment has no receipt ID")


async def handle(job: Job[ReceiptsMessage]) -> None:
    order = job.payload["order"]

    async def reserve(transaction: AsyncConnection) -> None:
        await transaction.execute("UPDATE orders SET reserved = true WHERE id = %s", (order,))

    async with await AsyncConnection.connect(get_db().pool_url) as connection:
        await job.step_in_transaction("reserve", connection, reserve)

    receipt = await job.step_external("charge", find_charge, lambda key: charge_order(order, key), decode=payment_id)

    async def complete(transaction: AsyncConnection) -> None:
        await transaction.execute("UPDATE orders SET receipt = %s WHERE id = %s", (receipt, order))

    async with await AsyncConnection.connect(get_db().pool_url) as connection:
        await job.complete_in_transaction(connection, complete)


asyncio.run(work(get_receipts(), handle))
```

After a lost commit reply, the SDK reads back the recorded step or completion. If recovery fails, keep `job` and `delivery` from `CommitUnknownError` and let the worker retry.

### [02.3]-[SUPPLIER_REQUESTS]

`step_external` reserves a key for this occurrence of the step under its parent before calling `charge_order`. Pass that key to the supplier. After an interruption, `find_charge` receives the same key and any saved receipt. It must also work when the worker lost the reply before saving a receipt.

- You can call `step_external` inside `step` or `step_in_transaction`. Rolling back the database transaction leaves the supplier request in place
- When lookup finds the charge, the worker skips dispatch. Supplier callbacks cannot run nested steps, sleeps or waits
- Return `EffectApplied(result, receipt)` for an applied charge. The receipt is optional
- Return `EffectUnknown(receipt)` for an uncertain outcome. Omitting the receipt preserves the previous one
- Only lookup can return `"absent"`, when the supplier confirms that repeating the request is safe
- Timeouts and expired supplier records leave the outcome unknown
- During a drain, the worker can record a lookup result but cannot dispatch a new supplier request through `step_external`
- Keep `key` and `receipt` from `EffectUnknownError`. The worker can lose its lease before saving the latest receipt or result
- New jobs get new effect keys. Keep one charge per order in application data if resubmissions can outlive the queue key

[Jobs and streams](https://github.com/bsamiee/zirbana/blob/main/docs/design/jobs-and-streams.md) explains queues, workflows, schedules and streams. Read it before you change the [steps](https://github.com/bsamiee/zirbana/blob/main/docs/design/jobs-and-streams.md#05-workflows) of a handler, as open jobs can fail.

## [03]-[TEST]

`fixture` leases the services of an app for one scope. Each lease has data and logins of its own, which go when the scope ends. This test sends a job in the transaction of its order:

```python
import psycopg
from shop.app_resources import fixtures
from zirbana.jobs import send
from zirbana.testing import fixture


class Shop:
    db = fixtures.db
    receipts = fixtures.receipts


def test_an_order_waits_for_its_receipt() -> None:
    with fixture(Shop) as shop, psycopg.connect(shop.db.pool_url) as connection:
        connection.execute("INSERT INTO orders (id) VALUES ('a')")
        assert send(connection, shop.receipts, {"order": "a"}).id
```

| [INDEX] | [SOURCE]                      | [FIXTURE]                                                        |
| :-----: | :---------------------------- | :--------------------------------------------------------------- |
|  [01]   | `fixtures.db`                 | Connection as the app reads it, with the app's tables            |
|  [02]   | Class of resources            | Instance with a connection for each                              |
|  [03]   | `fixtures.app.resources`      | Everything the app uses                                          |
|  [04]   | `fixtures.app`                | App that runs, with `resources` and the addresses in `processes` |
|  [05]   | `postgres(…)`, `bucket(…)`, … | Connection to what a builder describes, for tests of a library   |

Write `async with` in an async test. Tests run at once, in threads, tasks and processes. They share servers and see their own data alone. When a timeout ends the wait, the lease is released as soon as it is there. Open clients after the fixture, so they close before their services go. On a new computer, the first fixture starts Docker and downloads the images of its servers, which can take minutes.

With pytest, make it a fixture of the runner. `scope="module"` gives all tests of a file one database.

```python
from collections.abc import Iterator
import pytest


@pytest.fixture
def shop() -> Iterator[Shop]:
    with fixture(Shop) as shop:
        yield shop
```

`variables` of the lease has the environment variables that the app reads those resources from, for code that calls `get_db()` itself or for a program you start:

```python
@pytest.fixture
def app_environment(monkeypatch: pytest.MonkeyPatch) -> Iterator[None]:
    lease = fixture(fixtures.app.resources)
    with lease:
        for name, value in lease.variables.items():
            monkeypatch.setenv(name, value)
        yield
```

`get_db(lease.variables)` reads the same values without `os.environ`, so threads of one process can each have their own.

Servers of your own can go away and come back. `stop`, `crash` and `start` keep their address, logins and data.

```python
with fixture(fixtures.db, instance="own") as (db, server):
    server.crash()
    server.start()
```

- In a fixture of more than one resource, pass the one to act on, as in `controls.crash(shop.db)`
- Running apps have these operations themselves, as in `api.crash(api.processes.worker)`
- Await them in an `async with` statement
- `FixtureError` names what the engine refused, with the path of an invalid field in `data`
- Tests that start outside the project pass `engine=Engine(directory="/srv/studio")`
- `Engine(environment={"STRIPE_KEY": "sk_test"})` sets a variable for a leased app, which otherwise has those of your first fixture
- [Development](https://github.com/bsamiee/zirbana/blob/main/docs/design/development.md#05-fixtures) says what a fixture contains and what it cannot test

## [04]-[COMMANDS]

Each `Operation[Input, Output]` in `zirbana.operations` pairs the arguments of `Engine.invoke` with its report type. Project commands search upward from `directory` for the nearest definition. To use a [compiled definition](https://github.com/bsamiee/zirbana/blob/main/docs/design/definition.md#011-compiled_definitions) in its place, pass `definition=` with the result of `CONFIG`.

### [04.1]-[RUNS]

Start a deployment and follow its receipt. If the follow reply is lost, this example reconnects once to the same run.

```python
import asyncio
from zirbana.engine import Engine, OperationError
from zirbana.operations import APPLY, RUN_FOLLOW


async def main() -> None:
    engine = Engine(directory="/srv/studio")
    started = await engine.invoke(APPLY, {"environment": "production", "detach": True}, on_progress=print)
    if started["status"] == "failed":
        print(started["failure"])
    elif started["result"]["kind"] == "receipt":
        run = started["result"]["value"]
        try:
            followed = await engine.invoke(RUN_FOLLOW, {"id": run["id"], "environment": run["environment"]}, on_progress=print)
        except OperationError as error:
            if error.follow is None:
                raise
            followed = await engine.invoke(RUN_FOLLOW, error.follow, on_progress=print)
        print(followed["result"]["status"] if followed["status"] == "completed" else followed["failure"])


asyncio.run(main())
```

- Read `failure["diagnostics"]` for messages and source positions and `failure.get("partial")` for any partial result
- Keep `id` and `environment` from the receipt or `failure.get("run")` together. Omitting `environment` selects `local`
- Cancelling a follow leaves the worker running. Use `RUN_CANCEL` to request a stop
- If the worker failed to start, review the environment's release history before retrying with `RUN_RESUME`

`RUN_CANCEL` and `RUN_RESUME` return the observed status. Use `RUN_FOLLOW` to wait for the outcome. A completed call can report a failed deployment.

- Stop polling when `result["status"]["state"]` is `"succeeded"`, `"failed"` or `"cancelled"`, even if `result["end"]` is `None`
- For a failed run, read `result["status"]["failure"].get("partial")`

To read the remaining events of a finished run, pass `cursor` as `after` while `end is not None and cursor < end`. Zero in `end` means the run had no events. If `end` is `None`, save the last processed sequence and follow again once the event history is readable.

Live progress can extend beyond the report page. Return an awaitable from `on_progress` for asynchronous work. The SDK awaits each callback before advancing `after` to the `runEvent` sequence. Save that sequence with `id` and `environment` when processing the event.

Events the SDK does not know arrive as the engine sent them. If an event is unreadable, later ones still arrive, and `OperationError.follow` stays before it. The SDK still returns a complete final reply. If a callback raises or you cancel the await, the exception propagates. Reconnect from the position you saved.

When `RUN_FOLLOW`, `RUN_CANCEL` or `RUN_RESUME` loses its reply, `OperationError.follow` keeps the original position or the last processed one. Pass it to `RUN_FOLLOW`. On `APPLY`, `on_progress` lets the SDK capture the run ID and environment from a `run` event. If the receipt is lost, use `OperationError.follow` when available. Resubmitting can start another run.

### [04.2]-[DEAD_LETTERS]

For the shop's private queue, call `await engine.invoke(QUEUE_DEAD, {"address": "app:shop/queue:receipts", "environment": "production"})`. For a named queue, use `queue:receipts`. Set `key` to an order ID to find its failures.

Each entry in `result["databases"]` pairs a `database` with its `result` list. Read the letter's `cause` and any `failure`. To read the next page, set `after` to the last letter's `finished` and `id` separated by `/`.

Pass the same address, environment and database to `QUEUE_REPLAY`, `QUEUE_RELEASE` or `QUEUE_DISCARD`. Set `"job": letter["id"]` and `"finished": letter["finished"]`. Keep the exact timestamp string, including fractional seconds. Another failure of the same job has a different finish time.

Read the replay outcome in the database entry's `result`. A `queued` job starts over with its ID and recorded steps intact. A key reserved by another job gives `key_in_use`. A cancelled job, expired letter or mismatched timestamp gives `unavailable`.

[Release](https://github.com/bsamiee/zirbana/blob/main/docs/design/jobs-and-streams.md#04-retries_and_dead_letters) permits expiry after retention once no effect remains pending. Discard deletes the steps and receipts. Reconcile each `pending_effects` entry by key and any receipt before discarding the letter.

### [04.3]-[PROCESSES]

- For `EXEC`, `CONNECT` and `LOGS`, inspect `result["exitCode"]`, `result["signal"]` and `result["interruption"]` even on a completed call
- While `UP` follows local edits, a `current` event reports each process with its ports in `event["current"]`
- `settled` events say that all processes run from your latest edit, or failed on it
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

Images cannot hold a package from a folder outside the project. To run a handler in `shop/shop/worker.py` on your computer, use `uv run zirbana exec app:shop -- python -m shop.worker`.
