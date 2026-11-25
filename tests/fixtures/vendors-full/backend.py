from zirbana import backblaze, backend, cloudflare, digitalocean, doppler, environment, github, machine, rustfs, tailscale

studio = backend(
    "studio",
    account={
        "repository": github.repository(visibility="private", merge="rebase"),
        "zones": [cloudflare.zone("example.com"), cloudflare.zone("docs.example.org")],
        "network": tailscale.tailnet(),
        "secrets": doppler.project("studio"),
        "store": cloudflare.r2("studio-state"),
    },
    environments=[
        environment(
            "production",
            machines=[machine("web", digitalocean.server(size="<plan>", region="<region>"))],
            forms=[backblaze.b2()],
            members=[rustfs()],
            backup=cloudflare.r2("studio-backup"),
        )
    ],
)
