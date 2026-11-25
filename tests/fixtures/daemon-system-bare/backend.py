from zirbana import backend, daemon

tools = backend("tools", local={"daemons": [daemon("sync", command=("/opt/sync/sync", "--watch"), scope="system")]})
