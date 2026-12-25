"""Carry parcels to their next stop from the queue of the Python app."""

import asyncio
from dataclasses import dataclass
from datetime import timedelta
import signal
import sys
from typing import Literal
from psycopg import AsyncConnection
from zirbana.engine import Engine
from zirbana.jobs import Job, send, work

# --- [TYPES] ----------------------------------------------------------------------------

_, EXECUTABLE, URL, POOL_URL = sys.argv


@dataclass(frozen=True, slots=True)
class Queue:
    """A queue this app sends to and receives from."""

    name: str
    store: str = "postgres"
    role: Literal["private"] = "private"
    url: str = URL
    pool_url: str = POOL_URL


# --- [OPERATIONS] -----------------------------------------------------------------------


async def carry(job: Job) -> None:
    """Archive a parcel and send it on in one transaction, which the first attempt holds until its timeout."""
    match job.payload:
        case {"parcel": str(parcel), "route": [*route], "cargo": cargo}:
            async with await AsyncConnection.connect(URL) as connection:
                archived = {"parcel": parcel, "attempt": job.attempt, "cargo": cargo}
                for _ in range(2):
                    receipt = await send(connection, Queue("archive"), archived, key=job.id, delay=timedelta(hours=1), headers={"stop": "python"})
                    await connection.execute("INSERT INTO receipt (job) VALUES (%s::uuid)", (receipt.id,))
                for stop in route[:1]:
                    await send(connection, Queue(str(stop)), {"parcel": parcel, "route": route[1:], "cargo": cargo})
                if job.attempt == 1:
                    await asyncio.Event().wait()
        case _:
            raise TypeError(job.payload)


# --- [ENTRY_POINTS] ---------------------------------------------------------------------


async def main() -> None:
    """Work until the app is terminated."""
    shutdown = asyncio.Event()
    asyncio.get_running_loop().add_signal_handler(signal.SIGTERM, shutdown.set)
    engine, limit = Engine(executable=EXECUTABLE), timedelta(seconds=2)
    await work(Queue("python"), carry, engine=engine, shutdown=shutdown, slots=2, handler_timeout=limit, retry={"initial": timedelta(milliseconds=1)})


asyncio.run(main())
