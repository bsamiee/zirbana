from zirbana import backend, container, daemon, file

tools = backend(
    "tools",
    local={
        "daemons": [daemon("exporter", command=["exporter"], binary=file("./bin/exporter"), keep={"restart": "always", "ready": {"http": ":9100/metrics", "within": "30s"}})],
        "containers": [container("search", image="<image>", keep={"restart": "always", "ready": {"http": ":8080/health"}})],
    },
)
