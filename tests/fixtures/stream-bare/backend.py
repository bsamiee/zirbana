from zirbana import app, backend, node, stream

studio = backend("studio", apps=[app("portfolio", node("./apps/portfolio"), needs={"events": stream()})])
