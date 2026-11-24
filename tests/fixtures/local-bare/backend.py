from zirbana import backend, container, daemon, emit

emit(
    backend(
        "tools",
        local={
            "containers": [container("search", image="<image>")],
            "daemons": [daemon("sync", command=("sync",))],
        },
    )
)
