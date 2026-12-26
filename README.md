# [ZIRBANA]

Zirbana (زیربنا, infrastructure) runs a company's backend from one file. A team writes in TypeScript or Python which apps it has, what each app needs, such as a PostgreSQL database, and which Linux machines run them. `zirbana up` starts all of it in Docker on a laptop, and `zirbana apply production` deploys the same definition over SSH.

- Each app runs with its real services on a laptop, without a Zirbana account
- Node, Python, .NET and Rust apps read their connections through generated typed code
- Plans show what a change does to running apps, data and cost before you apply it
- You can [follow a deployment or resume an interrupted run](cli/README.md#041-apply_stopped) by its run ID
- Databases keep their data after their declaration is gone, until you ask to delete it
- Each capability is a [Rust library](docs/ARCHITECTURE.md) of its own, for DNS, backups, job queues or `systemd` units

## [01]-[START]

Use the installation bundle from a [Release workflow run](https://github.com/bsamiee/zirbana/actions/workflows/release.yml). A manual run on a branch builds it without publishing packages. Choose the run ID and the version in its `install-<version>` artifact name. With GitHub CLI and Node 26 or later on Linux x64, Linux arm64 or an Apple silicon Mac, run

```sh
run='<run-id>'
version='<version>'
bundle="$HOME/.local/share/zirbana/$run"
gh run download "$run" --repo bsamiee/zirbana --name "install-$version" --dir "$bundle"
platform=$(node -p 'process.platform + "-" + process.arch')
install -m 755 "$bundle/engines/zirbana-$platform" "$bundle/zirbana"
export PATH="$bundle:$PATH"
export ZIRBANA_EVALUATOR="$bundle/typescript/dist/evaluation.js"
export ZIRBANA_ENGINE_ASSETS="$bundle/engines"
```

Use the bundle's TypeScript SDK for `backend.ts` or the [Python wheel](sdks/python/zirbana/README.md) for `backend.py`. Start in an existing app with a lockfile and a start command, such as an npm project with `scripts.start`.

```sh
zirbana init --port 8080 --host 203.0.113.7 --domain shop.example.com
zirbana up
```

Replace the port, machine address and public name with yours. For local work alone, omit `--host` and `--domain`. [`init`](cli/README.md#016-installation) writes the definition in the current folder. Run project commands there or in a child folder. The engine uses Docker and can [install it](docs/design/development.md#06-docker).

To deploy, stop `up` with Ctrl+C. Point the DNS name at the machine and open port 80 for HTTP. Give the engine the private key for its SSH login, by default `root`, then run

```sh
export ZIRBANA_MACHINE_SERVER_KEY="$(cat ~/.ssh/id_ed25519)"
zirbana plan production
zirbana apply production
```

Open `http://shop.example.com` at your own hostname. To serve HTTPS, add [ACME](docs/design/routes.md) to the generated ingress.

## [02]-[DEFINITION]

This [`backend.ts`](examples/guestbook/backend.ts) declares a guestbook, a Node app with a PostgreSQL database. Production is one machine.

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

const web = machine('web', ssh({ host: '203.0.113.7' }));

export default backend('guestbook', api, environment('production', web));
```

Files in `api/sql` state the tables the database should have, and the engine brings each database to that schema. Each file in `api/queries` holds one query. The engine checks it against the schema and generates a typed function. [`server.ts`](examples/guestbook/api/server.ts) calls [`search.sql`](examples/guestbook/api/queries/search.sql) through its own Postgres.js client.

```ts
import postgres from 'postgres';
import { getDb, queries } from './zirbana/resources.ts';

const sql = postgres(getDb().poolUrl);
const entries = await queries.db.search(sql, 'guestbook');
```

[Shape](docs/SHAPE.md) explains the rest of the interface, and which choices a deployment does not support.

## [03]-[RUN]

To build the guestbook example from this repository, install [Nix](https://nixos.org/download/) with flakes enabled, on Linux or an Apple silicon Mac.

Start at the repository root. The first command opens a shell with Rust, Node and pnpm, and the others run in that shell.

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

`zirbana up` also writes `api/zirbana/resources.ts`, the file `server.ts` imports. After a change to a table or a query, write it again and check the types without starting the app. Run these commands in the same shell, in `examples/guestbook`.

```sh
pnpm --dir api install --frozen-lockfile --ignore-workspace
zirbana generate
pnpm exec tsc
```

Tests can start [a database of their own](docs/SHAPE.md#04-tests) with the same tables, settings and extensions.

## [04]-[DEPLOY]

Put the address of your Linux machine in place of `203.0.113.7`. The engine signs in as `root` with the private key you export, one without a passphrase, and installs Docker if it is missing. For another login, add `user` beside `host`. It needs `sudo` without a password. Read the plan before you apply it.

```sh
export ZIRBANA_MACHINE_WEB_KEY="$(cat ~/.ssh/id_ed25519)"
zirbana plan production
zirbana apply production
zirbana logs app:api/process:web production --tail 20
zirbana connect app:api/database:db production
```

`connect` opens `psql` in the database. The app answers on port 8080 of the machine itself, which the network cannot reach. Open a tunnel and ask it from your laptop, or declare a domain and an [ingress](docs/design/routes.md) to publish it.

```sh
ssh -f -N -L 8081:127.0.0.1:8080 root@203.0.113.7
curl http://127.0.0.1:8081/
```

`~/.zirbana` on your computer records what is deployed, and another computer cannot continue without that record. Move it to a [store](docs/design/definition.md) such as an S3 bucket before a second person or a CI job deploys. The [CLI guide](cli/README.md) covers this move, interrupted runs, saved plans, rollback, backups and removal. `zirbana mcp` gives an agent the same operations.

Queues, streams, scheduled backups, expiring containers and daemons with a readiness probe need the engine on the machine too. The installation bundle supplies both Linux builds through `ZIRBANA_ENGINE_ASSETS`. A static Linux engine can also send itself to machines with the same processor.

## [05]-[REPOSITORY]

Rust applications can use each library as a Git dependency. In the package guides, replace `<revision>` with the commit of your installation bundle. Get it with `gh run view "$run" --repo bsamiee/zirbana --json headSha --jq .headSha`. Use nightly Rust.

| [INDEX] | [PATH]                                                  | [HOLDS]                                      |
| :-----: | :------------------------------------------------------ | :------------------------------------------- |
|  [01]   | [`examples/guestbook/`](examples/guestbook)             | Example of this page                         |
|  [02]   | [`sdks/typescript/`](sdks/typescript/zirbana/README.md) | TypeScript definitions, jobs and tests       |
|  [03]   | [`sdks/python/`](sdks/python/zirbana/README.md)         | Python definitions, jobs and tests           |
|  [04]   | [`sdks/dotnet/`](sdks/dotnet/Zirbana.Engine/README.md)  | .NET connections, jobs and tests             |
|  [05]   | [`cli/`](cli/README.md)                                 | `zirbana` command                            |
|  [06]   | [`crates/`](crates)                                     | Engine and its libraries                     |
|  [07]   | [`docs/BRIEF.md`](docs/BRIEF.md)                        | Purpose, companies and scope                 |
|  [08]   | [`docs/SHAPE.md`](docs/SHAPE.md)                        | Definitions, app access and tests            |
|  [09]   | [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md)          | Path from definition to effect, and packages |
|  [10]   | [`docs/design/`](docs/design)                           | Behavior of each subject                     |
|  [11]   | [`docs/ROADMAP.md`](docs/ROADMAP.md)                    | Unfinished work                              |
