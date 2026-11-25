# [DELIVERY]

Design of delivery and the movement of data as acts of one definition: CI with no workflow a person writes, a release and its undo, preview environments, structure and data migrations, backups with restores tried on a schedule, drift, and cost printed by `plan`. Specs were read at `HEAD` `18801d2` on 2026-11-24: `BRIEF.md`, `SHAPE.md`, and `coverage.md` whole, `ARCHITECTURE.md` sections 04, 08, and 09, `DESIGN.md` sections 06.6, 09 to 13, and 15 with each decision `rg` found for release, rollback, restore, backup, drift, workflow, preview, migration, structure, and snapshot, `queue-model.md` section 05, `STANDARD.md` sections 03, 06, and 08, `one-machine.md`, `phase-07-plan.md`, `image-distribution.md` section 04, and `environment.md` section 05, with `shape-whole.md` of the same round read uncommitted. Trials ran on this Mac's Docker (Colima, Docker Engine 29.5.2, API 1.54, arm64) in containers named `zirbana-trial-delivery-*`, removed after: `postgres:19` (19.0-2.pgdg13+1) with PGDG's pgBackRest 2.60.1, `chrislusf/seaweedfs:4.55`, and `valkey/valkey:9.2.0`. Peer and vendor facts rest on notes under `<scratchpad>/agents/delivery/{ci,migrations,preview-cost}/facts.md`, and section 08 records what a second reading overturned. Drafted rows of section 06 take `[new-N]` for their index.

Citations take these forms:
- `FILE:line` cites a spec at `HEAD`, where `SHAPE`, `DESIGN`, `BRIEF`, `ARCH`, and `STANDARD` are the files of `docs`
- `run` names a trial of this file, its commands in `<scratchpad>/agents/delivery/trial/backup.sh` and its output in `backup.log` beside it
- `ci`, `migrations`, and `preview-cost` with a number name an item of that folder's `facts.md`, which cites its page or source line
- `attack` with a number names a fault of section 08, with the run or source the second reading gave

## [01]-[TOPIC]

A company built from nothing needs every change to reach production by one merge, staging released and healthy before production, a bad release undone with no rebuild, each pull request seen running before it merges, its database structure and data changed with each release in the right order, every store backed up and each backup proven by a restore off the machine it protects, a warning when reality differs from what it declared, and the monthly price of each environment before it pays it. All ten companies of `coverage.md` meet CI, a release with rollback, backups with restores, and structure migrations in a first year, seven meet data migrations, three meet previews, and six track cost. Today the product states a release, a backup, a scheduled plan, and one generated workflow file, and states no rollback, no restore, no preview, no data migration, no proof of a backup, and no cost (`coverage.md` section 04 rows [20] to [23], [30], [36], [48]).

## [02]-[DEFINITION]

### [02.1]-[NO_MONEY]

Three people, one machine, GitHub Free, Doppler's free plan, one Backblaze bucket for state and one for backups. Delivery reads two values of the root of `SHAPE.md` section 03.1, and an app whose framework owns its structure adds one process row:

```typescript
// backend.ts
export default backend('<name>', {
    account: {
        repository: github.repository({ visibility: 'private', merge: 'squash' }),
        zones: [zone],
        secrets: doppler.project('<name>'),
        store: backblaze.b2('<bucket>'),
    },
    apps: [api, web],
    environments: [environment('production', { machines: [one], backup: [backblaze.b2('<bucket>-backup')] })],
});
```

```typescript
// apps/api/app.ts
export const api = app('api', python('./apps/api'), {
    needs: { db: postgres(), jobs: queue() },
    processes: {
        web: { entry: ['api/main.py'], port: 8000 },
        work: { entry: ['api/work.py'] },
        migrate: { entry: ['alembic', 'upgrade', 'head'], once: 'release' },
    },
});
```

- `repository` and `backup` exist today (SHAPE:88, :124), and `backup` becomes a list of at least one target
- `entry` becomes an argument list whose first word is a file of app code or a program the app's image holds, so a framework's command and app code take one field
- `once: 'release'` marks a process that runs to completion once in each release before the new processes start, and an app that states `structure` writes no such row
- CI, the workflow file, the release record, rollback, restore, the tried restore, drift, and cost state no line
- `zirbana rollback production` and `zirbana restore api.db --to '<time>'` are acts, and no definition names either

### [02.2]-[GROWN]

Fifty people, three production machines on a private network, staging released first, a preview per pull request, a second backup vendor, and apply jobs on the company's own machine:

```typescript
account: { ..., network: tailscale.tailnet() },
environments: [
    environment('staging', { machines: [s], daemons: [github.runner()] }),
    environment('production', {
        machines: [a, b, c],
        on: a,
        backup: [backblaze.b2('<bucket>-backup'), cloudflare.r2('<bucket>-backup')],
        place: [place(api.processes.web, a), place(api.processes.web, b)],
    }),
    environment('preview', { machines: [p], each: 'pull-request' }),
],
```

Difference from section 02.1:
- `network` is required once processes sit on two machines (SHAPE:331), and Tailscale's free Personal plan is "only suitable for non-commercial use", so this is Standard at $8 a user a month or the self-hosted form `shape-whole.md` row [new-3] drafts
- `environments` lists staging before production, and a merge releases production only after staging's release is recorded `released`
- `backup` holds a second target, a copy of the first that the scheduled run keeps
- `each: 'pull-request'` makes one copy of the backend's apps in environment `preview` per open pull request, removed at its close
- `github.runner()` is a daemon the engine registers with the repository, and apply and scheduled jobs run on it in place of GitHub's runners
- No app row, app code, or test changes

## [03]-[ENGINE]

