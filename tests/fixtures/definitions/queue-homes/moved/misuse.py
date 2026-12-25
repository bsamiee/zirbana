"""Declarations a type checker refuses, each beside the rule it breaks."""

from parts import bills, host
from zirbana import backend, container, daemon, instance, queue, route

route({"port": 3000})  # ty: ignore[invalid-argument-type]
queue(database=bills)  # ty: ignore[invalid-argument-type]
container("search")  # ty: ignore[missing-argument]
container("search", image="busybox:1.37.0", replicas=2)  # ty: ignore[unknown-argument]
daemon("sync", command=["sync"], after=["daemon:net"])  # ty: ignore[invalid-argument-type]
daemon("sync", command="sync")  # ty: ignore[invalid-argument-type]
instance("queue", "jobs")  # ty: ignore[invalid-argument-type]
backend("studio", host)  # ty: ignore[invalid-argument-type]
