from zirbana import app, backend, node, stream

studio = backend(
    "studio",
    apps=[
        app("portfolio", node("./apps/portfolio"), needs={"events": stream(retention="3d")}),
        app("tracker", node("./apps/tracker"), needs={"clicks": stream(retention="PT36H")}),
    ],
)
