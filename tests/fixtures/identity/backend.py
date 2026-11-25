from zirbana import app, backend, files, identity, node, python

tally = backend(
    "tally",
    apps=[
        app("web", node("./apps/web"), needs={"auth": identity(callback="/auth/callback", native=["com.example.tally:/callback"])}),
        app("api", python("./apps/api"), needs={"auth": identity()}),
        app("docs", files("./apps/docs/public"), needs={"auth": identity(callback="/callback")}),
    ],
)
