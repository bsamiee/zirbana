from zirbana import app, backend, emit, node, postgres

emit(backend("studio", apps=[app("portfolio", node("./apps/portfolio"), needs={"db": postgres()})]))
