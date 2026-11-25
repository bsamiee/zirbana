from zirbana import app, backend, node, postgres

studio = backend("studio", apps=[app("portfolio", node("./apps/portfolio"), needs={"db": postgres()})])
