from zirbana import backblaze, backend, cloudflare, digitalocean, environment, machine, rustfs, tailscale

studio = backend(
    "studio",
    network=tailscale.tailnet(),
    forms=[cloudflare.r2()],
    environments=[
        environment(
            "production",
            machines=[machine("web", digitalocean.server(size="<plan>"))],
            members=[rustfs()],
            backup=backblaze.b2("studio-backup"),
        )
    ],
)
