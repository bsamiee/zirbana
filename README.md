# [ZIRBANA]

Zirbana is a software development kit for declaring a backend in code. Its engine reconciles machines, containers, services, apps, daemons, and background work with the project's definition.

Use `docs/BRIEF.md` for product scope, `docs/STANDARD.md` for checks, and `docs/ARCHITECTURE.md` for workspace layout.

## [01]-[DEVELOPMENT]

Run the workspace gate from the repository root. Its slow steps install locked JavaScript and Python dependencies before their checks.

```sh
nix develop -c hk check --all --slow
```

Run `nix run .#setup` once per clone to install Git hooks, link the lint baseline, and prepare the Python environment for editors. Run `dev-setup uv` from the development shell after `uv.lock` changes.

Use `nix develop` for individual commands. Run `cargo xtask check` to check generated files. Use `pnpm install --frozen-lockfile` for standalone JavaScript work, `uv lock` to refresh the Python lockfile, or `uv build --wheel --package zirbana` to build the wheel.

## [02]-[INTEGRATION]

Nix supplies workspace tools. Docker cases on Linux need access to the rootful daemon at `/var/run/docker.sock`. On macOS, they use Zirbana's Lima guest. Hosted macOS CI selects the nextest `hosted-mac` profile, which excludes Docker and Lima cases.

## [03]-[RELEASE_TRIAL]

To install and run packaged releases locally as CI does, set `RUN_ID` to the Release workflow run, `VERSION` to its workspace version, and `RID` to your host's release platform (`osx-arm64`, `linux-arm64`, or `linux-x64`).

```sh
ARTIFACTS="$(mktemp -d)"
gh run download "$RUN_ID" --dir "$ARTIFACTS" --name npm-tarballs --name nuget-packages --name "platform-$RID"
nix develop .#ci-install -c node live-tests/tests/engine_binary_arrives/verify.ts "$ARTIFACTS" "$RID" "$VERSION"
```
