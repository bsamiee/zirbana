# [DELIVERY]

Design of delivery and the movement of data as acts of one definition, second revision: a release as an immutable manifest applied by a durable operation, its rollback, release tasks, backups kept as generations no machine can destroy, restores with their recovery boundary, previews, drift, and cost. It lands or refuses each fault of `behind/second-round-delivery.md` (codex, `overturn`) and each fault of `behind/second-round-shape-whole.md` that falls in delivery, read at `BASE` `1dd4670` on 2026-11-25 with `shape-whole.md`, `phase-07-plan.md`, `behind/product.md` F10, and open row [193]. The first revision's measured facts stand where section 04 keeps them, its trials having run on this Mac's Docker (Colima, Engine 29.5.2, arm64) in containers named `zirbana-trial-delivery-*`. This revision's trial ran pgBackRest 2.60.1 against SeaweedFS 4.55 in containers named `zirbana-trial-design-delivery-2-*`, removed after, with its script and log under `<scratchpad>/agents/design-delivery-2/trial/`. Vendor pages were read on 2026-11-25. Drafted rows of section 06 take `[new-N]` and replace every row of the first revision.

Citations take these forms:
- `FILE:line` cites a spec at `BASE`, where `SHAPE`, `DESIGN`, `BRIEF`, `ARCH`, and `STANDARD` are the files of `docs`
- `run` names this revision's trial, `run-1` the first revision's
- `codex` and `whole` with a number name a fault of `behind/second-round-delivery.md` and of `behind/second-round-shape-whole.md`

## [01]-[TOPIC]

A company built from nothing needs every change to reach production by one merge, staging released and healthy before production with the same images, a bad release undone in one act with nothing rebuilt and no other environment touched, an interrupted release finished or undone by the next run, each pull request seen running before it merges, database structure and data changed in an order the running release survives, every store backed up into generations no machine holding production can destroy, each generation proven by a restore off the machine it protects, a restore to a time that names what it cannot bring back, a warning when reality differs from the definition, and the monthly price of each environment before it pays it. All ten companies of `coverage.md` meet CI, a release with rollback, backups with restores, and structure migrations in a first year, seven meet data migrations, three meet previews, and six track cost.

## [02]-[DEFINITION]

### [02.1]-[NO_MONEY]

Tally of `shape-whole.md` section 02.1, three people, one machine `machine('one', <vendor>.server({ size: '<plan>', region: '<region>' }))`, R2 for state and uploads. Delivery adds one line to its `backend.ts`, and no line to an app:

```typescript
export default backend('tally', {
    network: tailscale.tailnet(),
    forms: [cloudflare.r2(), resend.mail()],
    backup: backblaze.b2(),
    apps: [web, api],
    environments: [environment('production', { zone, machines: [one], routes })],
});
```

- `backup` names the vendor of every environment's backup target, the bucket `<backend>-<environment>-backup` derived in the location its machines' region maps to (section 05.5)
- A backend whose state vendor holds versioned buckets under a default object lock states no `backup`, and R2 holds neither, so Tally states one
- R2 stays the state vendor and B2 takes backups alone, since a trial of 2026-11-25 had R2 hold a conditional write and B2 answer 501 to each (`<scratchpad>/reports/trial-04-bucket-lock.md`)
- An app whose framework owns its structure states one process row, `migrate: { entry: ['alembic', 'upgrade', 'head'], once: 'release' }`, and Tally's `api` states `structure` and none
- CI, the workflow file, the manifests, operations, rollback, the tried restore, drift, and cost state no line

### [02.2]-[GROWN]

Fifty people, the environments of `shape-whole.md` section 02.2: staging on its own machine and runner, production on a cluster of three, previews per pull request. Delivery reads these rows and adds none:

```typescript
export const staging = environment('staging', { zone, routes, label: 'staging', machines: [stage], daemons: [github.runner()] });
export const production = environment('production', {
    zone, routes,
    machines: ['one', 'two', 'three'].map(box),
    scheduling: 'cluster',
    place: [place(api.processes.web, { replicas: 3 }), place(api.processes.work, { replicas: 2 })],
});
export const preview = environment('preview', { zone, routes, machines: [previews], each: 'pull-request' });
// backend.ts: environments: [staging, production, preview], backup: backblaze.b2()
```

Difference from section 02.1:
- `environments` lists staging before production, so production applies the artifacts staging released for that revision, and an `each` environment takes no place in that order
- `label: 'staging'` prefixes staging's names, as `shape-whole.md` [new-6] requires for two environments sharing `routes`
- `github.runner()` makes staging's release jobs run on its own machine, and every maintenance job and production's release jobs run hosted
- `each: 'pull-request'` makes a copy of the backend per open pull request
- `place` takes `replicas` (`shape-whole.md` [new-4]), so the grown example meets decision [527] and `SHAPE.md:330` (codex 10)
- No app row, app code, or test changes, and `backup` stays one value for every environment

## [03]-[ENGINE]

### [03.1]-[RECORDS]

Four records hold delivery, each in the store's bucket form beside the history of applies (ARCH 02.3), encrypted to the root key:

| [INDEX] | [RECORD]  | [KEY]                                | [WRITTEN]                              | [CHANGED_BY]                                 |
| :-----: | :-------- | :----------------------------------- | :------------------------------------- | :------------------------------------------- |
|  [01]   | Artifacts | `artifacts/<tree>.json`              | First build of a revision's tree       | Nothing; images archived by digest beside it |
|  [02]   | Manifest  | `releases/<environment>/<id>.json`   | Before an operation's first change     | Nothing: immutable                           |
|  [03]   | Operation | `operations/<environment>/<id>.json` | Before its first change, then per step | Each step's receipt, until an outcome        |
|  [04]   | Pin       | `pins/<environment>.json`            | A rollback                             | The first merge that releases a pinned app   |

