from zirbana import backend, emit, environment

emit(backend("studio", environments=[environment("production")]))
