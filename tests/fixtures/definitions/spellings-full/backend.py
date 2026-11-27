from zirbana import app, backend, bucket, cache, kv, node, postgres, queue, receive, stream

inbox = queue("uploads-in")

studio = backend(
    "studio",
    apps=[
        app(
            "photo-desk",
            node("./apps/photo-desk"),
            needs={
                "mainDb": postgres(extensions=["vector", "pg_textsearch", "uuid-ossp"], structure={"folder": "./sql", "allow": ["<hazard>"]}),
                "Files": bucket(),
                "sessionCache": cache(),
                "loginState": kv(),
                "orderEvents": stream(),
                "uploadQueue": queue(),
                "inbox": inbox,
            },
        ),
        app("ingest2", node("./apps/ingest2"), needs={"db": postgres(extensions=["postgis"]), "THUMBS": bucket(), "uploads": receive(inbox)}),
    ],
)
