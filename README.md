# Zirbana

Zirbana is a software development kit for a whole backend: a project imports it in its own language and declares machines, containers, backend parts (a database, object storage, a cache, a reverse proxy), apps, background processes, and background work as short values in code. An engine this product includes makes real systems match those declarations and keeps them matched.

Read `docs/BRIEF.md` first, and `docs/STANDARD.md` before writing Rust.

```text
zirbana
├── crates
│   ├── types           # document shapes, the interface description derived from them, and the traits of procedures
│   ├── resolver        # model to resources: defaults, forms, placement, refusals; pure
│   ├── planner         # units, ordering, wanted against live
│   ├── executor        # apply: carries out a plan through drivers, looks up procedures
│   ├── drivers         # docker, machine, supervisor, vendor, network, ssh, git: a folder each, and fetch
│   ├── catalog         # one folder per category, one file per member until its second form; bases
│   ├── providers       # one file per vendor: typed vendor values to provider resources
│   ├── store           # everything stored: OpenTofu state, ledger, credentials, locks, root key
│   ├── codegen         # per language: builders of a declaring package, accessor
│   ├── zirbana         # the binary: src/commands, check, session, mcp, lifetimes
│   ├── worker          # poll and complete on serialized messages, stores, decisions, the Rust API; published
│   └── worker-c        # the C interface over worker
├── packages
│   ├── javascript      # zirbana, worker (with its Node-API binding crate: Cargo.toml, src, src-js)
│   ├── python          # zirbana, worker (with its PyO3 binding crate: Cargo.toml, src, python)
│   └── dotnet          # Zirbana, Zirbana.Worker
├── tests               # one Cargo package; fixtures holds golden documents
├── live-tests          # one Cargo package against real Docker and real machines
├── xtask               # codegen and checks that need the Rust types
├── docs
├── Cargo.toml  Cargo.lock  rust-toolchain.toml  rustfmt.toml  clippy.toml  deny.toml  .cargo/config.toml
├── mise.toml           # runtimes and tasks
└── package.json  pnpm-workspace.yaml  pnpm-lock.yaml
```

```sh
mise run gate                   # format, clippy, the shared lint library, bans, tests with the census
mise tasks                      # javascript:install, python:lock, python:build, dotnet:build
```
