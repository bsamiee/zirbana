from zirbana import app, backend, bucket, cache, container, emit, node, postgres, queue, stream

uploads = queue("uploads")

emit(
    backend(
        "studio",
        local={"containers": [container("search", image="<image>")]},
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
            app("resize", node("./apps/resize"), needs={"db": postgres(extensions=["postgis", "pg_partman"]), "thumbs": bucket(), "cache": cache(), "inbox": uploads}),
        ],
    )
)
