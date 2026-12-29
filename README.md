# [ZIRBANA]

Zirbana (زیربنا, infrastructure) runs a backend from one definition in TypeScript, Python, C# or Rust. Apps name the services they need. Each environment chooses where to run them. `zirbana up` starts the apps and services in Docker on your computer. `zirbana apply production` deploys them to your Linux machines.

- Each app runs with its real services on a laptop, without a Zirbana account
- Node, Python, .NET and Rust apps read their connections through generated typed code
- Plans show proposed changes, interruptions, available prices and gaps in coverage
- With shared state, use a [run ID](docs/SHAPE.md#051-deployments) to follow or resume a deployment from another computer
- [Controllers](docs/design/releases.md#041-controllers) deploy and start [scheduled work](docs/SHAPE.md#052-workloads) while clients are offline
- Databases keep their data after their declaration is gone, until you ask to delete it
- Each capability is a [Rust library](docs/ARCHITECTURE.md) of its own, for DNS, backups, job queues or `systemd` units

## [01]-[START]

Download the private bundle with GitHub CLI on Linux x64, Linux arm64 or an Apple silicon Mac. Choose a [Release workflow run](https://github.com/bsamiee/zirbana/actions/workflows/release.yml) and take the version from its `install-<version>` artifact. Manual runs on branches build packages without publishing them. Use one run for the engine and SDKs because different builds can share a version.

```sh
run='<run-id>'
version='<version>'
bundle="$HOME/.local/share/zirbana/$run"
gh run download "$run" --repo bsamiee/zirbana --name "install-$version" --dir "$bundle"
export ZIRBANA_ENGINE_ASSETS="$bundle/engines"
```

Put the command on your path. For a Python definition, install the [wheel](sdks/python/zirbana/README.md) from `wheels/engine-<platform>/` instead, which includes it.

```sh
platform=$(uname -sm | sed 's/Linux /linux-/; s/Darwin /darwin-/; s/x86_64/x64/; s/aarch64/arm64/')
install -m 755 "$bundle/engines/zirbana-$platform" "$bundle/zirbana"
export PATH="$bundle:$PATH"
```

Definitions run with the tools of their language, which the command starts.

| [INDEX] | [DEFINITION] | [NEEDS]                     | [FROM_THE_BUNDLE]                                                  |
| :-----: | :----------- | :-------------------------- | :----------------------------------------------------------------- |
|  [01]   | `backend.ts` | Node 26 or later            | `export ZIRBANA_EVALUATOR="$bundle/typescript/dist/evaluation.js"` |
|  [02]   | `backend.py` | Python 3.15 or later        | Wheel named above                                                  |
|  [03]   | `backend.cs` | .NET SDK 10 or later        | `export RestoreAdditionalProjectSources="$bundle/nuget"`           |
|  [04]   | `backend.rs` | [rustup](https://rustup.rs) | `export ZIRBANA_DEFINITION_CRATE="$bundle/rust"`                   |

Apps that import an SDK need its packages in the [build context](docs/design/builds.md#01-sources). Use the bundle's [npm tarballs](sdks/typescript/zirbana/README.md), [Python wheels](sdks/python/zirbana/README.md) or [NuGet packages](sdks/dotnet/Zirbana.Engine/README.md). Include the Linux packages for your deployment machines.

### [01.1]-[EXISTING_APP]

Start in the folder of one HTTP app with a lockfile and a start command. Have the server listen on `0.0.0.0` at the port in `PORT`. Replace the port, machine address and public name with yours. For local work alone, omit `--host` and `--domain`.

```sh
zirbana init --port 8080 --host 203.0.113.7 --domain shop.example.com
zirbana up
```

[`init`](docs/design/development.md#031-initialization) writes `backend.py`, `backend.cs` or `backend.rs` when all selected apps are in that language, and `backend.ts` otherwise. Set `--language` to match your installation. To select a particular app, pass its folder or manifest path to `--app`. Run project commands in the definition's folder or a child folder. The engine can [install Docker](docs/design/development.md#06-docker).

To deploy, stop `up` with Ctrl+C. Point the DNS name at the machine and open port 80 for HTTP. The generated machine is named `server` and defaults to the SSH login `root`. Supply its private key and review the plan before applying.

```sh
export ZIRBANA_MACHINE_SERVER_KEY="$(cat ~/.ssh/id_ed25519)"
zirbana plan production
zirbana apply production
```

Open your hostname over HTTP. To serve HTTPS, add [ACME](docs/design/routes.md) to the generated ingress and open port 443.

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
import { queries } from './zirbana/queries.ts';
import { getDb } from './zirbana/resources.ts';

await using sql = postgres(getDb().poolUrl);
const entries = await queries.db.search(sql, 'guestbook');
```

[Interface](docs/SHAPE.md) extends the guestbook with a queue, a worker and a database for tests.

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

`zirbana up` prints the URL of the app in this checkout, as in `app:api/process:web ready at http://web.api.guestbook-1ea034288973.localhost:21877`. Use yours to add an entry from a second terminal and search for it.

```sh
url=http://web.api.guestbook-1ea034288973.localhost:21877
curl --data-binary 'Hello from the guestbook' "$url"
curl "$url/?q=guestbook"
```

Press Ctrl+C to stop. After the last [session](docs/design/development.md#02-what_stays) ends, Zirbana removes temporary containers and keeps the database for the next run.

`zirbana up` also writes `api/zirbana/resources.ts` and `api/zirbana/queries.ts`, the files `server.ts` imports. After a change to a table or a query, write it again and check the types without starting the app. Run these commands in the same shell, in `examples/guestbook`.

```sh
pnpm --dir api install --frozen-lockfile --ignore-workspace
zirbana generate
pnpm exec tsc
```

Tests can start [a database of their own](docs/SHAPE.md#04-tests) with the same tables, settings and extensions.

## [04]-[DEPLOY]

Put the address of your Linux machine in place of `203.0.113.7`. The engine signs in as `root` with the private key you export, one without a passphrase, and installs Docker if it is missing. For another login, add `user` beside `host`. It needs `sudo` without a password.

`apply production` plans again from the current definition. To deploy the [changes you reviewed](docs/design/releases.md#01-plans), save the plan and apply that file. If the inputs or proposed work no longer match, review a new plan.

```sh
export ZIRBANA_MACHINE_WEB_KEY="$(cat ~/.ssh/id_ed25519)"
zirbana plan production --out release.json
zirbana apply --plan release.json
zirbana logs app:api/process:web production --tail 20
zirbana connect app:api/database:db production
```

`connect` opens `psql` in the database. The app answers on port 8080 of the machine itself, which the network cannot reach. Open a tunnel and ask it from your laptop, or declare a domain and an [ingress](docs/design/routes.md) to publish it.

```sh
ssh -f -N -L 8081:127.0.0.1:8080 root@203.0.113.7
curl http://127.0.0.1:8081/
```

By default, deployment records stay in `~/.zirbana/store` on your computer. [Move state](cli/README.md#047-teammate_needs_access) to a shared store before another developer, a CI job or a controller deploys. Use the [CLI](cli/README.md) or [MCP](crates/infrastructure/mcp/README.md) to operate the deployment.

Routes, queue relays, controllers and scheduled backups need the engine on the machine too. [Remote installation](cli/README.md#016-installation) uses the matching Linux build from `ZIRBANA_ENGINE_ASSETS`. A static Linux musl engine can send itself to machines with the same processor.

### [04.1]-[DATABASE_RECOVERY]

Guestbook entries live on `web`. To recover them after machine loss, import `backups` from `zirbana` and `aws` from `zirbana/aws`. Replace the guestbook definition's final export with the policy and export below. Use an existing bucket separate from deployment state and supply [AWS credentials](docs/design/providers.md#01-accounts).

```ts
const archives = backups(aws.s3('guestbook-archives'), { schedule: { every: '6h', keep: '7d' } });
export default backend('guestbook', api, environment('production', web, archives));
```

Apply the change to install the timer. Create a copy now and list the available archives. [Pruning](docs/design/backup-and-movement.md#031-expiry) needs separate deletion credentials.

```sh
zirbana apply production
zirbana backup create production
zirbana backup list production
```

After losing this SSH machine, follow [manual recovery](docs/design/machines.md#072-manual_recovery) to replace it. Keep writers stopped. Copy the desired archive ID, including any version, from the list. Preview the [restore](docs/design/backup-and-movement.md#05-recovery) with the instance and database names from that entry.

```sh
zirbana backup restore production main-app-api-db --database api_db --archive '<archive-id>' --out restore.json
```

`zirbana apply --plan restore.json` replaces the database with that copy. Later writes can be lost. If interrupted, resume the same restore before reopening access.

## [05]-[REPOSITORY]

Rust applications can use each library as a Git dependency. In the package guides, replace `<revision>` with the commit of your installation bundle. Get it with `gh run view "$run" --repo bsamiee/zirbana --json headSha --jq .headSha`. Use nightly Rust.

| [INDEX] | [PATH]                                                                        | [HOLDS]                                      |
| :-----: | :---------------------------------------------------------------------------- | :------------------------------------------- |
|  [01]   | [`examples/guestbook/`](examples/guestbook)                                   | Example of this page                         |
|  [02]   | [`sdks/typescript/`](sdks/typescript/zirbana/README.md)                       | TypeScript definitions, jobs and tests       |
|  [03]   | [`sdks/python/`](sdks/python/zirbana/README.md)                               | Python definitions, jobs and tests           |
|  [04]   | [`sdks/dotnet/Zirbana.Definition/`](sdks/dotnet/Zirbana.Definition/README.md) | C# definitions                               |
|  [05]   | [`sdks/dotnet/Zirbana/`](sdks/dotnet/Zirbana/README.md)                       | Connections and sent jobs of .NET apps       |
|  [06]   | [`sdks/dotnet/Zirbana.Engine/`](sdks/dotnet/Zirbana.Engine/README.md)         | .NET workers, operations and tests           |
|  [07]   | [`cli/`](cli/README.md)                                                       | `zirbana` command                            |
|  [08]   | [`crates/definition/declarations/`](crates/definition/declarations/README.md) | Rust definitions                             |
|  [09]   | [`crates/`](crates)                                                           | Engine and its libraries                     |
|  [10]   | [`docs/BRIEF.md`](docs/BRIEF.md)                                              | Purpose, companies and scope                 |
|  [11]   | [`docs/SHAPE.md`](docs/SHAPE.md)                                              | Definitions, app access and tests            |
|  [12]   | [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md)                                | Path from definition to effect, and packages |
|  [13]   | [`docs/design/`](docs/design)                                                 | Behavior of each subject                     |
|  [14]   | [`docs/ROADMAP.md`](docs/ROADMAP.md)                                          | Unfinished work                              |
