from zirbana import backblaze, backend, doppler, environment, machine, ssh

box = machine("box", ssh(host="203.0.113.7"))

tools = backend(
    "tools",
    account={"secrets": doppler.project("tools"), "store": backblaze.b2("tools-state")},
    environments=[environment("home", machines=[box])],
)
