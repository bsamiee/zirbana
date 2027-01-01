"""Mistakes in a definition that `ty` refuses, each beside its rule and after the forms it accepts."""

from zirbana import (
    app,
    aws,
    backend,
    base64,
    cache,
    container,
    daemon,
    environment,
    granted,
    instance,
    join,
    json,
    local_value,
    machine,
    node,
    output,
    override,
    postgres,
    queue,
    receive,
    route,
    secret,
    setting,
)

# --- [VALUES] ---------------------------------------------------------------------------

db = postgres()
region = setting("eu")
bills = queue("bills", database=db)
host = machine("primary", aws.ec2(region="us-east-1", instance_type="c8g.large"))
shop = app("shop", node("shop"), resources={"db": db}, processes={"web": {"port": 3000}})

# --- [ACCEPTED]

ACCEPTED = (
    container("search", image="busybox:1.37.0", env={"URL": shop.resource(db).pool_url, "LABEL": t"{db.host}:{db.port}", "TOKEN": local_value(secret("TOKEN"), "none")}),
    node("site", env={"HOST": db.host, "REGION": region, "CONFIG": json({"hosts": [db.host, "localhost"], "retries": 3})}, secrets={"TOKEN": secret(), "KEY": base64(secret("KEY"))}),
    node("site", env={"LABEL": join(db.host, ":", db.port), "API": join("https://", output("route:api.example.com", "host"))}),
    node("site", env={"LEDGER": granted.database("studio/production/app:books/database:db").host}),
    override(shop, resources={"db": granted.database("studio/production/app:books/database:db")}),
    environment("staging", host, route(shop.processes["web"])),
    receive(bills),
)

# --- [REFUSED]

REFUSED = (
    node("site", env={"URL": db.url}),  # ty: ignore[invalid-argument-type]
    node("site", env={"URL": local_value(db.url, "none")}),  # ty: ignore[invalid-argument-type]
    node("site", env={"URL": t"{db.password}@{db.host}"}),  # ty: ignore[invalid-argument-type]
    node("site", env={"URL": join(db.password, "@", db.host)}),  # ty: ignore[invalid-argument-type]
    node("site", env={"CONFIG": json({"replicas": [{"url": db.url}]})}),  # ty: ignore[invalid-argument-type]
    node("site", env={"TOKEN": secret("TOKEN")}),  # ty: ignore[invalid-argument-type]
    node("site", env={"TOKEN": setting(secret("TOKEN"))}),  # ty: ignore[invalid-argument-type]
    node("site", env={"LEDGER": granted.database("studio/production/app:books/database:db").password}),  # ty: ignore[invalid-argument-type]
    node("site", env={"PASSWORD": output("studio/production/app:books/database:db", "password")}),  # ty: ignore[invalid-argument-type]
    node("site", env={"URL": output("studio/production/app:books/database:db", "url")}),  # ty: ignore[invalid-argument-type]
    container("search", image="busybox:1.37.0", env={"TOKEN": secret()}),  # ty: ignore[invalid-argument-type]
    container("search", image="busybox:1.37.0", env={"URL": db}),  # ty: ignore[invalid-argument-type]
    receive(queue()),  # ty: ignore[invalid-argument-type]
    queue(database=bills),  # ty: ignore[invalid-argument-type]
    override(shop, resources={"db": granted.machine("studio/production/machine:web")}),  # ty: ignore[invalid-argument-type]
    shop.resource(host),  # ty: ignore[invalid-argument-type]
    route({"port": 3000}),  # ty: ignore[invalid-argument-type]
    daemon("sync", command=["sync"], after=["daemon:net"]),  # ty: ignore[invalid-argument-type]
    daemon("sync", command="sync"),  # ty: ignore[invalid-argument-type]
    backend("studio", host),  # ty: ignore[invalid-argument-type]
    instance("queue", "jobs"),  # ty: ignore[invalid-argument-type]
    cache().read_url,  # ty: ignore[missing-attribute]
    granted.bucket("studio/production/bucket:media").pool_url,  # ty: ignore[missing-attribute]
    db.structure,  # ty: ignore[missing-attribute]
    container("search"),  # ty: ignore[missing-argument]
    container("search", image="busybox:1.37.0", replicas=2),  # ty: ignore[unknown-argument]
)
