from zirbana import backend, cloudflare, environment, machine, ssh, tailscale

box = machine("box", ssh(host="203.0.113.7"))

tools = backend("tools", network=tailscale.tailnet(), forms=[cloudflare.r2()], environments=[environment("home", machines=[box])])
