import asyncio
from importlib import import_module
import json
import sys
from typing import Any
from urllib.request import urlopen
from psycopg import AsyncConnection
from zirbana.engine import Engine
from zirbana.jobs import Job, send, work
from zirbana.testing import fixture

engine = Engine(executable=sys.argv[1])
shop, archive = import_module("shop").fixtures, import_module("archive").fixtures


def visit(url: str) -> str | None:
    try:
        with urlopen(url, timeout=60) as response:
            return response.read().decode().strip()
    except OSError:
        return None


async def deliver(fixtures: Any) -> dict[str, object]:
    class Leases:
        main = fixtures.db
        signed = fixtures.signed

    payloads, stop = list[object](), asyncio.Event()
    async with fixture(Leases, engine=engine) as leases, await AsyncConnection.connect(leases.main.pool_url) as connection:

        async def ask(statement: str) -> Any:
            row = await (await connection.execute(statement)).fetchone()
            return row and row[0]

        async def handle(job: Job[object]) -> None:
            payloads.append(job.payload)
            quote = await job.step_in_transaction("quote", connection, lambda _, __: ask("INSERT INTO ledger VALUES (7) RETURNING amount"))
            await job.complete_in_transaction(connection, lambda _: ask(f"INSERT INTO ledger VALUES ({-quote}) RETURNING amount"))
            stop.set()

        await connection.execute("CREATE TABLE ledger (amount integer)")
        await send(connection, leases.signed, "indigo")
        await connection.commit()
        await work(leases.signed, handle, engine=engine, shutdown=stop)
        return {"payloads": payloads, "posted": await ask("SELECT count(*) FROM ledger WHERE abs(amount) = 7")}


async def main() -> None:
    async with fixture(shop.app, engine=engine) as api:
        web, worker = api.processes.web, api.processes.order_worker
        before = await asyncio.to_thread(visit, web.url)
        await api.crash(worker)
        await api.start(worker)
        await api.crash(web)
        is_down = await asyncio.to_thread(visit, web.url) is None
        await api.start(web)
        pages = [before, await asyncio.to_thread(visit, web.url)]
        print(json.dumps({"pages": pages, "isDown": is_down, "jobs": await asyncio.gather(deliver(shop), deliver(archive))}))


asyncio.run(main())
