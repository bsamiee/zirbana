from zirbana import app, backend, node

studio = backend("studio", apps=[app("portfolio", node("./apps/portfolio"))])
