from zirbana import backend, daemon, emit

emit(backend("tools", local={"daemons": [daemon("sync", command=("/opt/sync/sync", "--watch"), scope="system")]}))