- Artifacts hold each app image's digest, rebuild hash, and size, and each environment's release saves every image it runs as an OCI archive at `artifacts/<digest>.tar` of that environment's own backup bucket, so a machine or a runner lost keeps every image a manifest names and no environment reads another's bucket (`shape-whole.md` section 02.7 row [19], second round F5)
- A manifest is retained while it is among its environment's last 5 `released` or inside the horizon, and the expiry of section 05.5 deletes older manifests and their archives once their lock ends, `tend` keeping the same 5
- Manifests hold the revision and tree, the document hash, the artifacts record, each member image's digest, each setting's value and each secret's name, placement, each share's target structure fingerprint (each object's definition hash, read from `pg_dump --schema-only`), each `once` task, and the manifest it replaces
- Operations hold the manifest applied and the one replaced, each step with its receipt (a container id and exit status, a fingerprint read back, a `tofu apply` serial, a watch's window and rules), and an outcome of `baking`, `released`, `reverted`, `stopped`, or `superseded`
- Pins hold the manifest a rollback selected, the apps it pinned, and the person or run that typed it
- Restores and tried restores write their own records beside operations (section 05.5)
- `tend` on each machine keeps every image the last 5 `released` manifests name, read from `/var/lib/zirbana/keep.json` that each operation writes, since a machine holds no key of the store (`phase-07-plan.md` 04.10 [03])

### [03.2]-[WHAT_IT_DOES]

From the lines of section 02:
1. `generate` writes one workflow file with one job per kind of effect: checks, previews, a release job per environment in list order, a maintenance job per environment, and a rollback dispatch
2. On a pull request the check job plans every environment, posts one plan, and tests each changed app, and the preview job reconciles that pull request's copy
3. On a merge each environment's release job builds a revision's changed images once, or reads staging's artifacts, writes the manifest and the operation, and applies it in the order of section 05.2
4. Each stateful instance writes its backup tool's generations to the backup target, and the bucket's object lock refuses every destruction of a version within the recovery horizon
5. A daily maintenance job per environment plans, reports drift, restores each newest generation off the machine it protects, and expires what the horizon no longer needs
6. `zirbana rollback` and `zirbana restore` are acts, typed by a person or dispatched from the code host's page, and no definition names either
7. Every `plan` prints each environment's cost, its pin, each member's recovery interval, and each tried restore

### [03.3]-[JOINS]

| [INDEX] | [JOIN]                               | [STATED_BY]                        | [ENGINE_MAKES]                                                                                     |
| :-----: | :----------------------------------- | :--------------------------------- | :------------------------------------------------------------------------------------------------- |
|  [01]   | Workflow jobs and environments       | `environments`, `github.runner`    | A release and a maintenance job per environment on its runner, regenerated when either changes     |
|  [02]   | Code host order and release order    | Nothing                            | Operations refuse a revision older than the environment's released one, so a late run does nothing |
|  [03]   | Staging and production               | Order of `environments`            | Production applies the artifacts staging released for that revision, after staging's `released`    |
|  [04]   | Lock and a run the code host ended   | Repository                         | A lock held by a CI run the code host reports finished is taken over and recorded                  |
|  [05]   | Release, structure, and tasks        | `structure`, `once`                | Adding changes, tasks, processes, then the replaced manifest's removing changes                    |
|  [06]   | Release and observation              | Derived alert rules, `alert(when)` | Each batch watched over every rule selecting its new instances                                     |
|  [07]   | Manifest and kept images             | A release                          | `keep.json` on each machine and archives in the backup bucket, so a rollback builds nothing        |
|  [08]   | Backup target and each stateful tool | `backup`                           | Each member's own tool writing generations into a versioned bucket under a default object lock     |
|  [09]   | Generation and its proof             | `backup`                           | A daily restore off the machine, on the runner or a machine made for it, before a major upgrade    |
|  [10]   | Restore and the queues it crosses    | Named queues                       | Every database a restored one exchanges work with reconciled from the work schema's history        |
|  [11]   | Preview copy and its parts           | `each`                             | Its instances, a bucket, its database from `structure`, its clients, the environment's certificate |
|  [12]   | Drift and a person                   | Repository                         | One issue per environment, opened, updated, and closed by the maintenance job                      |
|  [13]   | Cost and a vendor's price list       | Each machine and target            | Prices from the vendor's API where one answers, else dated data of the vendor's module             |

## [04]-[MEMBERS]

Each program a self-hosted form runs and each vendor a hosted form reaches, read on 2026-11-24 and 2026-11-25:

| [INDEX] | [PROGRAM_OR_VENDOR] | [NEWEST]            | [LICENSE]    | [MEASURED_HERE]                                                            |
| :-----: | :------------------ | :------------------ | :----------- | :------------------------------------------------------------------------- |
|  [01]   | pgBackRest          | 2.60.1, 2026-11-16  | MIT          | Backup peak 26 MB resident, verify 17 MB, restore 18 MB (`run-1`)          |
|  [02]   | PostgreSQL          | 19.0, 2026-11-19    | PostgreSQL   | Idle container 59 MiB, restored throwaway 67 MiB (`run-1`)                 |
|  [03]   | Valkey              | 9.2.0               | BSD-3-Clause | Idle 6.4 MiB with 20,001 keys, `--rdb` snapshot 278 kB (`run-1`)           |
|  [04]   | SeaweedFS           | 4.55                | Apache-2.0   | `weed server` 368 to 547 MiB resident, `filer.backup` 109 MB (`run-1`)     |
|  [05]   | pgschema            | 2.0.0 prerelease    | Apache-2.0   | Not run: refuses 19 at `main` (`phase-07-plan.md` 04.14)                   |
|  [06]   | Greenmask           | v0.2.27, 2026-11-12 | Apache-2.0   | Not run                                                                    |
|  [07]   | OpenTofu            | 1.13.10, 2026-11-23 | MPL-2.0      | Not run                                                                    |
|  [08]   | GitHub Actions      | Runner v2.338.2     | Service      | Standard Linux runner 2 CPU, 8 GB, 14 GB SSD in a private repository       |
|  [09]   | Backblaze B2        | $6.95 per TB-month  | Service      | First 10 GB free; Object Lock through the S3 API, governance or compliance |
|  [10]   | Cloudflare R2       | $0.015 per GB-month | Service      | No `PutBucketVersioning`; bucket locks refuse deletion and overwrite       |

Facts of the runs:
- `run-1`: a 40 MB database backed up in 6.4 s as an 8.8 MB set, `verify` in 0.7 s, and a point-in-time restore into a fresh container in 1.2 s, open in 2 s, holding the rows written before its target and none after
- `run-1`: `valkey-cli --rdb` as a user `-@all +replconf +sync +ping` wrote a snapshot over the network, and an instance started on it answered the same `DBSIZE` and `XLEN`
- `run-1`: `pg_amcheck --all --heapallindexed` on a restored instance exits 1 with `amcheck is not installed`, and `--install-missing --checkunique` exits 0
- `run-1`: `pg_restore --clean` over a live database kept a table made after the dump
- `run`: on a 157 MB database a full backup took 4.8 s and 5.5 s and a diff 3.4 s on a versioned bucket, against 22.4 s and 24.0 s and 7.1 s on an unversioned one, a gap unexplained; a restore by `--repo-target-time` took 4.4 s at 21 MiB peak in `docker stats`
- `run`: `archive-push` with an unreachable second repository exited 104 after 10.4 s while the first took the segment, and `pg_stat_archiver` counted 6 failures and no archived segment as `.ready` files built up

## [05]-[QUESTIONS]

### [05.1]-[CI]

The form: one generated workflow file per code host with a job per kind of effect, each job running `zirbana ci <job>` on the runner its environment names, and the engine's records, never the code host's queue, deciding what reaches an environment. Facts that select it:
- A job has one `runs-on`, so one job cannot run staging on its own machine and production on a hosted runner (codex 8, whole 8)
- GitHub keeps at most 100 pending runs of one concurrency group, cancels any past that, and starts them by when each began waiting, stating that ordering is not guaranteed (concurrency page, read 2026-11-25), so the code host's queue decides no order (codex 2)
- A `merge_group` run checks a candidate revision and changes nothing, and a preview's reconcile changes a copy, so their jobs differ from a release's (codex 8)
- GitHub runs a workflow only from a file in the repository, except a ruleset's required workflow, which runs on no `push` or `schedule`, and a reusable workflow's caller names a SHA each release of the callee changes (`run-1` facts `ci` 1.4 to 1.7)
- GitLab runs a pipeline with no CI file in the repository two ways: Auto DevOps where it holds a Dockerfile, and a project CI path on every tier
- GitLab's CI path names `.gitlab-ci.yml@<group>/<project>` or an external URL, so it is the one host where the product owns a repository's pipeline
- Forgejo Actions are not designed to be compatible with GitHub's: `permissions` is ignored, and OIDC needs `enable-openid-connect: true` (v15.0)
- Forgejo runs a reusable workflow of another repository only where that repository is public, and has no route with no CI file

The file for section 02.2, every line written by `generate`:

```yaml
# .github/workflows/zirbana.yml, generated by `zirbana generate`, never edited
on:
  pull_request: { types: [opened, synchronize, reopened, closed] }
  merge_group:
  push: { branches: [main] }
  schedule: [{ cron: '<minute> 4 * * *' }]
  workflow_dispatch:
    inputs:
      environment: { type: choice, options: [staging, production] }
      release: { type: string, default: previous }
permissions: { contents: read, id-token: write, issues: write, pull-requests: write }
env:
  ZIRBANA_STORE: '${{ secrets.ZIRBANA_STORE }}'
  ZIRBANA_KEY: '${{ secrets.ZIRBANA_KEY }}'
jobs:
  check:
    if: github.event_name == 'pull_request' && github.event.action != 'closed' || github.event_name == 'merge_group'
    runs-on: ubuntu-latest
    steps: &run
      - uses: actions/checkout@<sha> # v7.0.1
      - uses: actions/setup-node@<sha> # v7.1.0
        with: { node-version-file: package.json }
      - uses: actions/github-script@<sha> # v9.0.0
        with: { script: "for (const k of ['ACTIONS_RUNTIME_TOKEN', 'ACTIONS_RESULTS_URL']) core.exportVariable(k, process.env[k])" }
      - run: npm ci && npx zirbana ci "$GITHUB_JOB"
  preview:
    if: github.event_name == 'pull_request'
    runs-on: ubuntu-latest
    concurrency: { group: 'zirbana-preview-${{ github.event.number }}', queue: max }
    steps: *run
  release-staging:
    if: github.event_name == 'push'
    runs-on: [self-hosted, zirbana-staging]
    concurrency: { group: zirbana-staging, queue: max }
    steps: *run
  release-production:
    if: github.event_name == 'push'
    needs: release-staging
    runs-on: ubuntu-latest
    concurrency: { group: zirbana-production, queue: max }
    steps: *run
  maintain-staging:
    if: github.event_name == 'schedule'
    runs-on: ubuntu-latest
    steps: *run
  maintain-production:
    if: github.event_name == 'schedule'
    runs-on: ubuntu-latest
    steps: *run
  rollback:
    if: github.event_name == 'workflow_dispatch'
    runs-on: "${{ inputs.environment == 'staging' && fromJSON('[\"self-hosted\",\"zirbana-staging\"]') || 'ubuntu-latest' }}"
    concurrency: { group: 'zirbana-${{ inputs.environment }}', queue: max }
    steps: *run
```

- `<minute>` is the repository's id modulo 60, read when `generate` runs, and `main` its default branch
- The file names each environment and its runner, so adding an environment or a runner daemon makes `generate` write it again, and decision [77]'s stale check refuses a pull request whose file differs
- `zirbana ci <job>` reads the event and the job's name, so each job's logic is the engine's and one entry serves every caller (DESIGN 13)
- `ZIRBANA_STORE` and `ZIRBANA_KEY` are the state bucket's key and CI's age key the first apply writes as Actions secrets (`shape-whole.md` [new-3]), every vendor credential read from the store by name
- Python's file takes `astral-sh/setup-uv@v10` and `uv run zirbana ci`, and C#'s `actions/setup-dotnet@v6` and `dotnet backend.cs ci`
- `generate` writes each `uses:` as `<action>@<sha> # <tag>` from commits the catalog pins, which a release of this product raises, so no lockfile and no CLI extension on a person's computer enter (second round F10)
- Every maintenance job runs hosted or on a machine made for it, never under a `github.runner()`, since a tried restore on staging's machine would run on the machine it protects (second round F7)
- GitHub disables a scheduled workflow of a public repository after 60 days with no activity, so the relay enables a disabled one again through the GitHub App (`PUT /repos/{o}/{r}/actions/workflows/{id}/enable`), and the backup-age alert reads the tried restore's age beside the newest full's (second round F9)
- A self-hosted runner is refused for a public repository, since GitHub states a pull request can compromise one persistently
- A fork's pull request gets a comment that it is planned once a maintainer pushes it, since a fork's job holds no secret
- Concurrency groups keep runs of one environment from starting together on GitHub, and the operation's lock and ancestor check of section 05.2 are what hold

What each job does:

| [INDEX] | [JOB]            | [EVENT]                    | [DOES]                                                                           |
| :-----: | :--------------- | :------------------------- | :------------------------------------------------------------------------------- |
|  [01]   | `check`          | Pull request, merge group  | Refuses a stale file, plans each environment, posts one plan, tests changed apps |
|  [02]   | `preview`        | Pull request               | Reconciles the pull request's copy, removes it at close                          |
|  [03]   | `release-<env>`  | Push to the default branch | Applies the revision's manifest to one environment by section 05.2               |
|  [04]   | `maintain-<env>` | Schedule                   | Plans, updates the drift issue, tries each restore, expires generations          |
|  [05]   | `rollback`       | Dispatch                   | Applies a retained manifest of the chosen environment by section 05.3            |

Builds and their cache:
- `ubuntu-latest` moved to 26.04 on 2026-11-19 and ships Docker 29.4.2 and Buildx 0.39.0 with `/run/docker.sock` open to group `docker`, so open row [151] closes on it with no install step
- `Control.Solve` exports its cache to GitHub's cache service (`type=gha`, version 2), 10 GB per repository, evicted least recently used, where GHCR deletes nothing by itself; Forgejo and GitLab take `type=registry,mode=max` on the account's registry, and laptops and machines keep their daemon's cache (amends decision [358])
- `github-script` hands BuildKit the cache service's token, which no `run` step receives

Tests, the CI half that is not delivery:
- A source value takes `test`, an argument list beside `build`, defaulting to its base's convention: the package's `test` script for `node`, `cargo test -p <crate>` for `rust`, `dotnet test` over each test project referencing the app for `dotnet`, none for `python`
- `zirbana ci check` runs it in a container of the app's build stage on the runner's Docker with the host's network and the session socket, so fixtures start as on a laptop and no toolchain sits on the runner
- Apps whose paths no change touched run no test, by the rebuild hash of DESIGN 09.2

What the company with no money pays, from GitHub's runner pricing of 2026-11-25 ($0.006 a minute for a standard Linux x64 runner, $12 of included compute a month on GitHub Free, which buys 2,000 x64 minutes and fewer arm64 dollars' worth once mixed), with arithmetic from stated volumes and no measurement:

| [INDEX] | [WORK]                                                 | [MINUTES] | [MONTHLY]     |
| :-----: | :----------------------------------------------------- | :-------- | :------------ |
|  [01]   | 600 checks, 200 pull requests at 3 pushes, about 5 min | 3,000     | $18.00        |
|  [02]   | 200 production releases, about 6 min                   | 1,200     | $7.20         |
|  [03]   | 30 maintenance runs, about 5 min with a tried restore  | 150       | $0.90         |
|  [04]   | Total, less $12 included                               | 4,350     | $14.10 billed |

- Jobs run x64 where any machine is x64, and a backend whose machines are all arm64 runs its release jobs on `ubuntu-24.04-arm` at $0.005
- A `github.runner()` daemon takes its environment's jobs off that bill at no fee, and a public repository pays nothing (codex 13)

How peers give CI, read for the first revision:

| [INDEX] | [PEER]          | [CONSUMER_WRITES]                                  | [BUILD_RUNS]                        |
| :-----: | :-------------- | :------------------------------------------------- | :---------------------------------- |
|  [01]   | Kamal v2.12.0   | Workflow by hand                                   | Where `kamal deploy` runs           |
|  [02]   | SST             | `console.autodeploy` in `sst.config.ts`            | AWS CodeBuild in the user's account |
|  [03]   | Encore          | Nothing: a push deploys                            | Encore's CI                         |
|  [04]   | Railway, Render | Nothing: their GitHub app deploys on push          | Their service                       |
|  [05]   | Fly.io          | Workflow by hand running `flyctl deploy`           | Fly's remote builder                |
|  [06]   | Dagger v0.21.12 | An action, or nothing with unreleased Cloud Checks | Dagger's engines or the runner      |

Every peer with no file runs CI on its own service through a GitHub app, which a company with no vendor platform has no form of, and every self-hosted peer leaves the workflow to the person.

### [05.2]-[RELEASE]

The form: a release is an immutable manifest per environment, applied by an operation that is recorded before its first change and resumed from its last receipt, under the environment unit's lock (codex 1 to 3, whole 3). The code host triggers it and decides nothing about it.

Order of one operation, replacing DESIGN 09.3's order across machines and extending decision [61]:
1. Take the environment unit's lock, refuse the run as `superseded` where GitHub's compare of the environment's newest `released` revision against its own (`GET /repos/{o}/{r}/compare/{released}...{revision}` through the App) answers `behind` or `identical`, and resume an unfinished operation where one exists
2. Read the revision's artifacts record, or build each changed image once and write it; every environment after the first takes the artifacts the first environment released for that revision and is refused only where the first has not passed every batch's watch for it (`baking` or `released`), so later environments release apart from each other and each reverts alone (second round F2)
3. Write the manifest and the operation
4. Apply each share's adding structure changes, recording the fingerprint read back
5. Run each `once: 'release'` task (section 05.4), recording its container and exit status
6. Replace processes one machine at a time through DESIGN 09.3's five steps, each machine a batch watched before the next starts; under `'cluster'` a rolling update of one surge and none unavailable, each new pod a batch
7. Bake: write the outcome `baking` and end the job, the replaced containers kept stopped and unremoved for the longest `for` among the rules selecting the release
8. After the bake, apply the removing changes the replaced manifest's structure held, so the release before this one finds what it read until this one is `released`
9. Write `keep.json` to each machine and the outcome `released`

How a batch is watched:
- Every process's signals carry `service.version` set to its release id, so a rule selects a release's instances by that matcher
- Each batch is watched by reading vmalert's `/api/v1/alerts` every 10 s for 60 s, and fails at a firing alert, derived or of the app's `alerts`, whose labels name a new `service.instance.id` of the batch (decision [649])
- A rule firing during the bake reaches the relay through Alertmanager, and the relay dispatches the `rollback` job for that release, so the bake costs no runner minutes, and step 8 runs at the next run after the bake ends (second round F1)
- Every batch is watched, not the first alone, since a fault on a third machine is a fault of the release
- An environment's bake guards that environment alone: a later environment starts once the first has passed every batch's watch, and a rule firing in the first's bake reverts the first and refuses its artifacts to every environment not yet started

Interruption and failure, each read from the operation's receipts:
- A watch that fails returns its batch and every batch before it to the replaced manifest's containers, kept stopped and unremoved until the outcome is written, and records `reverted`
- A run that finds an unfinished operation reads its receipts: steps before 6 rerun from the first without a receipt, a step 6 batch with no watch receipt is watched again, and steps 8 and 9 finish forward once the bake ended with no rule firing
- Returning to the replaced manifest is safe while every object the replaced code reads keeps its definition hash, since step 4 only adds and step 8 waits; a release whose plan modifies such an object (a type change) makes the replaced manifest not returnable, so its later failure records `stopped`, and the pull request's plan names that object and prints each planned `DROP` a release ahead (second round F13)
- Where a framework's task removed such an object, a later failure records `stopped`, naming the objects, and the environment keeps what runs: restore is what undoes that (section 05.5)
- A lock whose holder is a CI run that the code host reports completed or cancelled (`GET /repos/{owner}/{repo}/actions/runs/{id}` through the GitHub App) is taken over and recorded, and a lock a person's computer holds is refused naming its holder (`phase-07-plan.md` 04.1 [04])

- A run of an older revision that GitHub starts after a newer one finds that revision released and records `superseded`, so release order follows the branch's history whatever the code host's queue does (codex 2)
- Settings and secrets reach a release as variables, and a changed value is a new manifest (DESIGN 09.3)
- Against DESIGN 09.3: its five steps, stop-first rule, and structure order stand, and it gains the manifest, the operation, the tasks, and every batch's watch

### [05.3]-[ROLLBACK]

The form: `zirbana rollback <environment> [--to <release>]` applies a retained manifest of that environment as an operation of section 05.2, selecting the previous `released` manifest where `--to` is absent. Facts that select it:
- Reverting commits changes every environment's wanted state, so a staging rollback by revert would change production's, and a reverted tree need not give equal rebuild hashes once a base pin or a generated Dockerfile changed (codex 1, DESIGN:931-936)
- Vercel's instant rollback turns off auto-assignment of production domains until a deployment is promoted (Vercel's page, read 2026-11-25), Heroku and `kamal rollback` select a retained release, and none reverts source

