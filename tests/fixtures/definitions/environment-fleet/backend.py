from zirbana import backend, cache, cloudflare, container, daemon, environment, instance, machine, place, ssh, stable, tailscale

one = machine("one", ssh(host="10.0.0.1"))
two = machine("two", ssh(host="two.fleet.example", user="ops"))
three = machine("three", ssh(host="2001:db8::3"))
sessions = instance(cache, "sessions")
search = container("search", image="busybox:1.37.0", port=7700, lifetime=stable())
exporter = daemon("exporter", command=["exporter"])

studio = backend(
    "studio",
    network=tailscale.tailnet(),
    forms=[cloudflare.r2()],
    environments=[
        environment(
            "fleet",
            machines=[one, two, three],
            scheduling="cluster",
            instances=[sessions],
            place=[place(sessions, on=two), place(search, on=[two, three], replicas=2), place(exporter)],
            containers=[search],
            daemons=[exporter],
        )
    ],
)
