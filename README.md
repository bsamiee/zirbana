# Zirbana

Zirbana is a software development kit for a whole backend: a project imports it in its own language and declares machines, containers, backend parts (a database, object storage, a cache, a reverse proxy), apps, background processes, and background work as short values in code. An engine this product includes makes real systems match those declarations and keeps them matched.

Read `docs/BRIEF.md` first, `docs/STANDARD.md` before writing Rust, and `docs/ARCHITECTURE.md` section 06 for where each crate, package, and test sits.

```sh
mise run gate                   # format, clippy, the shared lint library, bans, tests with the metrics
mise tasks                      # javascript:install, python:lock, python:build
```
