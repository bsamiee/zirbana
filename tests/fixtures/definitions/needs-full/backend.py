from zirbana import app, backend, bucket, cache, container, node, postgres, queue, receive, stream

uploads = queue("uploads")

studio = backend(
    "studio",
    local={"containers": [container("search", image="busybox:1.37.0")]},
    apps=[
        app(
            "portfolio",
            node("./apps/portfolio"),
            needs={
                "db": postgres(extensions=["vector"], structure={"folder": "./sql", "allow": ["<hazard>"]}),
                "files": bucket(),
                "cache": cache(),
                "events": stream(),
                "jobs": queue(),
                "uploads": uploads,
            },
        ),
        app("resize", node("./apps/resize"), needs={"db": postgres(extensions=["postgis", "pg_partman"]), "thumbs": bucket(), "cache": cache(), "inbox": receive(uploads)}),
    ],
)
