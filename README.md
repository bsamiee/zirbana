# [ZIRBANA]

Zirbana (زیربنا, infrastructure) runs a backend from one typed definition. Write the apps and their dependencies in TypeScript or Python. The Rust engine builds images, starts services, supplies connections and deploys to Linux machines.

## [01]-[DEFINITION]

In `backend.ts`, the [guestbook](examples/guestbook/backend.ts) requests PostgreSQL for a Node app.

```ts
import { app, backend, node, postgres } from 'zirbana';

const api = app('api', node('./api'), {
    resources: { db: postgres({ structure: './sql', extensions: ['pg_trgm'] }) },
    processes: { web: { entry: ['node', 'server.ts'], port: 8080 } },
});

export default backend('guestbook', api);
```

`./api` is an ordinary Node project with no Dockerfile. Its database gets its own roles, the tables in `api/sql`, and direct and pooled URLs. The app imports its typed connections from a generated file.

```ts
import postgres from 'postgres';
import { getDb } from './zirbana/resources.ts';

const sql = postgres(getDb().poolUrl);
```

## [02]-[RUN]

From the repository root, enter the development environment and start the guestbook. This example uses Nix and Docker.

```sh
nix develop
pnpm install --frozen-lockfile
cargo build --locked --bin zirbana
export PATH="$PWD/target/debug:$PATH"
cd examples/guestbook
zirbana up
```

Use a second terminal to add an entry and search for it.

```sh
curl --data-binary 'Hello from the guestbook' http://127.0.0.1:8080/
curl 'http://127.0.0.1:8080/?q=guestbook'
```

`zirbana up` serves until interrupted, then deletes its containers and keeps its database for the next run.

`zirbana generate` writes the typed file and starts nothing. From the repository root, install the API dependencies and compile the definition with the app.

```sh
pnpm --dir examples/guestbook/api install --frozen-lockfile --ignore-workspace
pnpm exec tsc --project examples/guestbook
```

Tests can request an isolated database with the same schema and extensions.

```ts
import { fixture } from 'zirbana/testing';
import { fixtures } from './zirbana/resources.ts';

await using db = await fixture(fixtures.db);
```

## [03]-[DEPLOY]

`environment('production', { machines: [web] })` in the example names one Linux machine reached over SSH. Supply the login for that machine. Review the proposed changes before deploying.

```sh
export GUESTBOOK_HOST=203.0.113.7 GUESTBOOK_USER=root
export ZIRBANA_MACHINE_WEB_KEY="$(cat ~/.ssh/id_ed25519)"
zirbana plan production
zirbana apply production
zirbana logs api.web production --tail 20
zirbana connect api.db production
```

SSH users need Docker access or passwordless `sudo`. This example keeps deployment state in the operator’s home directory. Teams can select a dedicated remote state bucket. See [the CLI](cli/README.md) for deployment, recovery and removal.

## [04]-[REPOSITORY]

| [INDEX] | [PATH]                                         | [HOLDS]                                   |
| :-----: | :--------------------------------------------- | :---------------------------------------- |
|  [01]   | [`sdks/`](sdks)                                | Language packages and engine clients      |
|  [02]   | [`cli/`](cli)                                  | `zirbana` command                         |
|  [03]   | [`crates/`](crates)                            | Engine and the libraries it is built from |
|  [04]   | [`docs/BRIEF.md`](docs/BRIEF.md)               | Purpose and scope                         |
|  [05]   | [`docs/SHAPE.md`](docs/SHAPE.md)               | Current usage and target interface        |
|  [06]   | [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) | Execution paths and package ownership     |
|  [07]   | [`docs/design/`](docs/design)                  | Design of each subject                    |
|  [08]   | [`docs/ROADMAP.md`](docs/ROADMAP.md)           | Unfinished work                           |
