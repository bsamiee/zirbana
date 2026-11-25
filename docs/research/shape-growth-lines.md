# [SHAPE_GROWTH_LINES]

Each line of `SHAPE.md` sections 03.1, 03.2, and 03.5 that makes a company state one fact twice, or edit an app row or an environment's rows about apps, as it grows from one machine to several, to a cluster, to a region, or to a vendor's form, shown by a worked case of a company of `coverage.md` section 01 written before and after, held against `BRIEF.md` decision [70]. It confirms `coverage.md` section 05, `growth.md`, and `shape-whole.md` where they hold, cites each by row and repeats none of their detail, and adds the lines and faults they leave, including two in their own drafted forms. Specs, research, code, and tests were read at `BASE` `a014a77` on 2026-11-25, where `SHAPE.md` sections 03.1 to 03.5 differ from `growth.md`'s `BASE` `1dd4670` only in the machine vendor's name, so its line list holds with the numbers below. No `growth.md` or `shape-whole.md` row is in `DESIGN.md` at `BASE`, and `STANDARD.md:237` row [194] stays open. Peers were read at their newest release that day: Aspire v17.0.0 (`microsoft/aspire`, 2026-11-18), Uncloud v0.22.0 (2026-11-06), Kamal v2.12.0, and Radius v0.62.0 (2026-10-27). `SHAPE:N` is a line of `docs/SHAPE.md` at `BASE`. This file decides nothing.

## [01]-[LINES]

Every line of the three sections that a growth step edits, refuses, or duplicates, with the drafted row that removes it:

| [INDEX] | [LINE]                 | [GROWTH]         | [WHAT_THE_COMPANY_WRITES]                                                              | [REMOVED_BY]                                                    |
| :-----: | :--------------------- | :--------------- | :------------------------------------------------------------------------------------- | :-------------------------------------------------------------- |
|  [01]   | SHAPE:104-105, 346     | Several machines | `network` in `account`, absent before                                                  | `shape-whole.md` [new-2]                                        |
|  [02]   | SHAPE:119, 132, 339    | Several machines | `on` of the environment, implied before                                                | `shape-whole.md` [new-4], `growth.md` [new-1]                   |
|  [03]   | SHAPE:345              | Several machines | Nothing serves a routed process on two machines                                        | `growth.md` [new-5], [new-6]                                    |
|  [04]   | SHAPE:347              | Cluster          | `on` removed, which row [02] made required                                             | As row [02]                                                     |
|  [05]   | SHAPE:135, 349-350     | Cluster          | `servers`, refused absent with several machines                                        | `growth.md` [new-7]                                             |
|  [06]   | SHAPE:112              | Cluster          | `registry` in `account`                                                                | `growth.md` [new-8]                                             |
|  [07]   | SHAPE:341, 348         | Cluster          | No edit, while each `on` turns into a node constraint                                  | `shape-whole.md` [new-4]                                        |
|  [08]   | SHAPE:158              | Cluster          | Contradicted: `replicas` (SHAPE:229) and `keep` (SHAPE:286) of app rows change         | `shape-whole.md` [new-4], [new-17]                              |
|  [09]   | SHAPE:120, 133, 159    | Vendor           | `hosting` beside `forms`, two statements of one choice                                 | `growth.md` [new-16]                                            |
|  [10]   | SHAPE:159-160          | Vendor, region   | `forms` in an environment no edit touched, when another names a vendor (section 02 F1) | Section 04 [new-1] here, amending `shape-whole.md` [new-1]      |
|  [11]   | SHAPE:125, 153         | Vendor           | `major` deleted, which decision [172] refuses at a vendor that serves it (F2)          | Section 04 [new-2] here, amending `growth.md` [new-11]          |
|  [12]   | SHAPE:125, 351         | Vendor, machine  | `on` of the instance deleted (decision [172]); a move with no shape                    | `shape-whole.md` [new-4], [new-5]                               |
|  [13]   | SHAPE:86, 110, 122     | Any              | Object storage's vendor stated in `store` and again in each environment's `forms`      | `shape-whole.md` [new-1]                                        |
|  [14]   | SHAPE:88, 323, 352     | Any              | The zone in `zones` and again in every `route(zone, ...)`                              | `shape-whole.md` [new-14]                                       |
|  [15]   | SHAPE:354-355          | Region           | Every derived route of every environment, when one environment adds a second zone (F4) | Section 04 [new-3] here, amending `shape-whole.md` [new-14]     |
|  [16]   | SHAPE:122, 124, 143    | Region           | `forms`, `backup`, and `set` rows restated in a second environment                     | `shape-whole.md` [new-1], [new-13]; values compose (section 03) |
|  [17]   | `growth.md` section 02 | Several machines | Machine count stated twice, in `machines` and `replicas` (F3)                          | Section 04 [new-4] here, amending decision [527]                |

