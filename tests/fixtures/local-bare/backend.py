from zirbana import backend, container, daemon

tools = backend(
    "tools",
    local={
        "containers": [container("search", image="<image>")],
        "daemons": [daemon("sync", command=["sync"])],
    },
)
