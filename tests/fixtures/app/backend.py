from zirbana import app, backend, emit, node

emit(backend("studio", apps=[app("portfolio", node("./apps/portfolio"))]))
