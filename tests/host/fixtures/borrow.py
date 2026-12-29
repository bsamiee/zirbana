from collections.abc import Generator
from contextlib import contextmanager, suppress
from importlib import import_module
import json
import sys
from zirbana.connections import RelationalDatabase
from zirbana.engine import Engine
from zirbana.testing import fixture


def printed(database: RelationalDatabase) -> tuple[str | int, ...]:
    return database.database, database.user, database.port, database.url, database.pool_url, database.read_url


_, executable, instance = sys.argv
engine, db = Engine(executable=executable), import_module("resources").fixtures.db


@contextmanager
def lease() -> Generator[RelationalDatabase]:
    if instance != "own":
        with fixture(db, engine=engine) as database:
            yield database
        return
    with fixture(db, engine=engine, instance="own") as (database, server):
        server.crash()
        server.start()
        yield database


with fixture(db, engine=engine) as kept:
    with suppress(ArithmeticError), lease() as scoped:
        print(json.dumps([printed(scoped), printed(kept)]), flush=True)
        input()
        raise ArithmeticError
    print(json.dumps("left"), flush=True)
    input()
