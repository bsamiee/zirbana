from zirbana import backblaze, backend, doppler, emit, environment, machine, ssh

box = machine("box", ssh(host="203.0.113.7"))

emit(
    backend(
        "tools",
        account={"secrets": doppler.project("tools"), "store": backblaze.b2("tools-state")},
        environments=[environment("home", machines=[box])],
    )
)
