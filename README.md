# [ZIRBANA]

Zirbana (زیربنا, infrastructure) runs a company's backend from one definition in TypeScript or Python. Each app asks for what it needs, such as a database. Each environment names the machines and services that supply it. One Rust engine runs the same definition on a laptop and deploys it to Linux machines.

- Start every app with its real services on a laptop, without a Zirbana account
- Read connections through typed code generated for Node, Python, .NET and Rust apps
- See what a change does to running apps, data and cost before you apply it
- Repeat an interrupted deployment to continue it
- Keep a database after its declaration is gone, until you ask to delete it
- Use one [Rust library](docs/ARCHITECTURE.md#04-libraries) alone, for DNS, backups, job queues or `systemd` units

Package registries do not hold Zirbana yet. Build the engine from this repository.

## [01]-[DEFINITION]

This [`backend.ts`](examples/guestbook/backend.ts) declares a guestbook, a Node app with a PostgreSQL database. It runs on a laptop and deploys to one machine.

```ts
import { app, backend, environment, machine, node, postgres, ssh } from 'zirbana';

const db = postgres({
    structure: './sql',
    queries: './queries',
    extensions: ['pg_stat_statements', 'pg_trgm'],
    settings: { statement_timeout: '3s', jit: false },
});

const api = app('api', node('./api'), {
    resources: { db },
    processes: { web: { entry: ['node', 'server.ts'], port: 8080, keep: { ready: { http: '/' } } } },
});

const web = machine('web', ssh({
    host: process.env.GUESTBOOK_HOST ?? '127.0.0.1',
    port: Number(process.env.GUESTBOOK_PORT ?? 22),
    user: process.env.GUESTBOOK_USER ?? 'root',
}));

export default backend('guestbook', api, environment('production', web));
```

Files in `api/sql` state the tables the database should have, and the engine brings each database to that schema. Each file in `api/queries` holds one query. The engine prepares it against the schema and generates a typed function. [`server.ts`](examples/guestbook/api/server.ts) calls [`search.sql`](examples/guestbook/api/queries/search.sql) through its own Postgres.js client.

```ts
import postgres from 'postgres';
import { getDb, queries } from './zirbana/resources.ts';

const sql = postgres(getDb().poolUrl);
const entries = await queries.db.search(sql, 'guestbook');
```

## [02]-[RUN]

Install [Nix](https://nixos.org/download/) with flakes enabled, on Linux or an Apple silicon Mac. The engine uses the Docker already running on the computer. Without one, it installs Docker on Linux through `sudo` and starts a Linux virtual machine on a Mac.

From the repository root, build the engine and start the guestbook.

```sh
nix develop
pnpm install --frozen-lockfile
cargo build --locked --bin zirbana
export PATH="$PWD/target/debug:$PATH"
cd examples/guestbook
zirbana up
```

When `zirbana up` prints `app:api/process:web ready at 127.0.0.1:8080`, add an entry from a second terminal and search for it.

```sh
curl --data-binary 'Hello from the guestbook' http://127.0.0.1:8080/
curl 'http://127.0.0.1:8080/?q=guestbook'
```

Press Ctrl+C to stop. Zirbana deletes the containers and keeps the database for the next run.

### [02.1]-[TYPES]

To write app code against the generated types without starting the app, stay in `examples/guestbook` and generate them. Checking the queries needs Docker.

```sh
pnpm --dir api install --frozen-lockfile --ignore-workspace
zirbana generate
pnpm exec tsc
```

### [02.2]-[TESTS]

Tests in `api` can start a database of their own with the same schema, settings and extensions. The `engine` option selects the `zirbana` you built.

```ts
import { Engine } from 'zirbana/engine';
import { fixture } from 'zirbana/testing';
import { fixtures } from './zirbana/resources.ts';

const engine = new Engine({ executable: 'zirbana' });
await using db = await fixture(fixtures.db, { engine });
```

## [03]-[DEPLOY]

To deploy the guestbook, supply the address and private key of a Linux machine you reach over SSH. Sign in as `root` or as a user with passwordless `sudo`. The engine installs Docker there if it is missing. Run the commands in `examples/guestbook` and read the plan before you apply it.

```sh
export GUESTBOOK_HOST=203.0.113.7 GUESTBOOK_USER=root
export ZIRBANA_MACHINE_WEB_KEY="$(cat ~/.ssh/id_ed25519)"
zirbana plan production
zirbana apply production
zirbana logs app:api/process:web production --tail 20
zirbana connect app:api/database:db production
```

Deployment state of the guestbook stays in your home directory. A team shares state through a [store](docs/design/definition.md#05-stores) such as an S3 bucket. The [CLI guide](cli/README.md) covers saved plans, rollback, backups and removal. `zirbana mcp` gives an agent the same operations.

## [04]-[REPOSITORY]

| [INDEX] | [PATH]                                                  | [HOLDS]                                      |
| :-----: | :------------------------------------------------------ | :------------------------------------------- |
|  [01]   | [`examples/guestbook/`](examples/guestbook)             | Example of this page                         |
|  [02]   | [`sdks/typescript/`](sdks/typescript/zirbana/README.md) | TypeScript definitions, jobs and tests       |
|  [03]   | [`sdks/python/`](sdks/python/zirbana/README.md)         | Python definitions, jobs and tests           |
|  [04]   | [`sdks/dotnet/`](sdks/dotnet/Zirbana.Engine/README.md)  | .NET connections and engine client           |
|  [05]   | [`cli/`](cli/README.md)                                 | `zirbana` command                            |
|  [06]   | [`crates/`](crates)                                     | Engine and its libraries                     |
|  [07]   | [`docs/BRIEF.md`](docs/BRIEF.md)                        | Purpose, companies and scope                 |
|  [08]   | [`docs/SHAPE.md`](docs/SHAPE.md)                        | Interface that works and the target          |
|  [09]   | [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md)          | Path from definition to effect, and packages |
|  [10]   | [`docs/design/`](docs/design)                           | Design of each subject                       |
|  [11]   | [`docs/ROADMAP.md`](docs/ROADMAP.md)                    | Unfinished work                              |
