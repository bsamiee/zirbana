from zirbana import backend, environment

studio = backend("studio", environments=[environment("production")])