From those lines the engine does:
1. `generate` writes one workflow file that holds facts of the account alone (code host, default branch, secret store, the definition's language) and none of an environment or app, and the engine it starts reads the event and acts
2. On a pull request the engine plans every environment with read-only credentials, posts the plan, runs each changed app's tests, and releases the pull request's preview copy
3. On a merge the engine applies environments in the order `environments` lists, each after the one before is `released`, building each changed image once and recording each release in the store
4. A release applies adding structure changes, runs `once: 'release'` processes, replaces processes machine by machine with the first machine watched, and applies the previous release's removing changes
5. Each stateful instance archives continuously and backs up daily to the first `backup` target, under a key that cannot delete
6. A daily scheduled run plans every environment, reports drift on one issue per environment, restores each instance's newest backup on the runner from the bucket alone, copies the first target to the others, and expires old backups
7. Every `plan` prints each environment's monthly cost and the change a plan makes to it

Joins the engine makes from one statement:

| [INDEX] | [JOIN]                                | [STATED_BY]                     | [ENGINE_MAKES]                                                                                   |
| :-----: | :------------------------------------ | :------------------------------ | :----------------------------------------------------------------------------------------------- |
|  [01]   | Workflow file and engine release      | The repository's lockfile       | A file that names no version, stale only when the account or the file's form changes             |
|  [02]   | Runner and the workflow's `runs-on`   | `github.runner()`, or nothing   | Repository variable `ZIRBANA_RUNNER` for apply and scheduled jobs, pull requests always hosted   |
|  [03]   | CI and the secret store               | `secrets` of `account`          | A read credential for plans and a write credential for applies, each one store token or identity |
|  [04]   | CI and the machines                   | `network` of `account`, or none | A federated tailnet identity per job, or SSH at the public address with the machine's key        |
|  [05]   | CI and its build cache                | The code host                   | GitHub's cache service handed to BuildKit, or a cache on the account registry                    |
|  [06]   | Staging and production                | Order of `environments`         | Production released only after staging's release is `released`                                   |
|  [07]   | Release, structure, and tasks         | `structure`, `once`             | Adding changes, tasks, processes, then the previous release's removing changes                   |
|  [08]   | Release and the proxy                 | `ready`, routes                 | Gate on `ready`, switch, watch the first machine's containers and 5xx answers, then the rest     |
|  [09]   | Release record and kept images        | A release                       | `tend` keeping each image a revert can reach, so a revert builds nothing                         |
|  [10]   | Backup target and every stateful tool | `backup`                        | Each member's own tool writing to the first target under a key with no delete, copied onward     |
|  [11]   | Backup and its proof                  | `backup`                        | A daily restore on the runner from the bucket, printed by `plan`, required before an upgrade     |
|  [12]   | Preview copy and its parts            | `each`                          | A copy's instances, its database from `structure`, its records, the environment's certificate    |
|  [13]   | Drift and a person                    | `repository`                    | One issue per environment, opened, updated, and closed by the scheduled run                      |
|  [14]   | Cost and a vendor's price list        | Each machine and target         | Prices from the vendor's API where one answers, else dated data of the vendor's module           |

## [04]-[MEMBERS]

Each program a self-hosted form runs and each vendor a hosted form reaches, read on 2026-11-24:

| [INDEX] | [PROGRAM_OR_VENDOR]   | [NEWEST]                  | [LICENSE]    | [MEASURED_HERE]                                                                   |
| :-----: | :-------------------- | :------------------------ | :----------- | :-------------------------------------------------------------------------------- |
|  [01]   | pgBackRest            | 2.60.1, 2026-11-16        | MIT          | Backup peak 26 MB resident, verify 17 MB, restore 18 MB (run)                     |
|  [02]   | PostgreSQL            | 19.0, 2026-11-19          | PostgreSQL   | Idle container 59 MiB, restored throwaway 67 MiB (run)                            |
|  [03]   | Valkey                | 9.2.0                     | BSD-3-Clause | Idle 6.4 MiB with 20,001 keys, `--rdb` snapshot 278 kB (run)                      |
|  [04]   | SeaweedFS             | 4.55                      | Apache-2.0   | `weed server` 368 to 547 MiB resident, `filer.backup` 109 MB (run)                |
|  [05]   | pgschema              | 2.0.0 prerelease          | Apache-2.0   | Not run: refuses 19 at `main` (`phase-07-plan.md` 04.14)                          |
|  [06]   | Greenmask             | v0.2.27, 2026-11-12       | Apache-2.0   | Not run                                                                           |
|  [07]   | PostgreSQL Anonymizer | 3.3.2, 2026-10-28         | PostgreSQL   | No package for any major in PGDG's trixie lists                                   |
|  [08]   | OpenTofu              | 1.13.10, 2026-11-23       | MPL-2.0      | Not run: `plan -detailed-exitcode` exits 2 on a change                            |
|  [09]   | GitHub Actions        | Runner v2.338.2           | Service      | Runner tarball 140 MB, 450 MB unpacked, 50 MB resident at its configure prompt    |
|  [10]   | Backblaze B2          | $6.95 per TB-month        | Service      | First 10 GB free, egress free to 3 times what is stored                           |
|  [11]   | Cloudflare R2         | $0.015 per GB-month       | Service      | First 10 GB, 1 million class A and 10 million class B operations free             |
|  [12]   | Doppler               | Developer plan            | Service      | Free for 3 users, OIDC identities on Team ($21 per user) alone                    |
|  [13]   | Tailscale             | Personal, Standard        | Service      | Personal free for 6 users and "only suitable for non-commercial use", Standard $8 |
|  [14]   | Hetzner Cloud         | CPX22 €16.99, CPX12 €9.99 | Service      | Every CAX and CX plan reads "currently unavailable", prices by API need a token   |

Facts of those runs:
- 40 MB database backed up to SeaweedFS in 6.4 s as an 8.8 MB set, `verify` took 0.7 s, and `info --output=json` names each set's label, start and stop, size, LSN range, and WAL range with `status.code` 0 (run)
- Point-in-time restore into a fresh throwaway container took 1.2 s and opened in 2 s, holding the 100 rows written after the backup and before the target, and none of the delete after it (run)
- Second repository, `repo2` at another bucket, took a full backup beside `repo1`, and `check` archived WAL to both (run)
- `valkey-cli --rdb` from another container as the default user wrote a snapshot over the network, and a throwaway instance started on it answered the same `DBSIZE` and `XLEN` (run)
- `weed filer.backup -initialSnapshot` with an `[sink.s3]` copied a 1 MiB object into another bucket byte for byte and logged each checkpoint it passed (run)
- `CREATE DATABASE … TEMPLATE` of a 189 MB database took 1.5 s with `WAL_LOG` and with `FILE_COPY`, and 4.3 s with `file_copy_method = clone` on ext4 (run)
- `pg_amcheck --all --heapallindexed` on a restored instance exits 1 with `amcheck is not installed` for each database, and `--install-missing` with `--checkunique` exits 0 (`attack` 5)
- Users of decisions [279] and [280] get `NOPERM` for `replconf` and `sync`, which sit in `@admin` and `@dangerous`, and a user `-@all +replconf +sync +ping` takes `--rdb` and reads no key (`attack` 7)
- `pg_restore --clean` over a live database kept a table made after the dump, since it drops only the objects it restores (`attack` 11)

## [05]-[QUESTIONS]

### [05.1]-[CI]

The form: one generated workflow file per code host, holding facts of the account alone and no release of this product, and an engine command, `zirbana ci`, that reads the host's event and does the rest. Facts that select it:
- GitHub runs a workflow only from a file in the repository, except a ruleset's required workflow, which an organization or enterprise alone sets and which runs on `pull_request`, `pull_request_target`, and `merge_group` and never on `push` or `schedule`, so no file-free route applies on merge or runs a drift schedule (`ci` 1.7)
- Reusable workflows called from another repository need a 7-line caller, but `secrets: inherit` crosses no organization, the workflow lockfile pins no reusable workflow so its caller names a full SHA, and that SHA changes with each release of the callee, so the caller goes stale at every release (`ci` 1.4 to 1.6)
- File that runs the engine from the repository's own lockfile goes stale only when the account's code host, default branch, secret store, or the definition's language changes, or when the product changes the file's form, which `generate` and decision [77]'s stale check catch
- GitLab alone runs a pipeline with no file in the repository, through a project's CI configuration path naming a file in another project or at a URL, on every tier (`ci` 6.3)

The file on GitHub, for a TypeScript definition, every line written by `generate`:

```yaml
# .github/workflows/zirbana.yml, generated by `zirbana generate`, never edited
on:
  pull_request:
    types: [opened, synchronize, reopened, closed]
  merge_group:
  push:
    branches: [main]
  schedule:
    - cron: '<minute> 4 * * *'
permissions: { contents: read, id-token: write, issues: write, pull-requests: write }
concurrency:
  group: "zirbana-${{ github.event_name == 'schedule' && 'schedule' || github.ref }}"
  queue: max
jobs:
  zirbana:
    runs-on: "${{ github.event_name != 'pull_request' && vars.ZIRBANA_RUNNER || 'ubuntu-latest' }}"
    steps:
      - uses: actions/checkout@v7
      - uses: actions/setup-node@v7
        with: { node-version-file: package.json }
      - uses: actions/github-script@v9
        with: { script: "for (const k of ['ACTIONS_RUNTIME_TOKEN', 'ACTIONS_RESULTS_URL']) core.exportVariable(k, process.env[k])" }
      - run: npm ci && npx zirbana ci
        env:
          ZIRBANA_STORE_READ: '${{ secrets.ZIRBANA_STORE_READ }}'
          ZIRBANA_STORE_WRITE: "${{ github.event_name != 'pull_request' && secrets.ZIRBANA_STORE_WRITE || '' }}"
```

- `<minute>` is the repository's id modulo 60, since GitHub delays runs at the top of an hour, and `main` is its default branch, both read when `generate` runs
- Python's file takes `astral-sh/setup-uv@v10` and `uv run zirbana ci`, and C#'s `actions/setup-dotnet@v6` and `dotnet backend.cs ci`, each major read on 2026-11-24 (checkout v7.0.1, setup-node v7.1.0, github-script v9.0.0, setup-uv v10.4.0, setup-dotnet v6.1.0)
- `actions.lock` beside it is GitHub's workflow lockfile, generally available since 2026-10-28, written by `gh actions-lock` and pinning each action's commit; it pins no reusable workflow (`ci` 1.2 to 1.4)
- `github-script` hands BuildKit the cache service's token, which no `run` step receives (`ci` 4.1, Docker's `gha` backend page)
- `queue: max` keeps up to 100 pending runs of a group in order where `cancel-in-progress` is unset (GitHub changelog 2026-05-07), so a merge waiting behind an apply is never cancelled, and the schedule takes a group of its own (`attack` 3)
- `runs-on` reads `vars` (GitHub's context table), and the engine sets `ZIRBANA_RUNNER` to `ubuntu-24.04-arm` where every machine is arm64 and to a `github.runner()` daemon's label where one is declared; a pull request's job always takes a hosted runner, so a branch's code never runs on a machine that applies production (`attack` 9)
- `merge_group` gives a merge queue its checks (`attack` 13)

What `zirbana ci` does per event:

| [INDEX] | [EVENT]                       | [DOES]                                                                                                           |
| :-----: | :---------------------------- | :--------------------------------------------------------------------------------------------------------------- |
|  [01]   | Pull request opened or pushed | Refuses a stale file, plans each environment, posts one plan comment, tests changed apps, releases its copy      |
|  [02]   | Merge group                   | Plans and tests as row [01], with no preview                                                                     |
|  [03]   | Pull request closed           | Removes its preview copy                                                                                         |
|  [04]   | Push to the default branch    | Applies each environment but previews in the order `environments` lists, each after the one before is `released` |
|  [05]   | Schedule                      | Plans every environment, updates each drift issue, tries each restore, copies and expires backups                |
|  [06]   | Pull request from a fork      | Posts that a fork's change is planned after a maintainer pushes it, since a fork's job holds no secret           |

Credentials of a job:
- Bootstrap unit makes two configs in the secret store: a read config holding each vendor's read-only credential (Hetzner Read token, Cloudflare tokens with read scopes, B2 keys with read capabilities) and a write config holding the rest, and writes one store token for each as a repository secret
- Every vendor credential is read from the store by name, as on a laptop, and a plan reads the read config alone
- GitHub Free gives private repositories no environment secrets and no deployment branch policies, so any branch's workflow can read `ZIRBANA_STORE_WRITE`; GitHub Pro or Team makes it an environment secret limited to the default branch, and Doppler's Team plan replaces both tokens with OIDC identities trusting the repository's immutable subject, `repo:<owner>@<id>/<repo>@<id>:ref:refs/heads/main` for write, exchanged at `POST /v3/auth/oidc` (`ci` 1.6, 3; GitHub's environments page)
- Hetzner, Cloudflare, and Fly take no OIDC token, B2 takes one in early access alone, and Hetzner mints no token by API, so its read and write tokens are two a person makes at the start (`ci` 3)
- Tailscale takes a federated identity the bootstrap unit makes (`tailscale_federated_identity`), exchanged by the engine, which runs `tailscaled` on the kernel's TUN under `sudo` as `tailscale/github-action` v4.4.0 does (`src/main.ts:751-771`), so trial [07]'s userspace mode serves no hosted runner
- A job on a `github.runner()` daemon reaches machines through its own machine's tailnet membership and takes no tailnet identity

