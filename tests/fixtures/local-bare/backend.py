from zirbana import backend, container, daemon

tools = backend(
    "tools",
    local={
        "containers": [container("search", image="busybox:1.37.0")],
        "daemons": [daemon("sync", command=["sync"])],
    },
)
