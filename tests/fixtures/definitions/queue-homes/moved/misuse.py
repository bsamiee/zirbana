"""Declarations a type checker refuses, each beside the rule it breaks."""

from parts import bills, host, store
from zirbana import backend, cache, container, daemon, instance, local_value, postgres, queue, route, secret

db = postgres()

container("search", image="busybox:1.37.0", env={"URL": store.resource(db).pool_url, "LABEL": t"{db.host}:{db.port}", "TOKEN": local_value(secret("TOKEN"), "none")})
container("search", image="busybox:1.37.0", env={"URL": db})  # ty: ignore[invalid-argument-type]
REFUSED = (
    cache().read_url,  # ty: ignore[missing-attribute]
    db.structure,  # ty: ignore[missing-attribute]
)

route({"port": 3000})  # ty: ignore[invalid-argument-type]
queue(database=bills)  # ty: ignore[invalid-argument-type]
container("search")  # ty: ignore[missing-argument]
container("search", image="busybox:1.37.0", replicas=2)  # ty: ignore[unknown-argument]
daemon("sync", command=["sync"], after=["daemon:net"])  # ty: ignore[invalid-argument-type]
daemon("sync", command="sync")  # ty: ignore[invalid-argument-type]
instance("queue", "jobs")  # ty: ignore[invalid-argument-type]
backend("studio", host)  # ty: ignore[invalid-argument-type]
