"""Declarations a type checker refuses, each beside the rule it breaks."""

from parts import bills, host, store
from zirbana import app_setting, backend, connection_field, container, daemon, instance, join, queue, route

daemon("sync", command=["sync"], env={"URL": join([connection_field("db", "poolUrl", app=store), "/", app_setting("region", app=store)])})
daemon("sync", command=["sync"], env={"URL": join(["db=", join([connection_field("db", "poolUrl")])])})  # ty: ignore[invalid-argument-type]
container("search", image="busybox:1.37.0", env={"REGION": app_setting("region")})  # ty: ignore[invalid-argument-type]

route({"port": 3000})  # ty: ignore[invalid-argument-type]
queue(database=bills)  # ty: ignore[invalid-argument-type]
container("search")  # ty: ignore[missing-argument]
container("search", image="busybox:1.37.0", replicas=2)  # ty: ignore[unknown-argument]
daemon("sync", command=["sync"], after=["daemon:net"])  # ty: ignore[invalid-argument-type]
daemon("sync", command="sync")  # ty: ignore[invalid-argument-type]
instance("queue", "jobs")  # ty: ignore[invalid-argument-type]
backend("studio", host)  # ty: ignore[invalid-argument-type]
