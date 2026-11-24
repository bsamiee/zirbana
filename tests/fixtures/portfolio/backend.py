from zirbana import app, backend, bucket, cache, emit, kv, node, postgres, queue, secret, setting, stream

uploads = queue("uploads")
api_url = setting("<url>")

emit(
    backend(
        "studio",
        apps=[
            app(
                "portfolio",
                node("./apps/portfolio", build=["pnpm", "run", "bundle"], cache=[".cache"], env={"API_URL": api_url}),
                needs={
                    "db": postgres(extensions=["vector"], structure={"folder": "./sql", "allow": ["<hazard>"]}),
                    "files": bucket(),
                    "media": bucket(public=True, cors=["https://example.com", "http://localhost:3000"], expire="30d", versions=True),
                    "cache": cache(),
                    "sessions": kv(),
                    "events": stream(),
                    "jobs": queue(),
                    "uploads": uploads,
                },
                settings={"apiUrl": api_url, "logLevel": setting("info"), "stripeKey": secret()},
                processes={
                    "web": {
                        "entry": "dist/server.js",
                        "port": 3000,
                        "replicas": 2,
                        "keep": {"start": "manual", "restart": "on-failure", "attempts": 3, "ready": {"http": ":3000/health", "within": "30s"}, "stop": {"signal": "INT", "within": "20s"}},
                    },
                    "work": {"entry": "dist/work.js", "replicas": 2},
                },
            )
        ],
    )
)
