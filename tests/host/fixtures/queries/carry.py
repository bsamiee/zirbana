import os
import psycopg
from psycopg.types.json import JsonbDumper
from resources import queries

with psycopg.connect(os.environ["DATABASE_URL"], cursor_factory=psycopg.RawCursor) as connection:
    connection.adapters.register_dumper(dict, JsonbDumper)
    for row in connection.execute(*queries.db.import_()).fetchall():
        connection.execute(*queries.db.write_sample(*row))