Builds and their cache:
- `ubuntu-latest` moved to 26.04 on 2026-11-19 and ships Docker 29.4.2 and Buildx 0.39.0 with `/run/docker.sock` open to group `docker`, where 24.04 ships 28.0.4, so open row [151] closes on `ubuntu-latest` with no install step (`ci` 4.4)
- `Control.Solve` exports its cache to GitHub's cache service (`type=gha`, version 2), 10 GB per repository with no charge on GitHub Free, evicted least recently used (`ci` 2.5, 4.1)
- GHCR deletes no version by itself (`image-distribution.md` section 04 row [07]), so a registry cache there grows until a person removes it, where the cache service evicts
- Laptops and machines keep their own daemon's cache, so no registry cache serves GitHub, amending decision [358], and Forgejo and GitLab, which hold no cache service, take `type=registry,mode=max` on the account's registry

Tests, the CI half that is not delivery:
- Source values take `test`, an argument list beside `build`, whose default is the base's own convention: the package's `test` script for `node`, `cargo test -p <crate>` for `rust`, `dotnet test` over each test project that references the app for `dotnet`, and none for `python`
- `zirbana ci` runs it in a container of the app's build stage on the runner's Docker, with the host's network and the session socket mounted, so fixtures start as on a laptop and no toolchain sits on the runner
- Apps whose paths no change touched run no test, by the rebuild hash of DESIGN 09.2

What the company with no money pays:
- GitHub Free includes $12 of minutes a month: 2,000 minutes on Linux x64 at $0.006 or 2,400 on arm64 at $0.005, and a public repository pays nothing (`ci` 2.1, 2.2)
- Three people opening 200 pull requests a month with 3 pushes each, planned and tested in about 5 minutes a push, and 200 merges applied in about 6, use about 4,200 minutes: $21 on arm64, $9 past the allowance; arithmetic from those assumptions, not a measurement
- `github.runner()` takes the 1,200 minutes of applies and schedules off that bill at no fee, since the self-hosted fee announced for 2026-03-01 was postponed with no new date (`ci` 2.4), leaving $3 past the allowance
- Runner daemons cost 450 MB of disk and 50 MB resident at the configure prompt, a registered runner's idle memory unmeasured (`ci` 5.4), and are refused for a public repository, since GitHub states a pull request can compromise one persistently (`ci` 5.3)

Other code hosts, which the form keeps open:
- `account.repository` names the code host by its module, and that module writes its own file: `.forgejo/workflows/zirbana.yml` for Forgejo v17.0.2, whose Actions ignore `permissions` and take OIDC through `enable-openid-connect: true` (`ci` 6.1), and `.gitlab-ci.yml` for GitLab 19.6.1 with `id_tokens:` (`ci` 6.2)
- `zirbana ci` reads each host's own event variables, so the engine's logic stays one

How peers give CI (`ci` 7):

| [INDEX] | [PEER]          | [CONSUMER_WRITES]                                       | [BUILD_RUNS]                        | [CREDENTIALS]                            |
| :-----: | :-------------- | :------------------------------------------------------ | :---------------------------------- | :--------------------------------------- |
|  [01]   | Kamal v2.12.0   | Workflow by hand, no official action                    | Where `kamal deploy` runs           | SSH key and registry password as secrets |
|  [02]   | SST             | `console.autodeploy` in `sst.config.ts`                 | AWS CodeBuild in the user's account | IAM role of the Console's stack          |
|  [03]   | Encore          | Nothing: a push deploys                                 | Encore's CI                         | Role with an external id                 |
|  [04]   | Railway         | Nothing: its GitHub app deploys on push                 | Railway                             | Its GitHub app                           |
|  [05]   | Render          | Nothing, previews in `render.yaml` on Pro               | Render                              | Its GitHub app or a deploy hook          |
|  [06]   | Fly.io          | Workflow by hand running `flyctl deploy`                | Fly's remote builder                | `FLY_API_TOKEN`                          |
|  [07]   | Dagger v0.21.12 | Nothing with Cloud Checks, unreleased; else an action   | Dagger's engines or the runner      | Its GitHub app                           |
|  [08]   | Depot           | Workflow YAML moved into `.depot` by `depot ci migrate` | Depot's compute                     | Its GitHub app                           |

- Every peer with no file runs CI on its own service through a GitHub app, which a company with no vendor platform has no form of, and every self-hosted peer leaves a workflow to the person

### [05.2]-[RELEASE_AND_UNDO]

