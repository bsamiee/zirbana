from zirbana import app, backend, node, queue, receive

uploads = queue("uploads", retention="30d")

studio = backend(
    "studio",
    apps=[
        app("portfolio", node("./apps/portfolio"), needs={"jobs": queue(retention="1d"), "mail": queue(), "uploads": uploads}),
        app("resize", node("./apps/resize"), needs={"inbox": receive(uploads), "thumbs": receive(queue("thumbs"))}),
    ],
)
