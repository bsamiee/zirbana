"""Declarations a type checker refuses, each beside the rule it breaks."""

from parts import bills, host, store
from zirbana import backend, base64, cache, container, daemon, granted, instance, join, json, local_value, node, output, override, postgres, queue, receive, route, secret, setting

db = postgres()
region = setting("eu")

container("search", image="busybox:1.37.0", env={"URL": store.resource(db).pool_url, "LABEL": t"{db.host}:{db.port}", "TOKEN": local_value(secret("TOKEN"), "none")})
node("site", env={"HOST": db.host, "REGION": region, "CONFIG": json({"hosts": [db.host, "localhost"], "retries": 3})}, secrets={"TOKEN": secret(), "KEY": base64(secret("KEY"))})
node("site", env={"LEDGER": granted.database("studio/production/app:books/database:db").host})
override(store, resources={"db": granted.database("studio/production/app:books/database:db")})
override(store, resources={"db": granted.machine("studio/production/machine:web")})  # ty: ignore[invalid-argument-type]
node("site", env={"LEDGER": granted.database("studio/production/app:books/database:db").password})  # ty: ignore[invalid-argument-type]
node("site", env={"LABEL": join(db.host, ":", db.port), "API": join("https://", output("route:api.example.com", "host"))})
node("site", env={"URL": t"{db.password}@{db.host}"})  # ty: ignore[invalid-argument-type]
node("site", env={"URL": join(db.password, "@", db.host)})  # ty: ignore[invalid-argument-type]
node("site", env={"URL": output("studio/production/app:books/database:db", "url")})  # ty: ignore[invalid-argument-type]
node("site", env={"PASSWORD": output("studio/production/app:books/database:db", "password")})  # ty: ignore[invalid-argument-type]
node("site", env={"TOKEN": secret("TOKEN")})  # ty: ignore[invalid-argument-type]
node("site", env={"TOKEN": setting(secret("TOKEN"))})  # ty: ignore[invalid-argument-type]
node("site", env={"URL": db.url})  # ty: ignore[invalid-argument-type]
node("site", env={"URL": local_value(db.url, "none")})  # ty: ignore[invalid-argument-type]
node("site", env={"CONFIG": json({"replicas": [{"url": db.url}]})})  # ty: ignore[invalid-argument-type]
container("search", image="busybox:1.37.0", env={"URL": db})  # ty: ignore[invalid-argument-type]
REFUSED = (
    cache().read_url,  # ty: ignore[missing-attribute]
    granted.bucket("studio/production/bucket:media").pool_url,  # ty: ignore[missing-attribute]
    db.structure,  # ty: ignore[missing-attribute]
    store.resource(host),  # ty: ignore[invalid-argument-type]
)

route({"port": 3000})  # ty: ignore[invalid-argument-type]
queue(database=bills)  # ty: ignore[invalid-argument-type]
container("search")  # ty: ignore[missing-argument]
container("search", image="busybox:1.37.0", env={"TOKEN": secret()})  # ty: ignore[invalid-argument-type]
receive(queue())  # ty: ignore[invalid-argument-type]
container("search", image="busybox:1.37.0", replicas=2)  # ty: ignore[unknown-argument]
daemon("sync", command=["sync"], after=["daemon:net"])  # ty: ignore[invalid-argument-type]
daemon("sync", command="sync")  # ty: ignore[invalid-argument-type]
instance("queue", "jobs")  # ty: ignore[invalid-argument-type]
backend("studio", host)  # ty: ignore[invalid-argument-type]
