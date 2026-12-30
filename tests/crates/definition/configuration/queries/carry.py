import asyncio
import os
from decimal import Decimal

import psycopg
from app_resources import queries
from psycopg.types.range import Range

URL = os.environ["DATABASE_URL"]


def carry(connection: psycopg.Connection) -> None:
    for row in queries.db.import_(connection).fetchall():
        written = queries.db.write_sample(
            connection,
            row["id"],
            row["title"],
            row["flagged"],
            row["tracks"],
            row["plays"],
            row["price"],
            row["fee"],
            row["loudness"],
            row["cover"],
            row["code"],
            row["released"],
            row["sold_at"],
            row["length"],
            row["details"],
            row["tags"],
            row["counts"],
            row["medium"],
            row["media"],
            row["sides"],
            row["catalog_note"],
        ).fetchone()
        assert written == row


async def read() -> None:
    async with await psycopg.AsyncConnection.connect(URL) as connection:
        cursor = await queries.db.import_(connection)
        assert await cursor.fetchall() == [row async for row in queries.db.import_.stream(connection)]


with psycopg.connect(URL) as connection:
    carry(connection)
    assert queries.db.clear(connection).rowcount == 2
    carry(connection)
    [first, _] = queries.db.import_.stream(connection)
    assert (first["media"], first["sides"], first["medium"]) == (["tape", None, "7-inch"], [4, None], "7-inch")
    row = queries.db.overlap(connection, [[1, 2], [3, None]], None, [3], 7, Range(1, 4, "[]")).fetchone()
    assert row == {"grid": [[1, 2], [3, None]], "at": None, "has_three": True, "rounded": Decimal(7), "span": Range(1, 5)}
    with psycopg.RawServerCursor(connection, "large", row_factory=queries.db.import_.rows) as cursor:
        assert cursor.execute(*queries.db.import_.statement()).fetchone() == first
asyncio.run(read())
