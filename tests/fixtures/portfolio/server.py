"""App code of `SHAPE.md` section 07.2 over the golden file: each record's fields typed by name, a fixture's record its category's class, a misspelled field refused."""

import typing

from resources import RelationalDatabase, fixtures, resources

r = resources()
port: int = r.db.port
pooled: str = r.db.pool_url
replica: str = r.db.read_url
encrypted: bool = r.db.tls
store: typing.Literal["postgres"] = r.jobs.store
streamed: typing.Literal["postgres"] = r.events.store
retention: str = r.events.retention
prefix: str = r.cache.prefix
secret: str = r.files.secret_access_key
record: type[RelationalDatabase] = fixtures.db.record
request: str = fixtures.db.request
r.db.poolurl  # pyright: ignore[reportAttributeAccessIssue, reportUnknownMemberType]  # ty: ignore[missing-attribute]
r.db.port = 1  # pyright: ignore[reportAttributeAccessIssue]  # ty: ignore[invalid-assignment]
