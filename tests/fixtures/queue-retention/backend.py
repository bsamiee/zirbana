from zirbana import app, backend, emit, node, queue

uploads = queue("uploads", retention="30d")

emit(
    backend(
        "studio",
        apps=[
            app("portfolio", node("./apps/portfolio"), needs={"jobs": queue(retention="1d"), "mail": queue(), "uploads": uploads}),
            app("resize", node("./apps/resize"), needs={"inbox": uploads, "thumbs": queue("thumbs")}),
        ],
    )
)
