from zirbana import backend, container, emit

emit(
    backend(
        "tools",
        local={
            "containers": [
                container(
                    "search",
                    image="<image>",
                    command=["search", "--serve"],
                    env={"LOG": "warn", "CACHE": "off"},
                    keep={"start": "manual", "restart": "on-failure", "attempts": 3, "ready": {"exec": ["search", "--check"], "within": "30s"}, "stop": {"signal": "INT", "within": "1500ms"}},
                )
            ],
        },
    )
)
