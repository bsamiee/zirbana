from zirbana import backblaze, backend, cloudflare, digitalocean, doppler, environment, machine, rustfs, tailscale

studio = backend(
    "studio",
    network=tailscale.tailnet(),
    forms=[cloudflare.r2(), doppler.project()],
    environments=[
        environment(
            "production",
            zone=cloudflare.zone("example.com"),
            machines=[machine("web", digitalocean.server(size="<plan>", region="<region>"))],
            forms=[backblaze.b2()],
            members=[rustfs()],
            backup=cloudflare.r2("studio-backup"),
        )
    ],
)
