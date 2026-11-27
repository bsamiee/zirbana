from zirbana import app, backend, bucket, cache, kv, node, postgres, queue, receive, secret, setting, stream

uploads = queue("uploads")
api_url = setting("<url>")

studio = backend(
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
                "uploads": receive(uploads),
            },
            settings={"apiUrl": api_url, "logLevel": setting("info"), "stripeKey": secret()},
            processes={
                "web": {
                    "entry": ["dist/server.js"],
                    "port": 3000,
                    "memory": "512MiB",
                    "cpus": 2,
                    "keep": {"ready": {"http": ":3000/health", "within": "30s"}, "stop": {"signal": "INT", "within": "20s"}},
                },
                "work": {"entry": ["node", "dist/work.js"], "once": True, "gpus": 1},
            },
        )
    ],
)
