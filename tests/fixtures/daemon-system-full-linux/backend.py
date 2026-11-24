from zirbana import backend, daemon, emit

net = daemon("net", command=("/opt/net/net",), scope="system")

emit(
    backend(
        "tools",
        local={
            "daemons": [
                daemon(
                    "sync",
                    command=("/opt/sync/sync", "--watch"),
                    scope="system",
                    env={"LOG": "warn"},
                    cwd="/srv/sync",
                    user="backup",
                    limits={"memory": "1GiB", "cpus": 2, "files": 4096},
                    after=[net],
                    logs={"maxSize": "100 MB"},
                    keep={"start": "boot", "restart": "always", "attempts": 5, "ready": "notify", "stop": {"signal": "HUP", "within": "45s"}},
                ),
                net,
            ]
        },
    )
)
