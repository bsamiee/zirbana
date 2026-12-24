# [ZIRBANA]

Zirbana (زیربنا, infrastructure) runs a backend from one typed definition. Write the apps and their dependencies in TypeScript or Python. The Rust engine builds images, starts services, supplies connections and deploys to Linux machines.

## [01]-[DEFINITION]

In `backend.ts`, the [guestbook](examples/guestbook/backend.ts) requests PostgreSQL for a Node app.

```ts
import { app, backend, node, postgres } from 'zirbana';

export default backend(
    'guestbook',
    app('api', node('./api'), {
        resources: { db: postgres({ structure: './sql', queries: './queries', extensions: ['pg_trgm'] }) },
        processes: { web: { entry: ['node', 'server.ts'], port: 8080 } },
    }),
);
```

Declare tables in `api/sql` and keep each query in its own file under `api/queries`. The engine prepares [search.sql](examples/guestbook/api/queries/search.sql) against the declared database. Import `getDb` and `queries`, then pass a Postgres.js client or transaction to `queries.db.search`.

```ts
import postgres from 'postgres';
import { getDb, queries } from './zirbana/resources.ts';

await using sql = postgres(getDb().poolUrl);
const entries = await queries.db.search(sql, 'guestbook');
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

To work on the app without running it, generate the same file separately. Queries need Docker for a temporary PostgreSQL database. Ordinary connection readers need no running services. Run these commands from the repository root.

```sh
pnpm --dir examples/guestbook/api install --frozen-lockfile --ignore-workspace
zirbana -C examples/guestbook generate
pnpm exec tsc --project examples/guestbook
```

Tests can request an isolated database with the same schema and extensions.

```ts
import { fixture } from 'zirbana/testing';
import { fixtures } from './zirbana/resources.ts';

await using db = await fixture(fixtures.db);
```

## [03]-[DEPLOY]

`environment('production', web)` in the example names one Linux machine reached over SSH. Supply the login for that machine. Review the proposed changes before deploying.

```sh
export GUESTBOOK_HOST=203.0.113.7 GUESTBOOK_USER=root
export ZIRBANA_MACHINE_WEB_KEY="$(cat ~/.ssh/id_ed25519)"
zirbana plan production
zirbana apply production
zirbana logs app:api/process:web production --tail 20
zirbana connect app:api/database:db production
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
