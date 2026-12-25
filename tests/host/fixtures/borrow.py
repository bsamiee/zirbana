from contextlib import suppress
from importlib import import_module
import json
import sys
from zirbana.database import RelationalDatabase
from zirbana.engine import Engine
from zirbana.testing import fixture


def printed(held: RelationalDatabase) -> tuple[str | int, ...]:
    return held.database, held.user, held.port, held.url, held.pool_url, held.read_url


_, executable, instance = sys.argv
engine, db = Engine(executable=executable), import_module("resources").fixtures.db
with fixture(db, engine=engine) as kept:
    with suppress(ArithmeticError), fixture(db, engine=engine, instance="own" if instance == "own" else "shared") as scoped:
        print(json.dumps([printed(scoped), printed(kept)]), flush=True)
        input()
        raise ArithmeticError
    print(json.dumps("left"), flush=True)
    input()
