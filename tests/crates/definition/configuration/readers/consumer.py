from typing import Literal

import guide
from server import fixtures, get_db, get_inbox, resources
from zirbana.connections import Endpoint, Identity, Queue, RelationalDatabase

found = resources()
db = get_db()
leased: tuple[RelationalDatabase, Endpoint, RelationalDatabase] = (fixtures.db.read({}), fixtures.app.processes.web.read({}), fixtures.app.resources.db.read({}))
whole: tuple[Queue, Queue, Queue] = (fixtures.inbox.read({}), fixtures.sent.read({}), fixtures.jobs.read({}))
read: tuple[str, int, bool, str | None, int, str, Literal["sender"], Literal["receiver"], int] = (
    db.pool_url,
    db.port,
    db.tls,
    db.authority,
    found.retries,
    found.login.client_secret,
    found.sent.role,
    get_inbox().role,
    found.peer.port,
)
api: Identity = found.api
fixtures.app.processes.order_worker.read({}).host  # ty: ignore[missing-attribute]
db.port = 1  # ty: ignore[invalid-assignment]
received: Queue = get_inbox()  # ty: ignore[invalid-assignment]
found.api.client_id  # ty: ignore[missing-attribute]
guide.resources({}).login.client_secret  # ty: ignore[missing-attribute]
guide.resources({}).db.password  # ty: ignore[missing-attribute]
