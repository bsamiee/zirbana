# Zirbana

A software development kit for a whole backend: a project imports it in its own language and declares machines, containers, backend parts, apps, background processes, and background work as short values in code. An engine this product ships makes real systems match those declarations and keeps them matched.

Read `docs/BRIEF.md` first.

```text
zirbana
├── crates
│   ├── schema          # every declarable shape with schema.json derived from it, and resource types later crates share
│   ├── resolve         # model to resources: defaults, forms, placement, refusals
│   ├── plan            # units, ordering, wanted against live, apply, and the trait of procedures
│   ├── drivers         # docker, machine, supervisor, vendor, network, cluster, and helper programs: one module each
│   ├── catalog         # one folder per category, one file per member
│   ├── vendors         # one file per vendor: typed values to provider resources
│   ├── store           # everything stored: OpenTofu state, ledger, credentials, locks, root key
│   ├── engine          # the program: command line, emit, check, held session, MCP, lifetimes, operations, wiring of every engine crate
│   ├── generate        # per language: declaring package, accessor
│   ├── worker-core     # decisions only: no I/O, no clock, no async runtime
│   ├── worker          # published worker crate: source drivers, poll and complete
│   ├── worker-node     # one native library
│   ├── worker-python   # one native library
│   └── worker-dotnet   # one native library
├── languages
│   ├── typescript      # zirbana, worker
│   ├── python          # zirbana, worker
│   └── dotnet          # Zirbana, Zirbana.Worker
├── tests
│   ├── documents       # one definition per case, with its golden document
│   └── live            # real Docker, real machines
├── xtask               # repository tasks, run as cargo xtask, driving each language's own build tool
├── docs
├── rust-toolchain.toml # exact Rust channel
└── mise.toml           # Node, pnpm, Python, uv, .NET, OpenTofu
```

Commands that exist today:
- `mise install` installs the tools `mise.toml` pins
- `cargo check --workspace` checks every crate
- `cargo xtask` runs the repository tasks, of which none exists yet
