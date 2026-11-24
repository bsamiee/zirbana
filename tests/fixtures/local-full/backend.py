from zirbana import backend, container, daemon, emit, expiring, file

net = daemon("net", command=["net"])

emit(
    backend(
        "tools",
        local={
            "containers": [
                container(
                    "search",
                    image="<image>",
                    command=["search", "--serve"],
                    env={"LOG": "warn"},
                    lifetime=expiring("2d", renew="activity"),
                    keep={"start": "boot", "restart": "always", "attempts": "unlimited", "ready": {"tcp": 7700, "within": "30s"}, "stop": {"signal": "INT", "within": "1m"}},
                )
            ],
            "daemons": [
                daemon(
                    "sync",
                    command=["/opt/sync/sync", "--watch"],
                    binary=file("./bin/sync"),
                    scope="system",
                    env={"LOG": "warn"},
                    cwd="/srv/sync",
                    user="sync",
                    limits={"memory": "1GiB", "cpus": 2, "files": 4096},
                    after=[net],
                    logs={"maxSize": "100 MB"},
                    keep={"start": "boot", "restart": "always", "attempts": 5, "ready": "notify", "stop": {"signal": "HUP", "within": "30s"}},
                ),
                net,
            ],
        },
    )
)