Releases are records the store holds, one per environment per apply that changes a process:
- Fields: id, environment, revision and snapshot tree, document hash, each process's image digest or daemon image id, config hash, and placement, each database share's structure fingerprint before and after (a hash and the object list of `pg_dump --schema-only`), each hazard kind applied, each `once` process's exit status, and the outcome
- Records sit at `releases/<environment>/<id>.json` of the store's bucket form beside the history of applies (ARCH 02.3), encrypted to the root key as every record is
- Outcomes are `released`, `failed` (stopped before or during a switch, old release kept), and `reverted` (a watch failed and the switched machine went back)

Order of one release, extending DESIGN 09.3 and decision [61]:
1. Build each changed image
2. Apply structure changes that add, for each request that states `structure`
3. Run each `once: 'release'` process of the new image with the new release's variables, one copy, on the environment's `on` machine, and stop the release where one exits non-zero
4. Replace each process machine by machine in name order through DESIGN 09.3's sequence, and watch the first machine
5. Apply the removing changes the previous release's folder held, so the release before this one still finds what it read
6. Write the record

- Deferring a removal by one release keeps the previous release always reachable by a revert, which is expand and contract with the contract one release late (`attack` 4)
- Removing changes that `allow` does not name are left in place and printed, never failing a plan, so a revert's folder leaves an added column the older code ignores

Health that stops a release:
- `ready` failing at the gate of step 4, as today (decision [47])
- During the watch of the first machine, a new container that exits, restarts, or fails `ready`, or a 5xx share of that machine's proxy for its routes above the old release's share in the 60 s before the switch
- The watch is 60 s on the first machine and none on the rest, with no field, until a company needs another
- Failed watches switch the first machine back to the old containers, which stay stopped and unremoved until the record is written, and mark the release `reverted`
- Under `'cluster'` the engine reads the same signals through a rolling update of one surge and none unavailable, and applies the previous template on a failure, since `minReadySeconds` watches readiness alone (`attack` 15)

Undo is a revert merge that builds nothing:
- `zirbana rollback <environment> [--to <release>]` opens a pull request reverting every commit since the target release, the previous `released` record where `--to` is absent, and its merge releases through the order above
- Rebuild hashes of the reverted tree equal the target release's image labels (DESIGN 09.2), so no image builds, and `tend` on each machine keeps each image the last 5 `released` records name, in place of the newest 2 per app of `phase-07-plan.md` 04.10 [03]
- Plans of the revert refuse it, naming each object, where the live structure lacks an object the target release's fingerprint held, which catches a framework's `once` migration that dropped a column as well as the product's own; `restore` is what undoes that
- A revert merge keeps decision [07]'s "no hand deploy" and adds no state the drift run must know

Against DESIGN 09.3: its five steps, stop-first rule, and structure order stand; it states no record, no tasks, no watch, no order across machines or environments, and no undo, and decision [527]'s spread gives a release the machines to order.

### [05.3]-[PREVIEWS]

Previews are an environment with `each: 'pull-request'`, the word `shape-whole.md` row [new-11] drafts:
- One environment holds every copy: a machine stays in one environment (decision [31]), and each copy is a project `<backend>.preview-<number>` on that environment's machines with its own Docker network and state unit
- Copies hold every app of the backend, or those the environment's `apps` names, with that environment's `set` rows and the secrets of its config in the store, never production's
- Each route of a copy takes one label, `pr-<number>-<subdomain>` or `pr-<number>` at the apex, with its own record, under one wildcard certificate `*.<zone>` per environment issued by DNS challenge through the zone's vendor, since Let's Encrypt issues 50 certificates per registered domain a week and 200 pull requests a month at two routes pass it (`attack` 10)
- Copies are made at a pull request's first push, released at each, and removed at its close or merge; `tend` removes one after `expiring('3d', { renew: 'activity' })` with no push and no request, `shape-whole.md`'s lifetime, which `lifetime` of the environment replaces
- Under `'cluster'` a copy is a namespace

What a copy owns and what it shares, under the rule of `queue-model.md` section 05:

| [INDEX] | [MEMBER]   | [COPY_GETS]                                      | [WHY]                                                                    |
| :-----: | :--------- | :----------------------------------------------- | :----------------------------------------------------------------------- |
|  [01]   | PostgreSQL | An instance of its own                           | Two databases on one instance share disk and WAL, bounded by no setting  |
|  [02]   | Valkey     | An instance of its own per request kind          | No per-user memory bound exists                                          |
|  [03]   | SeaweedFS  | A bucket on the environment's one instance       | An instance costs 368 MiB or more, and `s3.bucket.quota` bounds a bucket |
|  [04]   | Traefik    | Routes on the environment's instance per machine | Decision [529]                                                           |
|  [05]   | Processes  | Their own containers                             | Docker's memory limits                                                   |

- `queue-model.md:198` row [05] gives two databases on one instance no bound but an instance per app, so a copy takes a 59 MiB PostgreSQL of its own, and ten copies cost about 0.6 GB (`attack` 1)
- Row [03] rests on the quota holding, which the trial of section 05.8 row [02] settles, and a copy is refused where it fails
- Disk is shared by every copy on a machine whatever the form, so the plan refuses a new copy where the machine's free disk is below the copies' quotas and each instance's volume

How a copy's database is seeded:
- Default: each request's `structure` applied to the copy's fresh database as decision [337] applies it under `up` and a fixture
- Apps whose framework owns the structure run their `once: 'release'` process in the copy, then each `once: 'seed'` process, which runs once in any database the engine has just created, in every environment, and reads its environment's settings to choose what it writes
- Production rows, masked, are refused until a masking value exists: PostgreSQL Anonymizer has no package in PGDG's trixie lists, and Greenmask v0.2.27 masks a `pg_dump` stream outside the server from a file of its own, which section 05.8 row [01] settles
- A branch of a hosted PostgreSQL is the hosted form of row [01] and waits on decision [450]

Cost to the company with no money: one machine row, since previews never share production's machine, at CPX22's €16.99 a month while Hetzner sells no CAX or CX plan, or CPX12's €9.99 with 2 GB. A copy of section 02.1's backend costs its process containers, a 59 MiB PostgreSQL, and a 6.4 MiB Valkey, beside the environment's one SeaweedFS.

### [05.4]-[MIGRATIONS]

The form: each database share has one owner of its structure. A `postgres` request that states `structure` is the product's, diffed by pgschema as DESIGN 06.6 states. One that states none is its app's framework's, whose own command runs as a `once: 'release'` process. Neither owner reaches into the other, and the release order of section 05.2 orders both.

Who runs what, when:

| [INDEX] | [OWNER]         | [RUNS]                                                             | [AS_ROLE]                                    | [WHEN]                                     |
| :-----: | :-------------- | :----------------------------------------------------------------- | :------------------------------------------- | :----------------------------------------- |
|  [01]   | Product         | pgschema `plan` and `apply` in a container of the instance's image | Migrator `<spelling>_owner` (decision [328]) | Adding at step 2, removing a release later |
|  [02]   | App's framework | Its own command in a container of the new image                    | Share's one role, which owns its schema      | Step 3, before any process is replaced     |
|  [03]   | Data migration  | `once: 'release'` sends batches to a queue a worker reads          | App's role                                   | Sent at step 3, worked after the switch    |

- Decision [328]'s privileges hold the split: with `structure` the runtime role holds data privileges alone, so a framework's migration inside the app fails, and with none the one role owns the schema the framework changes
- One copy runs per release, on the environment's `on` machine, under the unit's lock of the store, so two applies never race; Alembic, Drizzle, and Django take no lock of their own, where Prisma, EF Core 9 and later, Rails, Atlas, Flyway, golang-migrate, and sqlx do (`migrations` 1)
- Failed `once` processes stop the release before step 4 and the old release keeps serving, as Heroku's release phase, Fly's `release_command`, and Render's and Railway's pre-deploy commands do; a revert runs the target's `once` processes again, and those reverse nothing, as Heroku and `kamal rollback` reverse nothing (`migrations` 2)
- Kubernetes init containers run in every replica and retry until success, and EF Core's documentation states no replica migrates from its entrypoint, so under `'cluster'` a `once` process is one Job (`migrations` 2)
- `once` processes run with the new release's variables and no port, their logs kept with the release record, and a timeout of 1 hour, Heroku's

