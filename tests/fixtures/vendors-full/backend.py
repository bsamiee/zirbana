from zirbana import backblaze, backend, cloudflare, doppler, environment, github, hetzner, machine, rustfs, tailscale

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
            machines=[machine("web", hetzner.server(size="<plan>", region="<region>"))],
            forms=[backblaze.b2()],
            members=[rustfs()],
            backup=cloudflare.r2("studio-backup"),
        )
    ],
)
