# Zirbana

Declare a backend in TypeScript or Python. The Rust engine resolves what each app needs, builds its image, starts its services and connects the running app to them. Use the same definition for a local session and a detached deployment.

The guestbook is a working example. One Node process writes through PgBouncer to PostgreSQL 19. PostgreSQL generates UUIDv7 identifiers and indexes message searches with `pg_trgm`. The definition requests `pg_stat_statements` and the engine supplies the preload. The application only reads its generated database interface.

## Run the guestbook from this checkout

From the repository root, enter the development shell and build the CLI and TypeScript package.

```sh
nix develop
pnpm install --frozen-lockfile
pnpm --dir examples/guestbook/api install --frozen-lockfile --ignore-workspace
pnpm exec tsc --build packages/javascript/zirbana
cargo build --locked --bin zirbana
export PATH="$PWD/target/debug:$PATH"
cd examples/guestbook
zirbana up
```

Use a second terminal to write and read an entry. The local session owns the running processes.

```sh
curl --data-binary 'Hello from the guestbook' http://127.0.0.1:8080/
curl 'http://127.0.0.1:8080/?q=guestbook'
```

## Deploy to a Linux machine

The example names one machine `web`. Set `GUESTBOOK_HOST`, `GUESTBOOK_USER` and `GUESTBOOK_PORT` for SSH. Supply the private key text in `ZIRBANA_MACHINE_WEB_KEY`. Use a Linux account with Docker access or permission to install the machine prerequisites. The target needs room for the build, application and data volume.

```sh
zirbana plan production --json
zirbana apply production
zirbana connect machine:web production -- curl -fsS http://127.0.0.1:8080/
zirbana logs api.web production --tail 20
zirbana connect api.db production
zirbana metrics production --json
```

The process listens on the remote machine's loopback address. It keeps serving after the CLI exits. Reapply from the same project and state store to update it. The default state lives under the invoking user's home directory. Keep that state with the deployment.

## Deployment limits

The current engine operates on individual machines. It can use direct SSH, attach to selected cloud instances, or request a DigitalOcean Droplet. Provider planning covers more targets than provisioning. Named apply rejects unsupported public routes, virtual network provisioning, hosted services, backup plans and cluster scheduling.

An existing remote state bucket that still uses separate `state.age`, `credentials.age` and lock objects needs an explicit import. This version refuses to initialize over that layout. Keep using the previous release for those deployments until an importer is available.

A replacement can interrupt traffic when two versions need the same listener or writable volume. Restoring a previous container cannot undo committed database changes. The guestbook demonstrates the deployment path. Production data still needs an independent recovery strategy.
