from zirbana import backblaze, backend, environment, machine, ssh, tailscale

box = machine("box", ssh(host="203.0.113.7"))

tools = backend("tools", network=tailscale.tailnet(), forms=[backblaze.b2()], environments=[environment("home", machines=[box])])