Lines that grow by one appended value and stand, since `BRIEF.md` section 08 row [12] counts them as the one machine row: SHAPE:94 and 118, where a machine joins `machines`; SHAPE:102, a machine row per machine.

## [02]-[FINDINGS]

- F1, fault: SHAPE:159-160 and decisions [110] and [170] resolve a category under `hosting: 'vendor'` to "the one vendor of this backend", and `crates/resolver/src/parts.rs:87-95` gathers those vendors from `account.store`, `account.zones`, and every environment's `backup` and `forms`, so a form or backup bucket stated in staging refuses production's `bucket()` as `By::Vendors` with no row of production changed; `tests/src/placement.rs:650-660` pins that case. `crates/resolver/src/lib.rs:65-69` maps Backblaze to object storage, so SHAPE's own sketch (`store: cloudflare.r2`, SHAPE:86; `backup: backblaze.b2`, SHAPE:124) refuses every bucket under `hosting: 'vendor'`, against decision [556], where B2 serves no app's bucket. `shape-whole.md` [new-1] keeps the fault for the state slot ("else the one vendor of the backend offering object storage, two such vendors refused at check"). Aspire v17.0.0 shows what it costs: one compute environment is every resource's implied target, and a second one makes each unbound resource an error until `WithComputeEnvironment` is called on it (`src/Aspire.Hosting/Pipelines/DistributedApplicationPipeline.cs:338-363`). Radius v0.62.0 looks a recipe up only in the environment's own `Recipes[type][name]` (`pkg/recipes/configloader/environment.go:318-332`), so nothing outside the environment changes what it resolves to
- F2, fault: decision [172] refuses `major` on a hosted form, and `parts.rs:105` refuses it there as `By::Form`. A company holding 19 as SHAPE:125 does must delete the hold to move to `neon.postgres()`, though Neon serves 19.0, and its major then follows the vendor's default unheld. `growth.md` section 03.6 says only a major the vendor does not serve is refused, and its [new-11] says it amends [172] without stating how
- F3, decision: the grown sketches put three machines in `machines` and `replicas: 3` in `place` (`growth.md` section 02, `shape-whole.md:103-106`), so a fourth machine edits both. Uncloud v0.22.0 runs a `global` service as one container on each eligible machine (`pkg/api/service.go:22`, `pkg/client/deploy/strategy.go:233-258`), and Kamal v2.12.0 runs a role once on each host its `servers` list holds (`lib/kamal/configuration/docs/servers.yml:1-10`), so in both the count comes from the machine list alone
- F4, decision: SHAPE:354 derives a route while "the account has one zone", and decision [161] checks routes against `account.zones`. `shape-whole.md` [new-14] moves `zone` onto the environment but does not say which zone derivation reads, so a second zone added for one region (`tally.eu`) still removes the derived routes of every other environment
- F5, owner: an environment that spans regions for reach rewrites its zone value to `{ proxy: true }` (`growth.md` section 02 row [05]), one value where `BRIEF.md` section 08 row [18] allows one; section 03 lists the options

## [03]-[WORKED_CASES]

Each company's lines at `BASE`, before and after the step:

| [INDEX] | [COMPANY]                | [STEP]                                   | [BEFORE]                                             | [AFTER]                                                                                                                               |
| :-----: | :----------------------- | :--------------------------------------- | :--------------------------------------------------- | :------------------------------------------------------------------------------------------------------------------------------------ |
|  [01]   | Shop (01.9)              | Worker split off, web on two for a sale  | `machines: [web]`                                    | `machines: [web, box]`, `on: web`, `account.network`, `place(shop.processes.worker, box)`; a second web copy refused                  |
|  [02]   | Device fleet (01.5)      | A country's cluster                      | `machines: [a, b, c]`, `on: a`                       | `on` removed, `scheduling: 'cluster'`, `servers: [a]`, `account.registry`, `on` on each daemon, expiring containers rewritten         |
|  [03]   | Mobile backend (01.8)    | PostgreSQL at a vendor                   | `instance(postgres, 'main', { on: box, major: 19 })` | Refused by decision [450]; under the drafts, `forms: [neon.postgres()]` with `on` and `major` deleted by decision [172]               |
|  [04]   | Tenant SaaS (01.2)       | EU environment on `tally.eu`, B2 backups | Production with derived routes, `hosting: 'vendor'`  | `tally.eu` in `zones` removes production's derived routes (F4); EU's `backup: backblaze.b2(...)` refuses production's `bucket()` (F1) |
|  [05]   | Marketplace (01.1)       | Three machines to five                   | `['one', 'two', 'three'].map(box)`, `replicas: 3`    | Both values edited (F3)                                                                                                               |
|  [06]   | Analytics product (01.7) | A second region for reach                | `cloudflare.zone('<domain>')`                        | A machine row, and the zone rewritten as `{ proxy: true }` (F5)                                                                       |

