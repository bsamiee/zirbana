from zirbana import backend, container, daemon, emit, expiring

emit(
    backend(
        "tools",
        local={
            "docker": {"cpus": 4, "memory": "8GiB", "start": "login"},
            "containers": [container("scratch", image="<image>", lifetime=expiring("2d", renew="activity"))],
            "daemons": [daemon("sync", command=("/opt/sync/sync", "--watch"), keep={"start": "login", "restart": "on-failure"})],
        },
    )
)
