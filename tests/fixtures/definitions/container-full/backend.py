from zirbana import backend, container

tools = backend(
    "tools",
    local={
        "containers": [
            container(
                "search",
                image="busybox:1.37.0",
                command=["search", "--serve"],
                env={"LOG": "warn", "CACHE": "off"},
                keep={"start": "manual", "restart": "on-failure", "attempts": 3, "ready": {"exec": ["search", "--check"], "within": "30s"}, "stop": {"signal": "INT", "within": "1500ms"}},
            )
        ],
    },
)