Tools of the framework side, newest, each run as its own command:

| [INDEX] | [TOOL]      | [NEWEST]                            | [LOCK]                                  | [HISTORY]                      |
| :-----: | :---------- | :---------------------------------- | :-------------------------------------- | :----------------------------- |
|  [01]   | Prisma      | 7.10.1, 8.0.0-rc.35                 | `pg_advisory_lock(72707369)`, 10 s      | `_prisma_migrations`           |
|  [02]   | Drizzle Kit | 0.31.11, 1.0.0-rc.6                 | None, one transaction                   | `drizzle.__drizzle_migrations` |
|  [03]   | Alembic     | 1.20.1                              | None                                    | `alembic_version`              |
|  [04]   | EF Core     | 11.0.0, a bundle needing no SDK     | `LOCK TABLE __EFMigrationsHistory`      | `__EFMigrationsHistory`        |
|  [05]   | Atlas       | v1.4.0, Apache-2.0 community binary | Advisory, `--lock-timeout`              | `atlas_schema_revisions`       |
|  [06]   | Rails       | 8.1.4.1                             | `pg_try_advisory_lock`, refuses to wait | `schema_migrations`            |
|  [07]   | Django      | 6.1.3                               | None                                    | `django_migrations`            |

Forms refused, each by a run or a source:
- pgroll v0.16.3 for changes with no lock: `init` accepted 19.0 and a NOT NULL column with an `up` expression took 1.87 s on 100,000 rows, but its backfill fails on a table keyed `GENERATED ALWAYS AS IDENTITY` (`column "id" can only be updated to DEFAULT`, xataio/pgroll#1035 open), a second `start` is refused while one is active, and a declarative diff during its migration planned `DROP COLUMN "_pgroll_new_email"` and `DROP SCHEMA "pgroll" CASCADE` (`migrations` 4a, 4c)
- Atlas in place of pgschema: `schema apply` ran on 19.0 in 0.45 s, and its free tier leaves views, functions, triggers, and extensions out of a diff, which its Pro tier at $9 a seat holds (`migrations` 1.5, 4b)
- Reshape v0.11.2 is maintained again since June 2026 and is the view-based form pgroll is

Data migrations and backfills as background work:
- Backfills are a `once: 'release'` process that sends one message per key range with `send(queue, range, { key: '<backfill>:<range>' })` into a queue this release's document adds, so no worker of the old release reads it, and a worker of the new release handles each range in its own transaction (`attack` 8)
- Keyed sends make a release run again send nothing twice, a crash returns a range to the queue, retry and the dead place come from the worker's promises, and `concurrency` bounds the load, which `maintenance_tasks` v2.17.0's cursor, at-least-once iteration, and throttle give one Rails app (`migrations` 3.2)
- `plan` prints each queue's waiting, leased, finished within retention, and dead counts from `pgmq.metrics` and its archive, so a backfill's progress is finished against sent
- Structure changes that need the backfill done, a `NOT NULL` on the filled column, are a later release's, and where rows still hold `NULL` pgschema's apply fails at step 2 and the old release keeps serving

### [05.5]-[BACKUPS]

What is backed up, with no row, for every instance that keeps data:

| [INDEX] | [INSTANCE]           | [TOOL]                                                                   | [POINT_IN_TIME]          | [RESTORE]                                          |
| :-----: | :------------------- | :----------------------------------------------------------------------- | :----------------------- | :------------------------------------------------- |
|  [01]   | PostgreSQL           | pgBackRest: continuous WAL archive, daily full, `verify`, encrypted      | Any instant of retention | `pgbackrest restore --type=time` into a new folder |
|  [02]   | Valkey of `kv()`     | `valkey-cli --rdb` daily as a backup user that reads no key              | Each snapshot            | A new instance started on the snapshot             |
|  [03]   | Valkey of `stream()` | As row [02]                                                              | Each snapshot            | As row [02]                                        |
|  [04]   | Valkey of `cache()`  | None: a cache holds nothing to keep                                      | None                     | Starts empty                                       |
|  [05]   | SeaweedFS            | `weed filer.backup`, resident, into the first target with deletes passed | Target's object versions | Copy back from the target                          |
|  [06]   | Store of state       | Vendor's own versions of the bucket                                      | Each version             | A version read back                                |

- pgBackRest encrypts each repository with `repo1-cipher-type=aes-256-cbc` and a passphrase the store keeps beside the root key (`attack` 6)
- Machines write the first target with a key that holds no delete capability, so a compromised machine cannot remove a backup, and the scheduled run runs `pgbackrest expire` with the store's delete key, `repo1-retention-full=7` keeping 7 days of points in time
- Further targets are copies of the first that the scheduled run makes, at most a day behind, since `archive-push` fails while any one repository fails (`src/command/archive/push/file.c:330-333` at `release/2.60.1`), which would fill production's `pg_wal` during a second vendor's outage (`attack` 6)
- `valkey-cli --rdb` reads no file of the server and reaches it by network, so one form serves an instance on a machine and in a cluster, as a user `-@all +replconf +sync +ping`, amending `phase-07-plan.md` 04.15 [05]'s copy of `appendonlydir` (`attack` 7)
- `weed filer.backup` never exits (`weed/command/filer_backup.go:114-121` at 4.55), so it runs as a second process of the SeaweedFS instance at 109 MB, with `-doDeleteFiles` so a delete reaches a target that keeps versions, `-s3.flattenVersions` for a bucket under `versions: true`, and `-initialSnapshot` on its first start alone (`attack` 12)
- R2 keeps no object versions, so an R2 target of SeaweedFS holds the newest state alone and the plan says so

Restore is an act with a point in time:
- `zirbana restore <app>.<key> --to <time>` restores one database: the instance's backup restored to that time into a throwaway instance, that database copied by `pg_dump -Fc` and `pg_restore` into a new database on the live instance, the app's processes stopped while `ALTER DATABASE … RENAME` swaps the two, and the old database kept under `<name>_before_<time>` until a person drops it, since pgBackRest restores no database alone (`queue-model.md` section 05 row [06]) and `pg_restore --clean` leaves objects made after the dump (`attack` 11)
- `zirbana restore <instance> --to <time>` restores a whole instance in place: stop, `pgbackrest restore --delta --type=time --target-action=promote`, start
- `--to` takes a time, `latest`, or a release id, whose record holds its start
- Each restore writes a record beside the releases and is refused where the time is outside retention, naming the oldest instant held
- Hosted forms restore through their vendor's own point-in-time call

A restore tried each day:
- Scheduled runs restore each instance's newest set on the runner, reading the bucket with the store's read credential alone, which is the path a lost machine leaves (`phase-07-plan.md` 04.15 [06]: a backup on the machine it protects protects nothing)
- The throwaway instance replays to the end of the archive, so the WAL chain is tried, and the run checks that every share's database exists and that `pg_amcheck --install-missing --all --heapallindexed --checkunique` exits 0, then writes a record (`attack` 5)
- A set larger than the hosted runner's free disk runs on a `github.runner()` daemon where one is declared, and is refused by name otherwise, the plan printing it as untried
- Major upgrades are refused without a tried restore since the last full backup, amending decision [59]'s refusal without a `backup` target

What `plan` prints per stateful instance:

```text
backup  api.db@main  full 20261125-014803F 2026-11-25 01:48 8.8 MB  wal to 00000001000000000000000C  b2 · r2 copy 2026-11-25 04:17
        tried 2026-11-25 04:21 on the runner, replay to end of archive, amcheck clean
```

- A last full or a tried restore older than 26 hours is a warning of every `plan` and of the scheduled run's issue
- A warm standby in a second region is `pgbackrest restore --type=standby` from the same repository, which `growth.md`'s region form owns

### [05.6]-[DRIFT]

Scheduled runs plan every environment daily and apply nothing:
- Merges are the one path that changes reality (BRIEF section 08 row [07]), so a hand fix made in an incident stays until a person merges
- Drift reaches a person as one issue per environment, `Drift in <environment>`, opened at the first drifted run, its body replaced at each, and closed by the first clean run, with `issues: write` of the job's own token
- Pull request plans print drift apart from what the change makes
- Scheduled workflows stop after 60 days with no activity in a public repository (`preview-cost` 4.9)

What each driver reads as drift and what the issue shows:

| [INDEX] | [WHERE]           | [READ_BY]                                                     | [SHOWN]                                                       |
| :-----: | :---------------- | :------------------------------------------------------------ | :------------------------------------------------------------ |
|  [01]   | Machine           | Labelled Docker objects, marked files and units (DESIGN:1129) | Object, its recorded config hash, and the live one            |
|  [02]   | Vendor account    | `tofu plan -refresh-only -json`, exit 2 on a change           | Resource address and each attribute's recorded and live value |
|  [03]   | Store's structure | pgschema's plan of an unchanged folder against the database   | SQL that would return it, with its hazard kinds               |
|  [04]   | Backup            | `pgbackrest info`, the restore record, the copy's age         | Ages past section 05.5's limits                               |

- Columns added by hand are removals the next merge leaves in place and prints, so the issue names each before a merge meets it

### [05.7]-[COST]

`plan` prints each environment's monthly cost and each change's difference, before apply:
- Machines, IPv4 addresses, and volumes at Hetzner from `GET /v1/server_types` and `GET /v1/pricing`, which need the project token the plan already holds
- Buckets, the secret store, the private network, CI minutes, and DNS from dated price data in each vendor's module, a release of this product updating it as it updates known plan names (open row [51])
- Stored sizes from what the engine already reads: a SeaweedFS bucket's size from `s3.bucket.list`, a backup set's from `pgbackrest info`, and a vendor bucket's from a listing in the scheduled run
- Free tiers subtracted and named (B2's first 10 GB, R2's 10 GB, Doppler's 3 users, GitHub's $12 of minutes)
- No field states a budget, and a plan states its cost whether or not a person reads it

```text
production  €16.99/mo  machine one cpx22 hel1 €16.99 · backup b2 3.1 GB $0.00 (10 GB free) · doppler $0 (3 of 3 users)
preview     +€16.99/mo  machine p cpx22 hel1, new
```

- Infracost v0.10.50 prices AWS, Azure, and Google alone and needs a key for its price API, OpenCost v1.121.4 allocates a Kubernetes cluster's cost, and FOCUS v1.4 is the newest billing export format, so no peer prices Hetzner or B2

### [05.8]-[OPEN]

| [INDEX] | [QUESTION]                                                | [CLOSED_BY]                                                                                                           |
| :-----: | :-------------------------------------------------------- | :-------------------------------------------------------------------------------------------------------------------- |
|  [01]   | Masked production rows in a preview                       | Greenmask on a 19.0 restore, its transformers written from a `mask` value, restored into a copy                       |
|  [02]   | Whether `s3.bucket.quota` bounds a copy's bucket          | One write past a quota on SeaweedFS 4.55 with `s3.bucket.quota.enforce`                                               |
|  [03]   | Whether pgBackRest backs up with a key that cannot delete | A stanza, a full backup, and `archive-push` on B2 with a key lacking `deleteFiles`                                    |
|  [04]   | 5xx share as the watch's signal                           | Traefik's `traefik_service_requests_total` by code read during trial [22]                                             |
|  [05]   | Tailscale for a company with no money                     | Owner's choice: Standard at $24 a month for three, or no `network` and SSH at public addresses                        |
|  [06]   | Who may read the write credential on GitHub Free          | Owner's choice: any branch at $0, GitHub Pro or Team at a price this file did not read, or Doppler Team at $21 a user |

### [05.9]-[COMPANIES]

Each company of `coverage.md` section 01 against these forms, with no second file and no code moved:

| [INDEX] | [COMPANY]          | [SERVED_BY]                                                                                                          | [NOT_SERVED]                                                |
| :-----: | :----------------- | :------------------------------------------------------------------------------------------------------------------- | :---------------------------------------------------------- |
|  [01]   | Marketplace        | Staging before production, the first machine's watch in place of Argo's canary                                       | Canary analysis over a stated metric and a share of traffic |
|  [02]   | Tenant SaaS        | Previews by `each`, staging and a second region as environments (Linear)                                             | None found                                                  |
|  [03]   | AI product         | Re-embedding as a backfill on a queue with its progress printed                                                      | None found                                                  |
|  [04]   | Ledger             | Revert with no rebuild (Mercury), daily tried restore, no production rows in previews, backups no machine can delete | Warm standby in a region (Brex), which `growth.md` owns     |
|  [05]   | Device fleet       | CI, release, backups of PostgreSQL and object storage                                                                | Over-the-air updates of devices, outside the product        |
|  [06]   | Media pipeline     | Object storage copied by `filer.backup` and onward to a second vendor                                                | None found                                                  |
|  [07]   | Analytics product  | CI, release, PostgreSQL backups                                                                                      | ClickHouse's backup, which waits on its member              |
|  [08]   | Mobile backend     | CI, release, backups                                                                                                 | SQLite per user, which has no member                        |
|  [09]   | Shop               | Previews by `each`, `once: 'release'` for Medusa's migration                                                         | None found                                                  |
|  [10]   | Developer platform | Previews, staged release across machines and environments with a checked revert (Neon)                               | A watch held against a stated objective                     |

## [06]-[DRAFTED_ROWS]

Rows in the form of `DESIGN.md` section 16, for the directing session:

> | [new-1] | The workflow file holds facts of the account alone and names no release of this product: it runs `zirbana ci` from the repository's own lockfile on a pull request, a merge group, a push to the default branch, and a daily schedule at the repository id's minute, under `queue: max` with the schedule in a group of its own, and `generate` writes it with GitHub's `actions.lock` beside it; amends decisions [24] and [77] | A ruleset's required workflow runs on no push or schedule, a reusable workflow's caller names a SHA that each release changes, and a waiting run is cancelled without `queue: max` (section 05.1) |

> | [new-2] | `zirbana ci` reads the code host's event and plans, tests, and comments on a pull request, applies each environment in the order `environments` lists after the one before is `released`, removes a preview at a close, and on the schedule reports drift, tries each restore, copies and expires backups; a fork's pull request is answered with no plan | One entry serves every caller (DESIGN 13), staging gates production with no plan GitHub sells a private repository, and a fork's job holds no secret |

> | [new-3] | A CI job reads the secret store through one of two credentials, a read credential for plans and a write credential for applies, each a store token the bootstrap unit writes as a repository secret or an OIDC identity where the store's plan holds one; every vendor credential is read from the store, and the tailnet is joined by a federated identity with `tailscaled` on the kernel's TUN; amends DESIGN 13's bootstrap lines and replaces trial [07] | Hetzner, Cloudflare, and Fly take no OIDC token, Doppler's identities need its Team plan, and `tailscale/github-action` v4.4.0 runs the kernel's TUN under `sudo` (section 05.1) |

> | [new-4] | `runs-on` reads repository variable `ZIRBANA_RUNNER` for every event but a pull request, which the engine sets to `ubuntu-24.04-arm` where every machine is arm64 and to a `github.runner()` daemon's label where an environment declares one; a pull request always runs hosted, and a runner daemon is refused for a public repository | `runs-on` takes `vars`, arm64 minutes cost $0.005 against $0.006, and a branch's code on a machine that applies production reaches its Docker socket |

> | [new-5] | A build in CI exports its cache to the code host's cache service where one exists, `type=gha` version 2 under GitHub, and to the account registry with `mode=max` elsewhere, a laptop and a machine keeping their own daemon's cache; amends decision [358] | GitHub Free holds 10 GB of cache per repository, evicted least recently used, where GHCR deletes nothing by itself (section 05.1) |

> | [new-6] | A release is a record of the store per environment per apply that changes a process: revision, tree, document hash, each process's image, config hash, and placement, each share's structure fingerprint before and after, applied hazards, each `once` process's status, and an outcome of `released`, `failed`, or `reverted` | A revert's refusal, a restore to a release, and `tend`'s kept images read what a release ran (section 05.2) |

> | [new-7] | A release applies adding structure changes, runs each `once: 'release'` process of the new image once on the environment's `on` machine, replaces processes machine by machine in name order with the first machine watched 60 s, then applies the previous release's removing changes; a failed watch switches that machine back and records `reverted`, and a removal `allow` does not name is left in place and printed; amends decisions [42] and [61] | Heroku, Fly, Render, and Railway run a release task once before the switch, and a removal one release late keeps the previous release reachable (sections 05.2, 05.4) |

> | [new-8] | `entry` of a process row is an argument list whose first word is a file of app code or a program of the app's image, and `once: 'release'` or `once: 'seed'` makes a process run to completion with no port, `replicas`, or `keep`, as one Job under `'cluster'`; a seed runs once in each database the engine has just created | A framework's migration, a seed, and a backfill's sends are one-off runs of the app's image, and one field serves app code and a program (section 05.4) |

> | [new-9] | `zirbana rollback <environment> [--to <release>]` opens a pull request reverting the commits since the target release, whose merge builds nothing since its rebuild hashes match kept images; its plan is refused where the live structure lacks an object the target's fingerprint held; `tend` keeps each image the last 5 `released` records name, amending `phase-07-plan.md` 04.10 [03] | Decision [07] keeps every change a merge, and Kamal and Heroku reverse no migration (section 05.2) |

> | [new-10] | `each: 'pull-request'` makes one copy of the backend's apps per open pull request, project `<backend>.preview-<number>`, on that environment's machines: its own PostgreSQL and Valkey instances, a bucket with a quota on the environment's SeaweedFS, labels `pr-<number>[-<subdomain>]` under one wildcard certificate by DNS challenge, and that environment's settings and secrets; it is made at the first push, released at each, and removed at close or by `tend` after `expiring('3d', { renew: 'activity' })` | A machine is in one environment (decision [31]), two databases on one instance share disk and WAL with no bound, and Let's Encrypt issues 50 certificates per domain a week (section 05.3) |

> | [new-11] | A preview copy's database is its request's `structure` applied fresh as decision [337] states, and an app with no `structure` runs its `once: 'release'` then its `once: 'seed'` processes there; production rows reach no copy until a masking value exists | No masking tool runs inside a 19 server from PGDG (section 05.3) |

> | [new-12] | `backup` of an environment is a list of at least one target: every stateful instance's own tool writes the first, encrypted, under a key that cannot delete (pgBackRest's archive and daily full, `valkey-cli --rdb` as a user `-@all +replconf +sync +ping`, a resident `weed filer.backup` with `-doDeleteFiles`), and the scheduled run copies it to each other target and expires; amends decisions [62] and [178], `SHAPE.md` section 03.2 row [08], and `phase-07-plan.md` 04.15 [05] | `archive-push` fails while any repository fails, decision [279]'s users get `NOPERM` for `sync`, and `filer.backup` never exits (section 05.5) |