What a rollback does and leaves:
- Images come from each machine's kept images or the archives of section 03.1, so nothing builds
- No other environment and no source changes; a source revert stays a Git act of a person
- No structure change and no task reverses, as Heroku and `kamal rollback` reverse none, and the rollback is refused where the live structure lacks an object the target's fingerprint held, naming each
- Secrets and generated credentials stay current, since a rotated credential can be revoked, and settings take the target's recorded values
- The rollback writes a pin of that environment's apps at the target: each later plan prints the pin and no drift for it, each pull request's plan states that its merge releases past the pin, and the first merge that changes a pinned app in that environment releases past it, so the merge stays the consent
- A person types it, or dispatches the `rollback` job from GitHub's page, and an agent calls it as an act

DESIGN decision [07] (DESIGN:1238) and the goal "No delivery by hand" of `BRIEF.md` section 04 read "merge applies, schedule checks drift, no hand deploy"; a rollback is the one act that selects what runs, recorded, pinned, and printed, and it deploys nothing the merges did not release

### [05.4]-[MIGRATIONS_AND_TASKS]

The form: each database share has one owner of its structure, the product where its request states `structure` (pgschema, as DESIGN 06.6 states) and the app's framework where it states none, whose own command runs as a `once: 'release'` task. Neither reaches into the other, and section 05.2 orders both.

| [INDEX] | [OWNER]         | [RUNS]                                                         | [AS_ROLE]                           | [WHEN]                                  |
| :-----: | :-------------- | :------------------------------------------------------------- | :---------------------------------- | :-------------------------------------- |
|  [01]   | Product         | pgschema `plan` and `apply` in a container of the instance     | Migrator `<spelling>_owner` ([328]) | Adding at step 4, removing a release on |
|  [02]   | App's framework | Its own command in a container of the new image                | Share's one role, owner of schema   | Step 5, before any process is replaced  |
|  [03]   | Data migration  | A task sending ranges to a queue a worker of the release reads | App's role                          | Sent at step 5, worked after the switch |

