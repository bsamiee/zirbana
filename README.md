# [ZIRBANA]

Zirbana is a software development kit for a whole backend: a project imports it in its own language and declares machines, containers, backend parts (a database, object storage, a cache, a reverse proxy), apps, background processes, and background work as short values in code. An engine this product includes makes real systems match those declarations and keeps them matched.

Use `docs/BRIEF.md` for product scope, `docs/STANDARD.md` for checks, and `docs/ARCHITECTURE.md` for workspace layout.

With Nix installed, run the workspace gate from the repository root.

```sh
nix develop -c cargo xtask gate
```

Use `nix develop` to enter the same development environment for individual commands.
Run `nix run .#setup` once per clone to install its Git hooks.

```sh
pnpm install --frozen-lockfile
uv sync --locked --package zirbana
cargo xtask check
```

Run `uv lock` to refresh the Python lockfile or `uv build --wheel --package zirbana` to build the wheel.

Local integration cases require Docker and, on macOS, Lima. Hosted macOS CI selects `NEXTEST_PROFILE=hosted-mac`.