> | [new-13] | `zirbana restore <app>.<key> --to <time>` restores one database into a new database through a throwaway instance and swaps it by `ALTER DATABASE … RENAME`, keeping the old one until a person drops it, `zirbana restore <instance> --to <time>` restores an instance in place by `--delta`, `--to` takes a time, `latest`, or a release, and each writes a record | pgBackRest restores no database alone, and `pg_restore --clean` leaves objects made after the dump (section 05.5) |

> | [new-14] | The scheduled run restores each instance's newest set on the runner from the bucket alone, replays to the end of the archive, runs `pg_amcheck --install-missing --all --heapallindexed --checkunique`, and records the result; `plan` prints each instance's last full and last tried restore, warning past 26 hours; a major upgrade is refused without a tried restore since the last full, amending decision [59] | A backup is known good only by a restore off the machine it protects, and the restore ran in 2 s at 67 MiB (sections 04, 05.5) |

> | [new-15] | The scheduled run applies nothing and keeps one issue per environment, opened at drift, replaced at each run, closed when clean, showing each drifted machine object, vendor attribute, structure statement, and backup age; amends decision [07] | A merge is the one path that changes reality, and OpenTofu's `-refresh-only -detailed-exitcode` exits 2 on a change (section 05.6) |

> | [new-16] | `plan` prints each environment's monthly cost and each change's difference, from Hetzner's `server_types` and `pricing` with the plan's own token and from dated prices in each other vendor's module, free tiers subtracted and named | Six of ten companies track cost, and no peer prices Hetzner or B2 (section 05.7) |