What a task is (codex 9):
- A task runs in a container named `<app>-<task>-<release>` with `ZIRBANA_RELEASE` and `ZIRBANA_ATTEMPT` set, the new release's variables, no port, and a timeout of 1 hour, and the container stays until the operation's outcome is written
- Its outcome is read from Docker: exit 0 succeeded, any other failed and stops the release before step 6, and a container still running is waited on
- An outcome is unknown only where the task's machine is gone, and the next run reruns it under the same release with the attempt raised
- A task is at least once, as a queue's handler is (DESIGN section 10 row [01]), and the framework tools of the table below record each migration in their history table, so a rerun applies what is missing
- Under `'cluster'` a task is one Job with no retry of its own, placed by the scheduler, the engine rerunning it as above, since an init container runs in every replica and retries until it succeeds
- Under `'machine'` it runs on a machine derived placement gives the app (`shape-whole.md` [new-4])
- A rollback runs no task, and a release's tasks reverse nothing (Heroku's release phase, Fly's `release_command`)

Framework tools, each run as its own command:

| [INDEX] | [TOOL]      | [NEWEST]                        | [LOCK]                                  | [HISTORY]                      |
| :-----: | :---------- | :------------------------------ | :-------------------------------------- | :----------------------------- |
|  [01]   | Prisma      | 7.10.1, 8.0.0-rc.35             | `pg_advisory_lock(72707369)`, 10 s      | `_prisma_migrations`           |
|  [02]   | Drizzle Kit | 0.31.11, 1.0.0-rc.6             | None, one transaction                   | `drizzle.__drizzle_migrations` |
|  [03]   | Alembic     | 1.20.1                          | None                                    | `alembic_version`              |
|  [04]   | EF Core     | 11.0.0, a bundle needing no SDK | `LOCK TABLE __EFMigrationsHistory`      | `__EFMigrationsHistory`        |
|  [05]   | Atlas       | v1.4.0                          | Advisory, `--lock-timeout`              | `atlas_schema_revisions`       |
|  [06]   | Rails       | 8.1.4.1                         | `pg_try_advisory_lock`, refuses to wait | `schema_migrations`            |
|  [07]   | Django      | 6.1.3                           | None                                    | `django_migrations`            |