Row [04]'s restated `set` rows are values, and are not a field the shape lacks: `shape-whole.md:96-97` exports `zone` and `routes` from one file and imports them into another, and SHAPE rule [01] keeps each such value shareable in every declaring language, so no `extends` field enters.

Options for F5, since only the owner holds this choice of traffic path:
- DNS only by default, as `shape-whole.md` section 02.7 row [08] has it: costs one edited value at the region step, and DNS gives clients no preference for the nearer location
- A Tunnel by default where the zone is Cloudflare's: no edit at the region step, but every request passes Cloudflare's proxy with TLS ended there, and a request body over 100 MB on the Free and Pro plans is answered 413 (`developers.cloudflare.com/workers/platform/limits/`, read 2026-11-25), which breaks a media pipeline's uploads to its own process, while presigned uploads straight to R2 are unaffected
- A Tunnel derived once machines span locations: `growth.md` section 09 fault [10] refused it, since the traffic path would change with no line naming it

## [04]-[DRAFTED_TEXT]

Text for the directing session, each amending the row it names:

> [new-1] A category's form is a value of `forms` of the environment, else of the backend, else its member's self-hosted form; no resolution reads which vendors the document names, `hosting` and decision [170] leave, and a backend with machines states its object storage form in `forms` with its first machine, as it states `network`, so that form holds stored state and each environment's first backup target; amends `shape-whole.md` [new-1], replacing its "else the one vendor of the backend offering object storage", and replaces decisions [110] and [170]

> [new-2] A hosted form takes `major` of its instance and serves that major where its vendor serves it, and refuses it as a conflict of fact naming the majors the vendor serves; `keep` of an instance leaves under `shape-whole.md` [new-17] and `on` under its [new-4]; replaces decision [172] and states the amendment `growth.md` [new-11] names

> [new-3] A route is derived for each app with one process holding a port, under its environment's own `zone`, so a zone of another environment changes no derivation; decision [161] checks a route against its environment's zone; amends `shape-whole.md` [new-14] and SHAPE:354

> [new-4] A `place` row that states neither `on` nor `replicas` runs one copy of its thing on every machine of the environment, one per node under `'cluster'` as a DaemonSet, so a machine row adds a copy with no edit, and `on` narrows the machines that count; amends decision [527], `growth.md` [new-1], and `shape-whole.md` [new-4], and `shape-whole.md` section 02.2 writes `place(api.processes.web)`

## [05]-[RECOMMENDATION]

Land `shape-whole.md` [new-1], [new-2], [new-4], [new-5], [new-14], and [new-17] and `growth.md` [new-1] and [new-5] to [new-16] with section 04's four amendments, and correct SHAPE:158 with them; the root then changes with growth only by a machine row or a `forms` value, and an environment's rows about apps never change.

Caveats:
- [new-1] makes a company with machines state an object storage form on day one, one line Tally's sketch already has (`shape-whole.md:27`)
- [new-4]'s row with no options reads like it does nothing; a DaemonSet follows a node that joins by itself, where a Deployment sized to the node count waits for the next apply
- [new-2] relies on each vendor's list of the majors it serves, read by its provider at plan time

Alternatives, and what each loses:
- Keep the single-vendor rule and refuse two candidates naming both, as Aspire does: adding a vendor anywhere keeps editing other environments
- Keep `replicas` required on `place`: every added machine edits the count
- Keep `major` refused at vendors: every move to a vendor loses the hold

## [06]-[UNVERIFIED]

- Unverified: the F1 refusal on the SHAPE sketch's own pair (R2 store, B2 backup), read in source and in `tests/src/placement.rs:640` but not run; `.claude/tools/check.sh <name> -p zirbana-tests -- tests/src/placement.rs` with a case holding `store` R2 and `backup` B2 settles it
- Unverified: that a Cloudflare Tunnel's traffic takes the same upload cap as a proxied record; Cloudflare's Tunnel limits page settles it
- Unverified: Nomad's `system` jobs and Swarm's `global` mode, which are not read at source here; `hashicorp/nomad` v2.1.1 `scheduler/` and `moby/swarmkit` settle them
