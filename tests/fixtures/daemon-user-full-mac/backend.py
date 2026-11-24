from zirbana import backend, daemon, emit

emit(
    backend(
        "tools",
        local={
            "daemons": [
                daemon(
                    "sync",
                    command=("/opt/sync/sync", "--watch"),
                    scope="user",
                    env={"LOG": "warn", "QUERY": "a&b<c"},
                    cwd="/srv/sync",
                    limits={"files": 4096},
                    logs={"maxSize": "100 MB"},
                    keep={"start": "login", "restart": "always", "attempts": "unlimited", "ready": {"tcp": 9100, "within": "30s"}, "stop": {"signal": "TERM", "within": "45s"}},
                )
            ]
        },
    )
)