> | [new-17] | A source value takes `test`, an argument list whose default is its base's convention, run by `zirbana ci` in a container of the app's build stage with the host's network and the session socket, for each app whose paths a change touched | CI is tests as well as delivery for ten of ten companies, and DESIGN 09.1 keeps every toolchain off the runner |

Each line of `SHAPE.md` that changes:
- 03.2 table row [08]: `backup` takes "Store values, at least one", and a new row names `each` with `'pull-request'` and no default
- 03.3: `entry` of a process row is an argument list and a process takes `once`, rule [04]'s "`entry` is a file of app code" widening to "a file of app code or a program of its image", and a source value takes `test` beside `build`
- 04: rows for `zirbana ci`, `zirbana rollback <environment>`, and `zirbana restore <name> --to <time>`, and row [05] `generate` writes the workflow file and its lockfile
- 08: the delivery diagram adds the preview copy and the merge group on a pull request, the release in environment order on a merge, and the restore and issue of the schedule
- 09:863-865: the file holds facts of the account alone and runs `zirbana ci`, and `actions.lock` is GitHub's lockfile, written by `gh actions-lock`

Each line of `BRIEF.md` and `DESIGN.md` that changes:
- BRIEF decision [24] gains "and reports drift on a schedule, holding facts of the account alone", and BRIEF section 08 gains rows "Undo a release: one command, a revert merge with no rebuild" and "Restore a database to a time: one command"
- DESIGN 06.6 row [08] takes encryption, the key with no delete, and the daily tried restore, DESIGN 09.3 takes the order of [new-7], DESIGN 11's lifetime table gains a row for a preview copy, expiring, made by a pull request, and DESIGN 13 steps 1 to 3 take [new-2] and [new-15]

Landed code that changes, read at `HEAD`:
- `crates/document/src/environment.rs:56`: `backup: Option<Bucket>` becomes a list of at least one bucket, and `Environment` gains `each`
- `crates/document/src/app.rs:186-197`: `Process.entry` becomes an argument list, `Process` gains `once`, refused beside `port`, `replicas`, or `keep`, and each source value gains `test`
- `crates/types/src/refusal.rs`: a `Field` variant for each new field a refusal names
- Golden documents under `tests/fixtures` for each new field and for `entry` as a list, written before the decoders

## [07]-[PHASE]

Phase [08] of `STANDARD.md` section 06, "Delivery", takes this topic whole, and three pieces move into phase [07]'s plan, whose slices no code holds yet:
- Phase [07] S15 takes `backup` as a list, encryption, the key with no delete, the backup user of Valkey, and the resident `filer.backup`, since S15 writes those tools first
- Phase [07] S13 writes the release record of [new-6] and the deferred removal of [new-7], since S13 is the first apply that releases
- Phase [07] S8 reads `entry` as a list, since S8 writes the generated Dockerfile's entry