- Tools with no lock of their own run safely, since one task runs per release under the environment unit's lock
- Alembic and EF Core migrate and query as a role that owns its schema alone; Prisma 8 and Drizzle 1.0 cannot migrate as that role
- Prisma and Drizzle run `CREATE SCHEMA IF NOT EXISTS` on every migration, and 19 checks the database's `CREATE` before the schema exists
- That statement fails with `permission denied for database` even where the schema exists and the role owns it, and no Drizzle option skips it
- A migrator that owns its database, as each database share's `<spelling>_owner` does, passes all four
- Prisma 8 keeps one database-wide marker in schema `prisma_contract`, so a second app's `db update` in one database overwrites the first's
- Alembic with `include_schemas=True` fails with `permission denied for schema` on another app's schema
- `drizzle-kit push` with `schemaFilter: ["a"]` and a plain `pgTable` planned `DROP TABLE "a"."orders"; DROP SCHEMA "a"`
- EF Core needs `HasDefaultSchema` and `MigrationsHistoryTable(<table>, <schema>)`, with no `search_path` set on the role
- pgroll v0.16.3 is refused: its backfill fails on a table keyed `GENERATED ALWAYS AS IDENTITY` (xataio/pgroll#1035 open), and a declarative diff during its migration planned `DROP SCHEMA "pgroll" CASCADE`
- Atlas in place of pgschema is refused: its free tier leaves views, functions, triggers, and extensions out of a diff

Backfills as background work:
- A backfill is a task sending one message per key range into a queue the release's document adds, keyed `<release>:<range>`, so no worker of the replaced release reads it and a rerun while ranges wait sends nothing twice
- A key is free once its message finishes (DESIGN:434), so a rerun after some ranges finished sends those again, and the queue's at-least-once contract already makes each range's handler idempotent (`UPDATE … WHERE <column> IS NULL`); the first revision's claim that keyed sends make a rerun send nothing twice is withdrawn
- `concurrency` bounds the load, retries and the dead place come from the worker's promises, and `plan` prints each queue's waiting, leased, finished, and dead counts, so a backfill's progress reads finished against sent
- A `NOT NULL` on the filled column belongs to a later release, and where rows still hold `NULL` its step 4 fails and the running release keeps serving

### [05.5]-[BACKUPS_AND_RESTORE]

The form: every stateful instance's own tool writes generations into one backup bucket per environment, versioned and under a default object lock in governance mode, written by a key that holds no governance bypass, so a machine holding production can overwrite and hide objects and destroy no version within the lock. Restores read the bucket as it stood at a time, so a tampered generation still restores. Facts that select it:
- pgBackRest 2.60.1 rewrites `backup.info` and its copy at every backup and expire, `archive.info` and its copy at every backup, and `<label>/backup.manifest.copy` three times during each backup, and writes every data file, final manifest, and WAL segment once (`run`)
- R2's bucket locks refuse overwrite as well as deletion, by prefix or by bucket, so no lock rule covers a backup set whose folder holds a rewritten manifest, and R2 implements no `PutBucketVersioning` (R2's pages, whole 1, codex 7)
- On a versioned bucket under a one-day governance lock, two full backups and an `expire` succeeded, the expire leaving 994 delete markers, and a `DELETE` of a locked version by its id answered `AccessDenied` with the version kept (`run`)
- After `backup.info` was overwritten with garbage, its copy deleted, and the newest set's 22 objects deleted, a plain `restore` failed with `no backup set found to restore`, and `restore --repo=1 --repo-target-time=<before the tamper>` restored a diff set in 4.4 s at 21 MiB, the server open in 0.67 s holding every row before the target and none after (`run`; `repo-target-time` at `build/config.yaml:1797-1811`, read through `?versions` at `src/storage/s3/storage.c:802-803`)
- B2 offers Object Lock through its S3 API in governance or compliance mode, a governance lock overridden only by a key holding that capability (Backblaze's Object Lock page, read 2026-11-25)

What each instance writes:

| [INDEX] | [INSTANCE]          | [TOOL]                                                              | [GRANULARITY]                    | [RESTORE]                                   |
| :-----: | :------------------ | :------------------------------------------------------------------ | :------------------------------- | :------------------------------------------ |
|  [01]   | PostgreSQL          | pgBackRest: WAL archive, daily full, `verify`, encrypted            | Each commit to 60 s before loss  | `restore --type=time` into a side instance  |
|  [02]   | Valkey of `kv()`    | `valkey-cli --rdb` daily as a user `-@all +replconf +sync +ping`    | Each daily snapshot              | A side instance started on the snapshot     |
|  [03]   | Log of `stream()`   | As row [01], a database of the PostgreSQL instance (decision [572]) | As row [01]                      | As row [01]                                 |
|  [04]   | Valkey of `cache()` | None: a cache holds nothing to keep                                 | None                             | Starts empty                                |
|  [05]   | SeaweedFS           | `weed filer.backup`, resident, deletes passed                       | Each object version              | Versions as of the time, copied back        |
|  [06]   | Hosted bucket (R2)  | Maintenance job copying changed objects and deletes daily           | Each daily copy                  | Versions as of the time, copied back        |
|  [07]   | Hosted PostgreSQL   | The vendor's point in time and a daily `pg_dump -Fc` generation     | The vendor's; daily for the dump | The vendor's branch at T as a side instance |

Settings, each read from pgBackRest 2.60.1's reference:
- `archive_timeout = 60s`, since PostgreSQL archives completed segments alone, so an idle instance's last commits reach the bucket within a minute (codex 5)
- Machines run `expire` after each backup with `repo1-retention-full-type=time` and `repo1-retention-full=7`, days of recovery held where the default counts sets (`config.yaml:1816-1828`, codex 4), and the maintenance job runs none, since the lock and not the key refuses destruction: an `expire` by the bucket's one key hid 987 objects in 6.6 s and destroyed no version (second round F8)
- `repo-bundle=y`, `repo-block=y`, and `process-max=4`, since on B2 an unbundled full of 973 files took 634 s and 708 s and a bundled one 27.7 s, its restore 58 s (second round trial)
- Every object written into the locked bucket carries `Content-MD5` or an `x-amz-checksum-*` header, since B2 dropped the connection on a `PUT` with neither and answered 200 with either, and pgBackRest sends MD5 on every request with content (`storage.c:584-589`, `write.c:123-124`; second round F3)
- `repo1-cipher-type=aes-256-cbc` with a passphrase the store keeps beside the root key
- The lock's period is the horizon plus 2 days, 9 by default: a day for the newest full to age and a day for the maintenance job's plain restore to fail on a tampered set and open its issue
- A lifecycle rule deletes a version a day after its lock ends, so hidden objects cost their bytes for the lock's period alone
- `backup: backblaze.b2({ horizon: '30d' })` raises the horizon, the one fact only the company holds, and the lock follows it

Further targets are copies the maintenance job makes, never a second pgBackRest repository, since `archive-push` with an unreachable repo2 exited 104 and left `.ready` files filling `pg_wal` while repo1 took each segment (`run`, `src/command/archive/push/file.c:330-333`). A copied generation counts once its full set, its manifest, and every WAL segment it needs are copied and `pgbackrest --repo=2 verify` passes against the copy, and the maintenance job alternates its tried restore between the targets (codex 6).

What `plan` prints per stateful instance, the recovery contract each member's driver reports (codex 5):

```text
backup  production api.db@main  recover 2026-11-18 04:02 to 2026-11-25 06:41, lag 38 s, granularity commit
        newest full 20261125-014803F 8.8 MB · b2 locked to 2026-12-04 · copy r2 verified 2026-11-25 04:17
        tried 2026-11-25 04:21 on the runner, 1.2 s, replay to end of archive, amcheck clean
```

- Each member states its interval, granularity, lag, newest generation, lock, copies, and newest tried restore, and a last full or tried restore older than 26 hours warns in every `plan` and in the drift issue
- No backend-wide point in time is claimed: an instance restores to one consistent instant of its own WAL, and two instances, a Valkey, a bucket, and a vendor's state share none (codex 5)

Restore is an act naming its environment, its target, and its time (codex 11):
- `zirbana restore <environment> <instance> --to <time>` restores a whole instance: stop its clients, `pgbackrest restore --delta --type=time --target-action=promote` with `--repo-target-time` of the newest untampered listing, start, and every database of it lands at one instant
- `zirbana restore <environment> <app>.<key> --to <time>` restores one database: the instance restored into a side instance, the database dumped from it by `pg_dump -Fc` into a new database the engine makes with its own derived settings, grants, and role bounds, the app's processes stopped while `ALTER DATABASE … RENAME` swaps the two, the old kept as `<name>_before_<time>` until a person drops it, since pgBackRest restores no database alone and `pg_restore --clean` leaves objects made after the dump (`run-1`)
- `--to` takes a time, `latest`, or a release id, whose manifest holds its start, and a time outside the horizon is refused naming the oldest instant held
- A preview copy takes no restore, and under a hosted form a one-database restore takes the vendor's branch at T as its side instance, then the same dump, swap, and reconciliation, so growth to a vendor keeps every restore act (second round F12)
- Every restore stages first, prints the restored structure's fingerprint against the declaration's, and writes a record of its cutover

What a restore cannot bring back, which its record and its output name:
- Work between databases: the mover admits each source row into its home by a receipt and acknowledges it in the source, which deletes acknowledged rows past the larger of both restore windows and a day (decision [562]), so a home restored to before an admission holds the message in its source alone, and a source restored to before an acknowledgment offers it again (whole 4)
- Receipts and acceptance numbers close both: after a home is restored, each source reopens the rows whose acceptance number passes the restored high-water before the mover resumes, and an offered row meets its receipt (decision [562]); a restore of one database reconciles the rest as decision [569] states (second round F14)
- Each home restored to a time T takes each row admitted after T again, its handler running again under the queue's at-least-once contract, and a source restored to T sends nothing twice, since the home's kept receipts drop each repeat
- A restore of a whole instance reconciles every named queue and relay transfer it shares with another instance, as a one-database restore does, since `identity` and `relay` are instances of their own and `serves` splits `main`, and its record lists the directory's users made after T (second round F4)
- External effects: a charge Stripe made, a mail Resend sent, and a push a device took stay done, and the record lists each such send the restore removed from the sender's history, for the app's own reconciliation

The maintenance job's tried restore (whole 7):
- Each instance's newest generation restores from the bucket alone, by a plain restore so a tampered set fails here first, replays to the end of the archive, checks that every share's database exists, and runs `pg_amcheck --install-missing --all --heapallindexed --checkunique` (`run-1`)
- It runs on a hosted runner where the generation's database size, read from `pgbackrest info`, and its WAL fit the free disk `df` reads in the job, which is 14 GB on a standard runner, and else on a machine of the environment's vendor and location that the job makes for it, sized from the generation, deleted after, and priced in `plan`
- B2 frees egress to 3 times what is stored, and a daily tried restore reads about 30 fulls a month against about 9 stored, so the restore's download passes the allowance and `plan` prices it (second round F17)
- Valkey's snapshot starts a side instance whose `DBSIZE` matches the count the backup recorded, and a bucket's copy is listed against the source's count at the copy
- A major upgrade is refused without a tried restore since the last full, amending decision [59]

### [05.6]-[PREVIEWS]

Previews are an environment with `each: 'pull-request'`, as `shape-whole.md` [new-16] amends the first revision's form:
- Each copy is project `<backend>.preview-<number>` on that environment's machines, with its own PostgreSQL and Valkey instances, since two databases of one instance share disk, WAL, and restore point with no bound (`queue-model.md` section 05 row [05])
- Each copy takes a bucket of its own at the environment's object storage form, `<backend>-preview-<number>`, removed with the copy, since R2 holds no quota a shared bucket could bound a copy by (whole section 04)
- Copies share the environment's directory, relay, and telemetry, each registering its own clients and redirects by API (`shape-whole.md` [new-16])
- Routes take the label `pr-<number>` under one wildcard certificate per environment by DNS challenge, since Let's Encrypt issues 50 certificates per registered domain a week
- Mail of a copy sends through its environment's delivering form, since decision [596] refuses capture on machines, and which copy receives a Stripe sandbox event stays `shape-whole.md` section 05.3 row [04]
- A copy is made at the first push, reconciled at each, and removed at close or merge, and `tend` removes one after `expiring('3d', { renew: 'activity' })` with no push
- Copies take no backup and no tried restore, and `plan` refuses one past its machines' memory or free disk, printing how many fit
- Under `'cluster'` a copy is a namespace

How a copy's database is seeded:
- Each request's `structure` applied to the copy's fresh database, as decision [337] applies it under `up` and a fixture
- Apps whose framework owns the structure run their `once: 'release'` task in the copy, then each `once: 'seed'` task, which runs once in each database the engine has just created, in every environment
- Production rows reach no copy until a masking value exists: PostgreSQL Anonymizer has no package in PGDG's trixie lists, and Greenmask masks a `pg_dump` stream from a file of its own (section 05.9 row [01])

Cost: one machine row at its vendor's price for a 4 GB plan, and per copy its process containers, a 59 MiB PostgreSQL, a 6.4 MiB Valkey, and its bucket's bytes.

### [05.7]-[DRIFT]

Maintenance jobs plan every environment daily and apply nothing:
- Merges and rollbacks are the paths that change what runs, so a hand fix made in an incident stays until a person merges
- Drift reaches a person as one issue per environment, `Drift in <environment>`, opened at the first drifted run, its body replaced at each, and closed by the first clean run
- A pin is printed as a pin and never as drift

| [INDEX] | [WHERE]           | [READ_BY]                                                     | [SHOWN]                                                |
| :-----: | :---------------- | :------------------------------------------------------------ | :----------------------------------------------------- |
|  [01]   | Machine           | Labelled Docker objects, marked files and units (DESIGN:1129) | Object, its recorded config hash, and the live one     |
|  [02]   | Vendor account    | `tofu plan -json -detailed-exitcode`, exit 2 on a change      | Each `resource_drift` apart from each `planned_change` |
|  [03]   | Store's structure | pgschema's plan of the manifest's folder against the database | SQL that would return it, with its hazard kinds        |
|  [04]   | Backup            | Each member's recovery interval and tried restore             | Ages past section 05.5's limits                        |

- OpenTofu's plan exits 2 on a nonempty diff only with `-detailed-exitcode`, and a full plan reports refreshed drift and the definition's own changes apart, where `-refresh-only` reports drift alone (codex 12)

### [05.8]-[COST]

`plan` prints each environment's monthly cost and each change's difference, before apply:
- Machines, addresses, and volumes from the machine vendor's price API with the token the plan holds, where the vendor answers one
- Buckets, CI minutes, and DNS from dated price data in each vendor's module, a release of this product updating it (open row [51])
- Stored sizes from what the engine reads: a backup generation's from `pgbackrest info`, a bucket's from a listing in the maintenance job
- Committed cost (machines, minimums) apart from modeled cost (minutes, bytes, transfer), each modeled line naming its volume, and each included allowance subtracted once per account (codex 13)
- Machines made for a tried restore, at the machine vendor's price for the time the last one ran

```text
production  <price>/mo committed  machine one <plan> <region> · backup b2 3.1 GB $0.00 (10 GB free) · restore on runner
            $14.10/mo modeled    ci 4,350 min less 2,000 included
preview     +<price>/mo          machine previews <plan> <region>, new
```

- Delivery keeps no resident process on a machine with no runner daemon: pgBackRest's daily backup peaked at 26 MB and its restore at 21 MiB (`run-1`, `run`), each a timer's or the maintenance job's, and tried restores run off the machine
- Sign-ups: GitHub, and Backblaze for the backup target with one key a person makes, a seventh sign-up and console step beside the six `shape-whole.md` sections 03.4 and 04.3 count (second round F17)
- Infracost v0.10.50 prices AWS, Azure, and Google alone, OpenCost v1.121.4 a Kubernetes cluster, so no peer prices a small machine vendor or B2

### [05.9]-[OPEN]

| [INDEX] | [QUESTION]                                                                             | [CLOSED_BY]                                                                                     |
| :-----: | :------------------------------------------------------------------------------------- | :---------------------------------------------------------------------------------------------- |
|  [01]   | Masked production rows in a preview                                                    | Greenmask on a 19.0 restore, its transformers written from a `mask` value, restored into a copy |
|  [02]   | Whether `/repos/{o}/{r}/actions/runs/{id}` names a cancelled run's lock holder in time | One cancelled release job on a throwaway repository, its lock taken over by the next            |
|  [03]   | Whether every event's job runs as section 05.1 draws                                   | One run of each event on a throwaway repository, including the dispatch                         |

### [05.10]-[DATA_MOVES]

The owner's words of 2026-11-25 rank above `BRIEF.md:127` and every draft: "i want no migration files, or headache, using all stores/tools/etc whatever fully/properly for newest features to just do it without migration", and "having it fully configured for derived/etc and the preferred/default, but configured/wired so consumers can set it to stated if they want". The form:
- A changed machine or form of a stateful instance is a move the engine derives from the diff, and `plan` prints its method, its verification, and its cutover before the merge
- `apply` carries it out by the store's own newest mechanism as an operation of section 05.2, each step a receipt: PostgreSQL by the method per pair of forms `growth.md` [new-13] drafts, with the source fenced at the server (`NOLOGIN` and termination, PgBouncer `PAUSE`) and the final copy verified against the source's catalog, Valkey by replication and `FAILOVER`, objects by a copy verified by listing
- An interrupted move resumes from its last receipt, a diff reverting an unfinished move is refused by name, and the source is retired with its volume and generations until `zirbana delete` names it after the target's first tried restore (decision [624])
- A consumer who wants to choose the method states it on the instance, `instance(<part>, <name>, { move })`, which overrides what the engine derives, as a stated field overrides its default
- No migration file exists, and no consumer writes a row for a move

The stated value holds the method from the closed set `physical`, `logical`, `copy`, and `import`, and nothing the engine derives (decision [624]):

```typescript
// derived: one changed value, no row
forms: [neon.postgres()],
// stated: the same move, its method chosen
forms: [neon.postgres()],
instances: [instance(postgres, 'main', { move: 'copy' })],
```

- `move` takes `physical` or `logical` (streaming, writes paused for the cutover alone), `copy` (a dump and restore, writes paused for the whole copy), or `import`, where the member holds each
- A derived move whose method cannot carry every record the source holds (large objects, a structure change in the same release under logical replication) is refused naming each kind it loses, and runs only where `move: 'import'` states that loss

### [05.11]-[COMPANIES]

| [INDEX] | [COMPANY]          | [SERVED_BY]                                                                                        | [NOT_SERVED]                                          |
| :-----: | :----------------- | :------------------------------------------------------------------------------------------------- | :---------------------------------------------------- |
|  [01]   | Marketplace        | Staging before production, every batch watched over its rules, composite rules of `observation.md` | Canary by a share of traffic                          |
|  [02]   | Tenant SaaS        | Previews, staging, and a cell per region as environments released in list order                    | A release in waves of tenants inside one environment  |
|  [03]   | AI product         | Re-embedding as a backfill on a queue, its progress printed                                        | None found                                            |
|  [04]   | Ledger             | Rollback building nothing, locked generations, tried restores, restores reconciling queues         | Undoing an external payment, which no restore reaches |
|  [05]   | Device fleet       | CI, release, backups of PostgreSQL and objects                                                     | Over-the-air updates of devices                       |
|  [06]   | Media pipeline     | Objects copied daily into versioned generations                                                    | Restore of objects finer than a day                   |
|  [07]   | Analytics product  | CI, release, PostgreSQL generations                                                                | ClickHouse's backup, which waits on its member        |
|  [08]   | Mobile backend     | CI, release, backups                                                                               | SQLite per user, which has no member                  |
|  [09]   | Shop               | Previews, `once: 'release'` for Medusa's migration, a one-database restore that reconciles orders  | None found                                            |
|  [10]   | Developer platform | Staged release across environments, rollback per environment, tried restores                       | API versions held against clients                     |

### [05.12]-[A_COMPANY_THAT_BREAKS_IT]

The central assumption is that one repository's definition is the whole of what runs, so its merges and its records order every release. A developer platform that sells API versions to its customers breaks it: its customers' clients pin a version for a year, so a rollback past a release that added an API version strands every client that already called it, and the definition holds no record of which clients call what. Traced through the form:
- Release, staging gate, watched batches, and tasks serve it unchanged
- Rollback serves it only within a version: the manifest knows images and structure and no contract a client holds, so a rollback refused for structure is the one guard, and an API version's removal is a release of its own
- What closes it is a version contract the app declares and observation reads per caller, a design of `observation.md` and the app's own code, and nothing here blocks it

## [06]-[DRAFTED_ROWS]

Rows in the form of `DESIGN.md` section 16, for the directing session; each first-revision row leaves, replaced as each row states:

> | [new-1] | One generated workflow file holds a job per kind of effect: `check` on a pull request and a merge group, `preview` on a pull request, `release-<environment>` per environment in the order `environments` lists, each needing the one before, `maintain-<environment>` per environment on a daily schedule at the repository id's minute, always hosted, and `rollback` on a dispatch under its environment's concurrency group; release jobs run on their environment's `github.runner()` daemon or a hosted runner of its machines' architecture; each `uses:` names a commit the catalog pins with its tag as a comment, and `generate` writes the file again when an environment or a runner changes; the relay enables a scheduled workflow GitHub disabled; replaces the first revision's [new-1], [new-2], and [new-4] and `shape-whole.md` [new-18], amending decisions [24] and [77] | A job has one `runs-on`, a merge group checks a candidate and a preview changes a copy, GitHub keeps 100 pending runs per group and orders them by when each began waiting, a tried restore on a runner daemon runs on the machine it protects, and a public repository's schedule stops after 60 days (codex 2, 8; whole 8; second round F7, F9, F10, F18) |

> | [new-2] | The first release of a revision's tree writes its artifacts record, each app image's digest and rebuild hash; each environment's release saves every image it runs as an OCI archive by digest into its own backup bucket; every environment after the first applies the artifacts the first environment released for that revision, building nothing, refused only where the first has not passed every batch's watch for it, so later environments release and revert apart; a manifest and its archives are kept while among the environment's last 5 `released` or inside the horizon, `tend` keeping the same 5 from `keep.json`; amends decision [41] and `phase-07-plan.md` 04.10 [03] | Staging's proof holds for production only if production runs staging's images, a failed region must not block a healthy one, and no environment reads another's bucket (codex 1; second round F2, F5) |

> | [new-3] | A release is an immutable manifest per environment, `releases/<environment>/<id>.json`: revision, tree, document hash, artifacts, member image digests, settings' values and secrets' names, placement, each share's target structure fingerprint, each `once` task, and the manifest it replaces; an operation, `operations/<environment>/<id>.json`, is written under the environment unit's lock before its first change, appends each step's receipt, and ends `baking`, `released`, `reverted`, `stopped`, or `superseded`; a run whose revision is an ancestor of the environment's newest released one records `superseded`, a run finding an unfinished operation resumes it from its last receipt, and a lock a CI run holds that the code host reports finished is taken over and recorded; replaces the first revision's [new-6], amending decision [113] and DESIGN 13 steps 2 to 4 | The code host's queue fixes no order, a release stopped between machines leaves mixed state only its receipts describe, and ARCH:135's lock per unit spans no operation without one (codex 1 to 3, whole 3) |

> | [new-4] | An operation applies adding structure changes, runs each `once: 'release'` task, replaces processes one machine at a time through DESIGN 09.3's sequence, under `'cluster'` one pod at a time by a rolling update of one surge and none unavailable, each batch watched by every rule selecting its process with matcher `service.version` of the release, every 10 s for 60 s, failing at 3 consecutive true samples; it then bakes for the longest `for` among those rules with the replaced containers kept, the relay dispatching a rollback where one fires, and after the bake applies the replaced manifest's removing changes; a failed watch returns that batch and every one before it and records `reverted`, and where a release modified or a task removed an object the replaced code reads the operation records `stopped` naming it; amends decisions [42] and [61] | A first machine's 60 s watch of 5xx answers misses a third machine, a worker, and a websocket, a watch for each rule's `for` of 10 to 30 minutes per batch takes hours, and returning processes is safe only while every object the replaced code reads keeps its definition (codex 3; second round F1, F13) |

> | [new-5] | `zirbana rollback <environment> [--to <release>]` applies a retained manifest of that environment as an operation, the previous `released` one by default, from kept images or their archives, rebuilding nothing and changing no other environment and no source; it runs no task and reverses no structure, is refused where the live structure lacks an object the target's fingerprint held, keeps secrets and generated credentials current, and pins that environment's apps at the target, which each plan prints and which the first merge changing a pinned app there releases past; the workflow's `rollback` job runs it from a dispatch; replaces the first revision's [new-9] and amends decision [07] | A revert merge changes every environment's wanted state and need not rebuild identical images, and Vercel, Heroku, and Kamal select a retained release where none reverts source (codex 1) |

> | [new-6] | `entry` of a process row is an argument list whose first word is a file of app code or a program of its image, and `once: 'release'` or `once: 'seed'` makes a task: a container `<app>-<task>-<release>` with `ZIRBANA_RELEASE` and `ZIRBANA_ATTEMPT`, the new variables, no port, a 1 hour timeout, kept until the outcome, its exit status read from Docker on resume, rerun under a raised attempt only where its machine is gone, and one Job with no retry of its own under `'cluster'`; a task is at least once, and a seed runs once in each database the engine has just made; replaces the first revision's [new-8] and amends `shape-whole.md` [new-17] | A task can finish its effect before its outcome is written, Docker keeps a container's exit status until the container is removed, and each framework tool records a migration in its history table, so a rerun applies what is missing (codex 9) |

> | [new-7] | Each environment backs up into `<backend>-<environment>-backup` at the backend's `backup` vendor, or at the state vendor where its buckets are versioned under a default object lock, in its machines' location: a versioned bucket under a governance lock of the horizon plus 2 days, written by one key with no governance bypass, every object with `Content-MD5` or a checksum header, a lifecycle rule deleting a version a day after its lock ends; PostgreSQL by pgBackRest with `archive_timeout = 60s`, a daily full and `verify`, `repo-bundle`, `repo-block`, `process-max=4`, `expire` after each backup with `repo1-retention-full-type=time`, encrypted; Valkey by a daily `valkey-cli --rdb` as a user `-@all +replconf +sync +ping`; SeaweedFS by a resident `weed filer.backup` passing deletes; a hosted bucket by the maintenance job's daily copy; a hosted PostgreSQL by a daily `pg_dump -Fc` beside its vendor's own point in time; further targets are verified copies, never a second repository; the horizon is 7 days and `horizon` of the vendor value raises it; replaces the first revision's [new-12] and `shape-whole.md` [new-13], amending decisions [62], [178], and DESIGN 06.6 row [08] | pgBackRest rewrites `backup.info`, `archive.info`, and a set's manifest copy in place, so R2's locks, which refuse overwrite, fail it, while a versioned bucket under a governance lock took backups and expires and refused a locked version's deletion on SeaweedFS and on B2, and `--repo-target-time` restored from a tampered repository on both; B2 drops a `PUT` with no checksum on a locked bucket; a second repository's outage fills `pg_wal` (`run`; second round trial; codex 4, 6, 7; whole 1; second round F3, F8) |

> | [new-8] | Each member's driver reports its recovery interval, granularity, lag, newest generation, lock, verified copies, and newest tried restore, which `plan` prints per instance, and no backend-wide point in time is claimed; `zirbana restore <environment> <instance> --to <time>` restores an instance in place by `--delta`, `zirbana restore <environment> <app>.<key> --to <time>` restores one database through a side instance, under a hosted form the vendor's branch at that time, into a new database the engine makes with its own settings and grants, swapped by rename, the old kept; `--to` takes a time, `latest`, or a release; each restore stages, prints the structure fingerprint against the declaration, reconciles every named queue and relay transfer it crosses with another database or instance, lists the external sends it removed and the directory's users made after its time, and writes a record; replaces the first revision's [new-13] | WAL archives completed segments, two instances share no instant, `pg_dump` leaves cluster-wide objects out, the directory and the relay are instances of their own, and a database restored apart from the one it moved work to loses or repeats that work (codex 5, 11; whole 4; second round F4, F12) |

Row [new-9] leaves under decision [651], which reconciles a restore of one database as decision [569] states.

> | [new-10] | The maintenance job restores each instance's newest generation from the bucket alone by a plain restore, replays to the end of the archive, runs `pg_amcheck --install-missing --all --heapallindexed --checkunique`, and records it, on a hosted runner where the generation's size and WAL fit the free disk `df` reads, else on a machine of the environment's vendor and location made for it, sized from the generation and deleted after, never on a `github.runner()`; it alternates between targets and its download is priced; a major upgrade is refused without a tried restore since the last full, amending decision [59] | A standard runner holds 14 GB of disk, a runner daemon sits on the machine it would protect, and a plain restore fails on a tampered repository the day after, opening the issue within the lock (whole 7, `run`, second round F7, F17) |

> | [new-11] | `each: 'pull-request'` makes a copy per open pull request, project `<backend>.preview-<number>`, on that environment's machines: its own PostgreSQL and Valkey instances, a bucket of its own at the environment's object form removed with it, the environment's directory, relay, and telemetry with its own clients, labels `pr-<number>` under one wildcard certificate, mail through the environment's delivering form, and no backup; it is made at the first push, reconciled at each by the `preview` job, and removed at close or by `tend` after `expiring('3d', { renew: 'activity' })`; its database is its `structure` applied fresh, or its `once: 'release'` then `once: 'seed'` tasks; production rows reach none until a masking value exists; replaces the first revision's [new-10] and [new-11] as `shape-whole.md` [new-16] amends them | R2 holds no quota a shared bucket could bound a copy by, and two databases of one instance share disk, WAL, and restore point (whole section 04, `queue-model.md` section 05) |

> | [new-12] | The maintenance job applies nothing and keeps one issue per environment, opened at drift, replaced at each run, closed when clean, showing each drifted machine object, each `resource_drift` of `tofu plan -json -detailed-exitcode` apart from each `planned_change`, each structure statement, and each recovery age past its limit, a pin printed as a pin; amends decision [07] | OpenTofu exits 2 on a nonempty diff only under `-detailed-exitcode` (codex 12) |

> | [new-13] | `plan` prints each environment's committed cost and modeled cost apart, each modeled line naming its volume and each included allowance subtracted once per account, from a vendor's price API with the plan's own token where one answers, else dated prices in that vendor's module, and the hourly price of the last tried restore's machine | Six of ten companies track cost, no peer prices a small machine vendor or B2, and the first revision billed x64 minutes at the arm64 rate (codex 13) |

> | [new-14] | A source value takes `test`, an argument list defaulting to its base's convention, run by `zirbana ci check` in a container of the app's build stage with the host's network and the session socket, for each app whose paths a change touched; a build in CI exports its cache to the code host's cache service, `type=gha` version 2 under GitHub, and to the account registry with `mode=max` elsewhere; amends decision [358] | DESIGN 09.1 keeps every toolchain off the runner, and GitHub Free holds 10 GB of cache per repository evicted least recently used, where GHCR deletes nothing by itself |

Row [new-15] became decision [624] of `DESIGN.md` section 16 on 2026-11-25.

## [07]-[CHANGES]

### [07.1]-[SPECS]

| [INDEX] | [LINE]                                                                            | [CHANGE]                                                                                                                                       |
| :-----: | :-------------------------------------------------------------------------------- | :--------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | DESIGN decision [07] (DESIGN:1238), `BRIEF.md` section 04's "No delivery by hand" | "Merge applies, a rollback act selects a retained release, schedule checks drift, no hand deploy"                                              |
|  [02]   | `BRIEF.md` decision [24]                                                          | "One generated GitHub Actions file, a job per environment and per kind of effect"                                                              |
|  [03]   | `BRIEF.md` section 08                                                             | Rows "Undo a release: one act, nothing rebuilt" and "Restore a store to a time: one act, its losses named"                                     |
|  [04]   | `SHAPE.md` section 03.1, `:110`                                                   | `backup` of the backend names the backup vendor where the state vendor holds no versioned locked bucket                                        |
|  [05]   | `SHAPE.md` section 03.2 row [08], `:162`                                          | `backup` of an environment names a vendor that differs; a major upgrade waits on a tried restore                                               |
|  [06]   | `SHAPE.md` section 03.3, `:228`                                                   | `entry` an argument list, `once: 'release'` and `'seed'`, `test` beside `build`                                                                |
|  [07]   | `SHAPE.md` section 04                                                             | Rows `zirbana ci <job>`, `zirbana rollback <environment>`, `zirbana restore <environment> <name> --to <time>`                                  |
|  [08]   | `SHAPE.md` section 08, delivery diagram                                           | A job per environment, the manifest and operation, the maintenance job's tried restore                                                         |
|  [09]   | `SHAPE.md:863-865`                                                                | The file names environments and runners, each action by a pinned commit, and no `actions.lock`                                                 |
|  [10]   | DESIGN 09.3                                                                       | Order of section 05.2, every batch watched                                                                                                     |
|  [11]   | DESIGN 06.6 row [08], decisions [62], [178]                                       | Generations into a versioned bucket under a default lock, retention by time, `expire` on the machine                                           |
|  [12]   | DESIGN 13 steps 2 to 4, `:1131`                                                   | Operations recorded before change and resumed; a move derived from the diff, `instance(..., { move })` stating another method (decision [624]) |
|  [13]   | DESIGN 11 lifetime table                                                          | A preview copy: expiring, made by a pull request, removed at close                                                                             |
|  [14]   | `phase-07-plan.md` 04.13 [07], [08]                                               | The manifest and operation of [new-3] and [new-4] in place of the first revision's record                                                      |
|  [15]   | `phase-07-plan.md` 04.15 [02], [04]                                               | One machine key, the lock refusing destruction, `expire` after each backup, `repo1-retention-full-type=time`, bundling                         |
|  [16]   | `BRIEF.md:127`, section 08 rows [03], [04], [13], [18]                            | A move derived and shown by `plan`, `instance(..., { move })` stating its method where a consumer wants (decision [624])                       |

Contradictions this file meets and leaves to their owner:
- `shape-whole.md` [new-2] has CI reach machines by Tailscale SSH, and `phase-07-plan.md` [new-8] has CI reach them by SSH at their public address; delivery reads either
- `shape-whole.md` [new-13] puts the first backup target at the state vendor under a bucket lock, which R2's locks refuse to pgBackRest (section 05.5); [new-7] here replaces it
- Decision [620] records the state slot's choice inside the store it moves, a fault of the state slot and no delivery's
- `growth.md` [new-15] keeps the state store's locator outside the store

### [07.2]-[CODE]

Landed code each row reaches, read at `BASE`:
- `crates/document/src/environment.rs:56`: `backup: Option<Bucket>` becomes a vendor value on the backend and on an environment, and `Environment` gains `each`
- `crates/document/src/app.rs:186-197`: `Process.entry` becomes an argument list, `Process` gains `once`, refused beside `port`, and each source value gains `test`
- `crates/types/src/refusal.rs`: a `Field` variant for each new field a refusal names
- `crates/store/src/record.rs`: the bucket form of phase [07] S1 gains the record kinds of section 03.1, each under its own prefix
- Golden documents under `tests/fixtures` for each new field and for `entry` as a list, written before the decoders

## [08]-[PHASE]

Phase [08] of `STANDARD.md` section 06, "Delivery", takes this topic whole, and four pieces move into phase [07], whose slices no code holds yet:
- Phase [07] S1 takes the record kinds of section 03.1 under the store's bucket form
- Phase [07] S8 reads `entry` as a list
- Phase [07] S13 writes the manifest and the operation of [new-3] and [new-4], machine by machine with every batch watched, since it is the first apply that releases
- Phase [07] S15 takes [new-7]: the versioned locked target, checksummed writes, `expire` after each backup with retention by time, bundling, `archive_timeout`, and Valkey's backup user

| [INDEX] | [SLICE]                    | [GIVES]                                                                                              | [WAITS_ON]                                | [TRIAL]                                                       |
| :-----: | :------------------------- | :--------------------------------------------------------------------------------------------------- | :---------------------------------------- | :------------------------------------------------------------ |
|  [01]   | S1 `zirbana ci <job>`      | Event and job reading per host, plan comment, stale check                                            | Phase [07] S5                             | None                                                          |
|  [02]   | S2 Workflow                | The file of section 05.1 with pinned commits, by `generate`                                          | S1                                        | Section 05.9 row [03]                                         |
|  [03]   | S3 Artifacts and promotion | Artifacts record, archives in the backup bucket, staging's artifacts read                            | Phase [07] S9, S13                        | A production release reading staging's artifacts              |
|  [04]   | S4 Operations              | Ancestor check, resume from receipts, lock takeover                                                  | Phase [07] S13, S1                        | Section 05.9 row [02]; a release killed at each step, resumed |
|  [05]   | S5 Tasks and watch         | `once` tasks with their receipts, every batch watched over its rules                                 | S4, observation's alert rules             | Trial [22] with a rule fired on the second machine            |
|  [06]   | S6 Rollback                | `zirbana rollback`, the pin, the dispatch job                                                        | S3, S4                                    | A rollback from archives on a machine holding no image        |
|  [07]   | S7 Tests and cache         | `test` of a source, `type=gha` from `Control.Solve`                                                  | Phase [07] S8, S9, S1                     | Trial [25] on `ubuntu-latest`                                 |
|  [08]   | S8 Restore                 | Both restore acts, cutover, reconciliation by high-water, records, backup-age metrics and their rule | Phase [07] S15, decisions [569] and [651] | A share restored to a time with a queue to another app        |
|  [09]   | S9 Maintenance             | Drift issue, tried restores and their placement, expiry, recovery lines                              | S1, S8                                    | A tried restore on a machine made for it                      |
|  [10]   | S10 Cost                   | Committed and modeled cost per vendor                                                                | Phase [07] S4                             | None                                                          |
|  [11]   | S11 Previews               | `each`, copies, their buckets and instances, the wildcard certificate                                | S4, phase [07] S11 and S12                | Ten copies on one 4 GB stand-in, memory read                  |
|  [12]   | S12 Runner daemon          | `github.runner()` registered and kept                                                                | S2, phase [07] S6                         | A registered runner's idle memory                             |
|  [13]   | S13 Other code hosts       | Forgejo's and GitLab's files and events                                                              | S1, S2, phase [10]                        | One run of each on a throwaway project                        |

- S1, S8, and S10 run beside each other once their phase [07] slices land, S2 and S7 follow S1, and S3 to S6 follow S13 of phase [07] in order
- S8 waits on S15, with its reconciliation stated by decisions [569] and [651], and S11 on S4, since a copy is released by the same operation

## [09]-[SECOND_ROUND]

Three readings shaped this revision. Two reached the first revision: `behind/second-round-delivery.md` by codex (`overturn`) and `behind/second-round-shape-whole.md` by codex (`overturn` on release, recovery, and cross-database delivery). One fresh Opus reader took this revision and its purpose with none of its reasons, ran the backup form on a real B2 bucket, and returned `fix` with nineteen faults.

Faults of the two codex reports, each landed or refused with its fact:

| [INDEX] | [FAULT]                                              | [OUTCOME]                                                                                                                                         |
| :-----: | :--------------------------------------------------- | :------------------------------------------------------------------------------------------------------------------------------------------------ |
|  [01]   | codex 1: rollback by revert crosses environments     | Landed: a retained manifest per environment applied as an operation, a pin, [new-5]                                                               |
|  [02]   | codex 2: the code host's queue orders nothing        | Landed: the operation's lock, ancestor check, resume, and lock takeover, [new-3]                                                                  |
|  [03]   | codex 3: mixed state, one machine watched            | Landed: receipts per step, every batch watched, a bake, `stopped`, [new-3], [new-4]                                                               |
|  [04]   | codex 4: retention by count, expiry on backup        | Landed: `repo1-retention-full-type=time`; expiry stays on the machine by the third reading's F8                                                   |
|  [05]   | codex 5: one restore is no backend's recovery        | Landed: each member's recovery contract, no backend-wide instant, `archive_timeout`, [new-8]                                                      |
|  [06]   | codex 6: a copied repository is no generation        | Landed: copies count once verified by `--repo=2 verify`, tried restores alternate, [new-7]                                                        |
|  [07]   | codex 7: B2 lock trial unsettled, R2 has no versions | Landed: R2 holds state, B2 backups, by trial-04 and this file's runs                                                                              |
|  [08]   | codex 8: one job cannot serve every effect           | Landed: a job per effect and per environment, [new-1]                                                                                             |
|  [09]   | codex 9: `once` promises exactly once                | Landed: a task's container, receipt, rerun, and at-least-once contract, [new-6]                                                                   |
|  [10]   | codex 10: grown sketch breaks placement; previews    | Landed: `place` with `replicas`, a bucket per copy, shared directory and relay, [new-11]                                                          |
|  [11]   | codex 11: restore names no environment or member     | Landed: restore names environment, target, and time, stages, and re-derives settings, [new-8]                                                     |
|  [12]   | codex 12: drift's exit status                        | Landed: `-detailed-exitcode`, drift apart from planned change, [new-12]                                                                           |
|  [13]   | codex 13: x64 minutes at the arm64 rate              | Landed: committed and modeled cost, x64 throughout, [new-13]                                                                                      |
|  [14]   | codex 14: delivery restates derived values           | Landed: delivery states `backup` alone, where the state vendor cannot hold generations                                                            |
|  [15]   | whole 1: bucket locks refuse overwrite               | Landed: versioned bucket under a governance lock in place of R2's lock, [new-7]                                                                   |
|  [16]   | whole 2: the state store's locator                   | Refused here: a fault of the state slot of decision [620], which `growth.md` [new-15] answers and no delivery row moves                           |
|  [17]   | whole 3: rollback and the code host's queue          | Landed as codex 1 and 2                                                                                                                           |
|  [18]   | whole 4: one database restored breaks the queue      | Landed: reconciliation from the sender's archive and kept origin ids, [new-8], [new-9], replaced by decision [651]'s reconciliation by high-water |
|  [19]   | whole 7: recovery capacity                           | Landed: a machine made for a restore that a runner's 14 GB cannot hold, [new-10]                                                                  |
|  [20]   | whole 8: one job, one runner                         | Landed as codex 8                                                                                                                                 |
|  [21]   | whole section 04: a preview's object ownership       | Landed: a bucket per copy, removed with it                                                                                                        |

Faults of the third reading, each landed, with its run where it ran one:

| [INDEX] | [FAULT]                                                            | [LANDED_AS]                                                                                 |
| :-----: | :----------------------------------------------------------------- | :------------------------------------------------------------------------------------------ |
|  [01]   | F1: a watch per rule's `for` takes hours; rules select no instance | `service.version` per release, 60 s sampled watch, a bake the relay guards, [new-4]         |
|  [02]   | F2: artifacts chained environment to environment                   | Every later environment reads the first's artifacts and reverts alone, [new-2]              |
|  [03]   | F3: B2 drops an unchecksummed `PUT` on a locked bucket             | Every write carries `Content-MD5` or a checksum, [new-7]                                    |
|  [04]   | F4: an instance restore still crosses the relay                    | Instance restores reconcile as database restores, the directory's new users listed, [new-8] |
|  [05]   | F5: archives in one bucket, manifests unbounded                    | Archives per environment, the last 5 or the horizon kept, [new-2]                           |
|  [06]   | F6: a shallow clone holds no ancestry                              | GitHub's compare through the App, [new-3]                                                   |
|  [07]   | F7: staging's tried restore on its own machine                     | Maintenance always hosted or on a machine made for it, [new-1], [new-10]                    |
|  [08]   | F8: expiry split from backup for a key no longer used              | `expire` after each backup on the machine, [new-7]                                          |
|  [09]   | F9: a public repository's schedule stops                           | The relay enables it again, the backup-age alert reads the tried restore, [new-1]           |
|  [10]   | F10: `gh actions-lock` on a person's computer                      | Commits the catalog pins, no lockfile, [new-1]                                              |
|  [11]   | F11: decision [07] miscited                                        | DESIGN decision [07] and the BRIEF goal, section 07.1 row [01]                              |
|  [12]   | F12: a hosted form loses one-database restore                      | The vendor's branch as side instance, a daily dump generation, [new-7], [new-8]             |
|  [13]   | F13: an object list misses a type change                           | Definition hashes, a modified object making the replaced manifest not returnable, [new-4]   |
|  [14]   | F14: no role can write a transfer log                              | The sender's archive by a sender-side function, [new-9], which leaves under decision [651]  |
|  [15]   | F15: pgBackRest's MD5 and `restore_command` misread                | Both lines leave; `restore_command` carries `--repo-target-time` on B2                      |
|  [16]   | F16: GitHub Free includes $12, not minutes                         | Cost table subtracts $12                                                                    |
|  [17]   | F17: B2 egress and a seventh sign-up                               | Priced download, seventh sign-up and console step stated                                    |
|  [18]   | F18: the rollback job has no concurrency group                     | `zirbana-<environment>` group                                                               |
|  [19]   | F19: staging lacks its `label`                                     | `label: 'staging'` in section 02.2                                                          |

Runs of the third reading on a B2 bucket under a one-day governance lock with a key lacking `bypassGovernance`: an unbundled full of 973 files took 634 s and 708 s, `expire` hid 987 objects, a locked version's `DELETE` answered 403 with and without the bypass header, a plain restore of a tampered repository aborted, and `--repo-target-time` restored it in 234 s, the server open in 5.4 s with every row before the target and none after; bundled with `process-max=4` a full took 27.7 s over multipart uploads and its restore 58 s; pgschema v1.15.0 and v2.0.0 refuse 19 with and without `--plan-host`. Its bucket stays locked on the owner's account until about 2026-11-26 07:25 UTC, its key deleted.

What stood under all three: one generated workflow and one engine entry, member-native backup tools, framework-owned migrations as tasks, previews as an environment with `each`, and scheduled drift reporting. The third reading read this file before section 05.10 took the owner's words of 2026-11-25 on moves, so that section had no second round.

## [10]-[UNVERIFIED]

- Unverified: why the versioned bucket's backups ran four times faster than the plain one's, settled by the same script with the order of the two buckets swapped
- Unverified: YAML anchors and an expression yielding a label list in `runs-on`, settled by section 05.9 row [03]
- Unverified: whether pgschema plans a renamed column as a rename, settled by `pgschema plan` on 18 against a renamed column
- Unverified: Neon's branch at a timestamp, settled by `POST /projects/{id}/branches` with `parent_timestamp` on a free project
- Unverified: whether an `expire` racing a backup on a second host loses its `backup.info` write, settled by `expire` in a loop on a second container through 20 backups
- Unverified: that B2's refusal of a `PUT` with no checksum comes from the lock, inferred from trial-04's plain `PUT` on an unlocked bucket, settled by the probe on two buckets of one account
- Unverified: a registered runner's idle memory, settled by one runner daemon on a throwaway repository
- Unverified: Flyway against a 19.0 server, settled by its migrate command against `postgres:19`, where Prisma, Drizzle, Alembic, and EF Core ran
- Unverified: a reconciling restore across two databases, settled by section 08 slice S8's trial over decision [569]'s reopening by high-water
