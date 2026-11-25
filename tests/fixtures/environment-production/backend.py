from zirbana import app, backblaze, backend, bucket, cloudflare, container, daemon, doppler, environment, file, files, identity, instance, machine, node, place, postgres, queue, receive, route, secret, set, setting, ssh, tailscale

uploads = queue("uploads", retention="7d")

portfolio = app(
    "portfolio",
    node("./apps/portfolio"),
    needs={"uploads": uploads},
    settings={"logLevel": setting("info"), "stripeKey": secret()},
    processes={"web": {"entry": ["dist/server.js"], "port": 3000}, "work": {"entry": ["dist/work.js"]}},
)
resize = app("resize", node("./apps/resize"), needs={"inbox": receive(uploads)}, processes={"work": {"entry": ["dist/work.js"]}})
docs = app("docs", files("./apps/docs/public"))

web = machine("web", ssh(host="203.0.113.7", user="deploy"))
box = machine("box", ssh(host="box.example.com", user="ops"))
search = container("search", image="<image>", port=8080, keep={"restart": "always", "ready": {"http": "/health"}})
exporter = daemon("exporter", command=["exporter"], binary=file("./bin/exporter"), keep={"restart": "always", "ready": {"http": ":9100/metrics", "within": "30s"}})
main = instance(postgres, "main", major=19, move="logical")

studio = backend(
    "studio",
    network=tailscale.tailnet(),
    forms=[backblaze.b2(), doppler.project()],
    apps=[portfolio, resize, docs],
    environments=[
        environment(
            "production",
            zone=cloudflare.zone("example.com"),
            label="live",
            machines=[web, box],
            scheduling="machine",
            instances=[main, instance(postgres, "jobs", serves=[resize, uploads])],
            apps=[portfolio, resize],
            place=[
                place(portfolio["processes"]["work"], on=[web, box], replicas=3),
                place(search, on=box),
                place(exporter, on=box),
                place(main, on=box),
                place(bucket, on=backblaze.b2()),
                place(identity),
            ],
            routes=[
                route(portfolio["processes"]["web"]),
                route(search, subdomain="search"),
                route(portfolio["processes"]["web"], subdomain="www.app", path="/portfolio", timeout="1m", zone=cloudflare.zone("example.org")),
                route(identity, subdomain="login"),
            ],
            settings=[set(portfolio, {"logLevel": "warn"})],
            containers=[search],
            daemons=[exporter],
        )
    ],
)