Slices of phase [08] in the order they can be built:

| [INDEX] | [SLICE]                  | [GIVES]                                                                     | [WAITS_ON]                             | [TRIAL]                                                                     |
| :-----: | :----------------------- | :-------------------------------------------------------------------------- | :------------------------------------- | :-------------------------------------------------------------------------- |
|  [01]   | S1 `zirbana ci`          | Event reading per host, plan comment, stale check, environments in order    | Phase [07] S5                          | None                                                                        |
|  [02]   | S2 Workflow and lockfile | The GitHub file of section 05.1 and `actions.lock` by `generate`            | S1                                     | One run of each event on a throwaway repository                             |
|  [03]   | S3 Credentials of a job  | Read and write credentials, the tailnet identity, `ZIRBANA_RUNNER`          | Phase [07] S2 and S4, S1               | Replaces trial [07]: a hosted job joins the tailnet by a federated identity |
|  [04]   | S4 Cache                 | `type=gha` from `Control.Solve`, a registry cache elsewhere                 | Phase [07] S9, S2                      | Trial [25] on `ubuntu-latest`                                               |
|  [05]   | S5 Release order         | `once` processes, the first machine's watch, `reverted`                     | Phase [07] S13 and S14                 | Trial [22] with the 5xx share read                                          |
|  [06]   | S6 Revert                | `zirbana rollback`, its refusal, `tend`'s kept images                       | S5, S2                                 | A revert merge released with no build                                       |
|  [07]   | S7 Tests                 | `test` of a source, run in a build stage container with the session socket  | Phase [06] fixtures, phase [07] S8, S1 | A fixture reached from a build stage container on a hosted runner           |
|  [08]   | S8 Restore               | Both restore acts and their record                                          | Phase [07] S15                         | A share restored to a time and swapped by rename                            |
|  [09]   | S9 Scheduled run         | Drift issue, tried restores, onward copies, `expire`, `plan`'s backup lines | S1, S8                                 | One tried restore from a B2 bucket on a hosted runner                       |
|  [10]   | S10 Cost                 | Prices per vendor in `plan`                                                 | Phase [07] S4                          | None                                                                        |
|  [11]   | S11 Previews             | `each`, copies, their instances, the wildcard certificate, removal          | S1, S5, phase [07] S11 and S12         | Ten copies on one 4 GB stand-in, memory read, and the bucket quota          |
|  [12]   | S12 Runner daemon        | `github.runner()` registered and kept                                       | S3, phase [07] S6                      | A registered runner's idle memory                                           |
|  [13]   | S13 Other code hosts     | Forgejo's and GitLab's files and events                                     | S1, S2, phase [10]                     | One run of each on a throwaway project                                      |

- S1, S8, and S10 run beside each other once their phase [07] slices land, S2 to S4 follow S1, and S5 to S7 follow their phase [07] slices
- S11 waits on S5, since a copy is released by the same order

## [08]-[SECOND_ROUND]

One Opus reader took the draft and the owner's purpose with none of its reasons, assumed it naive, and tried claims on this Mac in three containers, each removed. Each fault and what this file did with it:

| [INDEX] | [FAULT]                                                                                                                                                               | [EVIDENCE]                                                                | [LANDED]                                                                      |
| :-----: | :-------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :------------------------------------------------------------------------ | :---------------------------------------------------------------------------- |
|  [01]   | Preview copies on one PostgreSQL break the sharing rule                                                                                                               | `queue-model.md:198` row [05]                                             | An instance per copy, seeded from `structure`                                 |
|  [02]   | Staging released with production gates nothing                                                                                                                        | DESIGN:1121, GitHub's environments page for private repositories          | Environments released in list order, each after `released`                    |
|  [03]   | One concurrency group lets the schedule cancel a waiting apply                                                                                                        | GitHub's concurrency docs, changelog 2026-05-07                           | `queue: max`, the schedule in its own group                                   |
|  [04]   | A removal in the same release blocks its own rollback; a hand rollback breaks decision [07]                                                                           | DESIGN:1131, :1238                                                        | Removals one release late, rollback as a revert merge, structure fingerprints |
|  [05]   | Restore test on the machine it protects, and `pg_amcheck` exits 1                                                                                                     | `phase-07-plan.md` 04.15 [06]; run of `pg_amcheck --all --heapallindexed` | Daily restore on the runner from the bucket, `--install-missing`              |
|  [06]   | Backups unencrypted, deletable, and two targets fill `pg_wal`                                                                                                         | `archive/push/file.c:330-333` at 2.60.1                                   | Cipher, a key with no delete, onward copies by the schedule                   |
|  [07]   | `valkey-cli --rdb` refused under the product's ACL users                                                                                                              | Run: `NOPERM … 'sync'`                                                    | A backup user `-@all +replconf +sync +ping`                                   |
|  [08]   | Backfill sent while old workers read the queue                                                                                                                        | Release order step 3 against step 4                                       | Sent into a queue the release adds                                            |
|  [09]   | Pull request jobs hold apply credentials and can reach the runner's machine                                                                                           | Vendor read tokens exist; Docker socket of the runner                     | Read and write credentials, pull requests always hosted                       |
|  [10]   | Certificates per copy pass Let's Encrypt's weekly limit                                                                                                               | 50 per registered domain a week                                           | One wildcard certificate per environment by DNS challenge                     |
|  [11]   | `pg_restore --clean` is no restore to a time                                                                                                                          | Run: a table made after the dump stayed                                   | Restore into a new database and swap by rename                                |
|  [12]   | `filer.backup` never exits and passes no delete by default                                                                                                            | `filer_backup.go:63, :69, :71, :114-121` at 4.55                          | Resident, `-doDeleteFiles`, `-s3.flattenVersions`                             |
|  [13]   | The file holds facts of the account, lacks `merge_group`, and names GHCR                                                                                              | The draft's own file                                                      | Facts of the account stated, `merge_group` added, `packages` dropped          |
|  [14]   | `command` beside `entry` is a second form, and `once: 'preview'` names an environment kind                                                                            | BRIEF decision [70]                                                       | `entry` as a list alone, `once: 'seed'`, `network` in 02.2                    |
|  [15]   | Weekly against daily fulls, a missing 5xx baseline, a cluster watch on readiness alone, minutes without reruns, CAX plans unsold, three companies' previews misplaced | `coverage.md:170`, Hetzner's pages                                        | Each corrected in its section                                                 |

Refused: none of the fifteen; fault [01]'s replacement of a template copy by a template data folder is taken in part, since applying `structure` to a fresh database needs no template.

## [09]-[UNVERIFIED]

- Unverified: Hetzner's volume, snapshot, and backup prices, settled by `GET /v1/pricing` with a token
- Unverified: which filesystems turn `file_copy_method = clone` into a reflink copy; ext4 ran it as a copy at 4.3 s against 1.5 s, and an XFS or btrfs volume settles it
- Unverified: whether `ubuntu-latest` runs Docker's containerd image store and whether `Control.Solve` exports `type=gha` there, settled by one job on a throwaway repository
- Unverified: a registered runner's idle memory, settled by one JIT runner on a throwaway repository
- Unverified: free disk of a hosted runner, which bounds the tried restore, settled by `df` in one job
- Unverified: Prisma, Drizzle, Alembic, and Flyway against a 19.0 server, settled by each one's migrate command against `postgres:19`
- Unverified: whether `ubuntu-24.04-arm` has a 26.04 image with Docker 29, settled by the runner images' readme for arm64
- Unverified: whether `queue: max` sits in GitHub's workflow syntax reference beside the changelog, settled by that page
- Unverified: Railway's copy of a volume into a pull request environment, which its docs omit and staff replies alone describe
- Unverified: Fly's, Render's, and Railway's rollback of a release task, settled by each one's rollback page
