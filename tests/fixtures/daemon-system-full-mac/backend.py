from zirbana import backend, daemon, emit

emit(
    backend(
        "tools",
        local={
            "daemons": [
                daemon(
                    "sync",
                    command=("/opt/sync/sync", "--watch"),
                    scope="system",
                    env={"LOG": "warn", "QUERY": "a&b<c"},
                    cwd="/srv/sync",
                    user="backup",
                    limits={"files": 4096},
                    logs={"maxSize": "100 MB"},
                    keep={"start": "boot", "restart": "always", "attempts": "unlimited", "ready": {"tcp": 9100, "within": "30s"}, "stop": {"signal": "TERM", "within": "45s"}},
                )
            ]
        },
    )
)
