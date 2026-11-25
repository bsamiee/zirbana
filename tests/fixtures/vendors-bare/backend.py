from zirbana import backblaze, backend, cloudflare, doppler, environment, hetzner, machine, rustfs, tailscale

studio = backend(
    "studio",
    account={
        "zones": [cloudflare.zone("example.com")],
        "network": tailscale.tailnet(),
        "secrets": doppler.project("studio"),
        "store": backblaze.b2("studio-state"),
    },
    environments=[
        environment(
            "production",
            machines=[machine("web", hetzner.server(size="<plan>"))],
            forms=[cloudflare.r2()],
            members=[rustfs()],
            backup=backblaze.b2("studio-backup"),
        )
    ],
)
