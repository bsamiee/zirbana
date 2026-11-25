# [STALE_FORMS]

Lines of landed code, tests, goldens, generated packages, and the plan and research files an unstarted slice reads that still state a form `DESIGN.md` decisions [549] to [597] and [620] to [638] or `BRIEF.md` decisions [69] to [72] replaced or amended. Code was read at `HEAD` `e45d588` on 2026-11-25, and plan and research files in the working tree that day, sections 02 and 03 by two second readers whose rows were spot-checked at five lines. No rows [598] to [619] exist.

## [01]-[CODE]

Rows group by consumer set, each path at `e45d588`.

### [01.1]-[CATALOG]

| [INDEX] | [LINE]                                        | [DECISION]   | [STALE]                                                      | [NOW]                                                           |
| :-----: | :-------------------------------------------- | :----------: | :----------------------------------------------------------- | :-------------------------------------------------------------- |
|  [01]   | `crates/catalog/src/lib.rs:128`               |    [572]     | `Category::Stream => ((category, Member::Valkey), ...)`      | Stream is a database of its own on the PostgreSQL instance      |
|  [02]   | `crates/catalog/src/lib.rs:127`, `:110-113`   | [560], [111] | Queue limit `Some(47)`, "pgmq refuses a queue name past 47"  | Queue name is a column value under a share name's own limit     |
|  [03]   | `crates/catalog/src/lib.rs:113`, `:242-243`   |    [559]     | Role per named queue's request (decision [282])              | Login role only for a sender holding no PostgreSQL request      |
|  [04]   | `crates/catalog/src/lib.rs:292-298`           | [568], [572] | `KeyValue` and `Stream` rows on `stream::valkey::machine`    | One Valkey server per `kv()` request, no stream row             |
|  [05]   | `crates/catalog/src/stream/valkey.rs:1-14`    | [568], [572] | Stream member file, `--maxmemory 1gb` fixed                  | `maxmemory` drawn from the machine, file holds `kv()` alone     |
|  [06]   | `crates/catalog/src/lib.rs:34`, `:194`        | [568], [572] | "a stream's server settings", "Valkey's serves ... a stream" | Valkey serves cache and `kv()` alone                            |
|  [07]   | `crates/catalog/src/valkey.rs:1`              |    [572]     | "member of the cache, key-value, and stream categories"      | Cache and key-value                                             |
|  [08]   | `crates/catalog/src/lib.rs:118-122`           |    [628]     | Property lists without `TLS`, database without `READ_URL`    | Every category holds `TLS`, every PostgreSQL need `READ_URL`    |
|  [09]   | `crates/catalog/src/postgres.Dockerfile:8,19` |    [560]     | pg_partman 5.5.1 in the image, `postgres.extensions:26`      | Decision text says it leaves the image, see section 04 [02]     |
|  [10]   | `tests/src/members.rs:2`, `:111`, `:182-187`  | [568], [572] | Valkey stream case, `1gb` for stream and `kv()`              | No stream case, `kv()` bound from the machine                   |
|  [11]   | `tests/src/catalog.rs:187-206`, `:214-224`    | [559], [572] | `ShareKind::Queue` shares on the instance, stream on Valkey  | Queue lives in its home database, stream on PostgreSQL          |
|  [12]   | `tests/src/catalog.rs:248-254`                |    [559]     | Queue alone derives an instance holding a queue share        | Receiver with no PostgreSQL request takes a database of its own |
|  [13]   | `tests/src/catalog.rs:258-291`, `:330-368`    | [560], [111] | `By::Limit(47)` cases, stream share past 63 on Valkey        | Share name's own limit                                          |
|  [14]   | `tests/src/catalog.rs:414-425`, `:477`        | [559], [572] | Generated placement: stream on Valkey, queue limit 47        | As rows [11] and [13]                                           |
|  [15]   | `tests/src/document.rs:142-143`               | [560], [111] | `uploads` refused past 47                                    | As row [13]                                                     |

### [01.2]-[QUEUE_HOMES]

Decision [559] makes one app the receiver through `receive(<queue>)` and refuses a named queue with no or two receivers at check, so every golden that passes a named queue between apps is refused as written.

| [INDEX] | [LINE]                                                                         | [DECISION]   | [STALE]                                                         | [NOW]                                            |
| :-----: | :----------------------------------------------------------------------------- | :----------: | :-------------------------------------------------------------- | :----------------------------------------------- |
|  [01]   | `crates/document/src/app.rs:91`, `:110`                                        |    [559]     | "every app that passes it shares"                               | One receiver, every other app a sender           |
|  [02]   | `crates/document/src/app.rs` `Request`, `Queue`                                |    [559]     | No `receive(<queue>)`, no `queue({ database })`                 | Both forms, refused at check as [559] lists      |
|  [03]   | `crates/document/src/environment.rs:172-201`, `:368`                           | [153], [559] | `Serve::Shared` names a queue                                   | `serves` names a stream's value, never a queue's |
|  [04]   | `crates/resolver/src/parts.rs:205-208`, `:243-244`, `lib.rs:72`                | [559], [560] | Queue share on the instance, role "which pgmq holds shorter"    | Queue in its home database, no share of its own  |
|  [05]   | `crates/resolver/src/parts.rs:241`                                             |    [568]     | `Cache \| Kv => ShareKind::Prefix`, one instance for all `kv()` | Each `kv()` request on a server of its own       |
|  [06]   | `crates/resolver/src/parts.rs:242`, `:164`                                     |    [572]     | Stream share on the stream category's Valkey instance           | Stream database on the PostgreSQL instance       |
|  [07]   | `tests/fixtures/environment-production/backend.ts:31`, `document.json:37`      | [153], [511] | `instance(postgres, 'jobs', { serves: [resize, uploads] })`     | A queue's home is no placement                   |
|  [08]   | `tests/fixtures/{portfolio,needs-full,queue-retention,environment-production}` |    [559]     | Named `uploads` and `thumbs` with no `receive`                  | One app holds `receive(uploads)`                 |
|  [09]   | `tests/src/placement.rs:185-219`, `:505`, `:515`, `:756-765`, `:806-818`       | [559], [511] | Queue placed by `serves`, decisions [153] and [371]             | As row [07]                                      |
|  [10]   | `tests/src/environments.rs:154`, `:355-359`                                    |    [153]     | `Serve::Shared` decode cases                                    | Stream serve cases                               |
|  [11]   | `tests/src/apps.rs:470-498`                                                    |    [559]     | Named queue in two and three apps, no receiver                  | Refused at check unless one app receives         |
|  [12]   | `crates/cli/tests/emit.rs:748`                                                 |    [564]     | `ZIRBANA_JOBS_URL` names database `queue`                       | Receiver's own database, `ingest_db`             |

### [01.3]-[ROOT]

Decisions [620] to [638] reshape the root: `account`, `hosting`, `servers`, `on` of everything but a `place` row, `replicas` and most of `keep` of a process, and `keep` of an instance leave.

| [INDEX] | [LINE]                                                                                                                                         | [DECISION]          | [STALE]                                                             | [NOW]                                                        |
| :-----: | :--------------------------------------------------------------------------------------------------------------------------------------------- | :-----------------: | :------------------------------------------------------------------ | :----------------------------------------------------------- |
|  [01]   | `crates/document/src/document.rs:46`, `account.rs:17-100`                                                                                      |     [620], [621]    | `account` with `repository`, `zones`, `network`, `secrets`, `store` | `network` and `forms` of the backend, slots derived          |
|  [02]   | `crates/document/src/environment.rs:37-41`, `types/src/refusal.rs:173`, `:225`                                                                 |        [631]        | `hosting`, `Field::Hosting`, `By::NoVendor`                         | `forms` of backend and environment, `on` of a `place` row    |
|  [03]   | `crates/resolver/src/parts.rs:69-97`                                                                                                           |     [620], [631]    | Resolution reads the vendors the document names                     | Environment `forms`, else backend `forms`, else self-hosted  |
|  [04]   | `crates/document/src/environment.rs:45-47`, `refusal.rs:163`, `:211`                                                                           |        [637]        | `servers`, `Field::Servers`, `By::Unclustered`                      | Servers derived from location                                |
|  [05]   | `crates/document/src/environment.rs:38`, `:146`, `local.rs:85`, `:137`                                                                         |        [623]        | `on` of environment, instance, container, daemon                    | `place(thing, { on, replicas })` alone                       |
|  [06]   | `crates/document/src/environment.rs:214-226`                                                                                                   |        [623]        | `place(process, machine)`                                           | `place(thing, { on, replicas })`, every machine when bare    |
|  [07]   | `crates/document/src/environment.rs:152-155`, `resolver/src/parts.rs:105`, `:109`                                                              |     [629], [638]    | `keep` of an instance                                               | Member holds it                                              |
|  [08]   | `crates/document/src/app.rs:196`, `:200`, `:204`, `refusal.rs:185`                                                                             |        [629]        | `entry` a string, `replicas`, full `keep` on a process              | `entry` an argument list, `keep` of `ready` and `stop`       |
|  [09]   | `crates/document/src/environment.rs:229-235`                                                                                                   |        [627]        | `route(zone, target)`                                               | `route(target, { zone })`, `zone` a field of the environment |
|  [10]   | `crates/resolver/src/secrets.rs:24`, `:46`, `crates/cli/src/commands/plan.rs:55`                                                               |     [620], [622]    | Store and secrets read from `account`                               | Age records in the state bucket unless `forms` names Doppler |
|  [11]   | `crates/document/src/account.rs:84-100`, `types/src/refusal.rs:292-296`, `resolver/src/lib.rs:67`                                              |        [556]        | `backblaze.b2` as store and as an app bucket form                   | B2 a backup bucket alone                                     |
|  [12]   | `tests/fixtures/environment-{production,fleet,owned}`, `vendors-{bare,full}`                                                                   |     [556], [620]    | `account.store: backblaze.b2(...)`, `forms: [backblaze.b2()]`       | Backend `forms` holding `cloudflare.r2`                      |
|  [13]   | Same fixtures, `environment-production/backend.ts:28-29`, `environment-fleet/backend.ts:14-16`                                                 | [623], [631], [637] | `on`, `hosting`, `servers`                                          | As rows [02] to [05]                                         |
|  [14]   | `tests/fixtures/portfolio/backend.ts:24-27`, `document.json:23-32`                                                                             |        [629]        | `replicas: 2`, `start`, `restart`, `attempts`                       | `place` rows, `ready` and `stop` alone                       |
|  [15]   | `crates/cli/tests/plan.rs:24`                                                                                                                  |     [556], [620]    | `account: { secrets, store: backblaze.b2 }`                         | Backend `forms`                                              |
|  [16]   | `tests/src/placement.rs:170-177`, `:612-650`                                                                                                   |     [631], [70]     | `hosting: 'vendor'` refusals by `By::NoVendor`                      | No `hosting`, refusals of a missing form leave               |
|  [17]   | `packages/javascript/zirbana/src/generated/zirbana.ts`, `packages/python/zirbana/python/zirbana/_generated/__init__.py`, `zirbana.schema.json` |      All above      | Generated from the document crate                                   | Regenerated with it                                          |

### [01.4]-[WRITERS]

| [INDEX] | [LINE]                                                             | [DECISION]   | [STALE]                                                        | [NOW]                                         |
| :-----: | :----------------------------------------------------------------- | :----------: | :------------------------------------------------------------- | :-------------------------------------------- |
|  [01]   | `tests/fixtures/portfolio/resources.ts:66`, `:99`, `server.ts:8`   | [376], [564] | Stream store word `"valkey"`                                   | `"postgres"` for queue and stream             |
|  [02]   | `tests/fixtures/portfolio/resources.py:29`, `:114`, `server.py:11` | [376], [564] | As row [01]                                                    | As row [01]                                   |
|  [03]   | `tests/fixtures/portfolio/Zirbana.g.cs:51`, `:143`                 | [498], [564] | `"valkey"`, `StreamValues` with no `ConnectionString` or tuple | Both, as `QueueValues` holds them             |
|  [04]   | `crates/codegen/src/csharp.rs:129-131`, `:148`                     | [498], [564] | `Category::Stream => (&[], false)`                             | Stream takes `QUEUE`'s members and `Keywords` |
|  [05]   | `tests/fixtures/portfolio/backend/mod.rs:23`                       |    [564]     | Rust writer's stream store `"valkey"`                          | `"postgres"`                                  |

Rows [01] to [05] follow from catalog row [01]: each writer prints the member `interface(Category::Stream)` names.

### [01.5]-[PLANNER_AND_DRIVERS]

| [INDEX] | [LINE]                                                                                                            | [DECISION]   | [STALE]                                          | [NOW]                                                                        |
| :-----: | :---------------------------------------------------------------------------------------------------------------- | :----------: | :----------------------------------------------- | :--------------------------------------------------------------------------- |
|  [01]   | `crates/planner/src/docker.rs:463-464`, `probe.rs:29`                                                             | [581], [211] | `local` log driver, no options                   | `json-file` with `max-size`, `max-file`, `tag`, and `labels`                 |
|  [02]   | `tests/src/docker.rs:74`, `:81`, `:156`, `:308`, `:331`, `:547`, `tests/src/parts.rs:189`, `:252`, `:302`, `:345` |    [581]     | Hashes over `"Type":"local"` bodies              | Every create body and hash changes                                           |
|  [03]   | `tests/src/docker.rs:401-402`                                                                                     |    [581]     | `json-file` as a drifted driver                  | `json-file` is the engine's own                                              |
|  [04]   | `live-tests/tests/plan_sees_a_hand_change.rs:124`                                                                 |    [581]     | `--log-driver local`                             | As row [01]                                                                  |
|  [05]   | `crates/drivers/src/git.rs:193`, `:207-209`                                                                       |    [578]     | Port drawn per command                           | One port per repository across commands                                      |
|  [06]   | `crates/planner/src/share.rs` `Step::CreateRole`                                                                  |    [566]     | Runtime role with no bounds                      | `idle_in_transaction_session_timeout`, `CONNECTION LIMIT`, `temp_file_limit` |
|  [07]   | `tests/ahead/s2/spellings.rs:31`, `:180`, `:200`, `:329`                                                          | [568], [572] | `valkey-key-value` one instance, `valkey-stream` | One instance per `kv()`, stream database on PostgreSQL                       |
|  [08]   | `tests/ahead/s2/spellings.rs:233`, `:274`                                                                         | [560], [111] | pgmq refuses `--`, `By::Limit(47)`               | No pgmq rule on a queue's spelling                                           |

## [02]-[PLAN_FILES]

Lines a coming slice builds from, grouped by file and slice:

| [INDEX] | [FILE]               | [LINES]                                                                                                             | [DECISION]                                               | [NOW]                                                                |
| :-----: | :------------------- | :------------------------------------------------------------------------------------------------------------------ | :------------------------------------------------------: | :------------------------------------------------------------------- |
|  [01]   | `phase-06-plan.md`   | `:19-21`, `:28`, `:66`, `:247`, `:259`, `:262`, `:267`, `:274`, `:394`, `:447`, `:458-463`                          |                       [560], [570]                       | No pgmq, no preloaded worker, work schema in each home               |
|  [02]   | `phase-06-plan.md`   | `:102`, `:106`, `:513`                                                                                              |                   [559], [562], [564]                    | One home per queue, one mover per environment                        |
|  [03]   | `phase-06-plan.md`   | `:104`                                                                                                              |                          [566]                           | `idle_in_transaction_session_timeout` and both bounds                |
|  [04]   | `phase-06-plan.md`   | `:105`, `:225`, `:290`, `:300`, `:308`, `:364`, `:373-374`, `:529`, `:533`                                          |                [568], [571], [572], [574]                | Valkey serves no stream, the mover drops partitions                  |
|  [05]   | `phase-06-plan.md`   | `:289`                                                                                                              |                       [560], [111]                       | Share name's own limit                                               |
|  [06]   | `phase-06-plan.md`   | `:309`                                                                                                              |                    [582], BRIEF [71]                     | `-metricsPort` scraped by the Collector                              |
|  [07]   | `phase-06-plan.md`   | `:381-386`, `:534`                                                                                                  |                       [552], [556]                       | B2 backup alone, DigitalOcean in place of Hetzner                    |
|  [08]   | `phase-06-plan.md`   | `:228`, `:521`                                                                                                      |                   [590], [593], [594]                    | Two raw pseudo-terminals, telemetry parts, `opentelemetry-proto`     |
|  [09]   | `phase-07-plan.md`   | `:41`, `:56`, `:78`, `:203`, `:223`, `:250`, `:305`, `:311`, `:333`, `:451`, `:461`, `:520`, `:529`, `:598`, `:611` |                          [552]                           | DigitalOcean                                                         |
|  [10]   | `phase-07-plan.md`   | `:68`                                                                                                               |                          [581]                           | `json-file`                                                          |
|  [11]   | `phase-07-plan.md`   | `:125`, `:202`                                                                                                      |                          [576]                           | `dial-stdio`                                                         |
|  [12]   | `phase-07-plan.md`   | `:200-204`, `:220-221`, `:274`, `:282-285`, `:318`, `:421`, `:521`, `:567`, `:619`                                  |                       [620], [622]                       | No `account`, age records, root key outside the store                |
|  [13]   | `phase-07-plan.md`   | `:29-30`, `:211-212`, `:252`, `:390-408`, `:509-510`, `:520`, `:582`                                                |               [623], [630], [634] to [636]               | Every machine proxies, DNS-01, `.internal` names                     |
|  [14]   | `phase-07-plan.md`   | `:299`, `:334`, `:571`, `:631`                                                                                      |                   [621], [632], [633]                    | Machines and CI join the tailnet, `10.192.0.0/10`                    |
|  [15]   | `phase-07-plan.md`   | `:254`, `:424`, `:579`                                                                                              |                   [559], [568], [572]                    | Decided homes, one Valkey per `kv()`, no stream instance             |
|  [16]   | `phase-07-plan.md`   | `:215`, `:267`, `:450`, `:524`, `:600`                                                                              |                   [558], [591], [597]                    | Observation interface, R2 options by Cloudflare's API, `mail.<zone>` |
|  [17]   | `phase-08-plan.md`   | `:16-17`, `:38`, `:127`, `:163`, `:186`, `:202-204`, `:329`, `:331`                                                 |                       [621], [622]                       | CI's age key, CI joins the tailnet                                   |
|  [18]   | `phases-after-07.md` | `:29`, `:31`, `:59`, `:79-98`, `:123-151`, `:184`                                                                   |                      [579] to [638]                      | Questions and decisions marked owed are decided                      |
|  [19]   | `parts.md`           | `:31`, `:43`, `:53-58`, `:74`, `:135`, `:593-595`                                                                   |            [559], [560], [564], [568], [572]             | As code rows of section 01 [01]                                      |
|  [20]   | `one-machine.md`     | `:30-32`, `:46`, `:70`, `:76`, `:83-86`, `:96-111`, `:149`, `:297-309`, `:321-413`                                  | [548], [552], [556], [576], [578], [581], [620] to [636] | As rows [09] to [14]                                                 |

## [03]-[RESEARCH_FILES]

| [INDEX] | [FILE]               | [LINES]                                                                                    | [DECISION]                                 | [NOW]                                                  |
| :-----: | :------------------- | :----------------------------------------------------------------------------------------- | :----------------------------------------: | :----------------------------------------------------- |
|  [01]   | `work-model.md`      | `:39`, `:82`, `:97`, `:107`                                                                |         [596], [620], [621], [637]         | `mail({ from, events })`, `network`, no `servers`      |
|  [02]   | `worker-contract.md` | `:11`, `:17`, `:23`, `:33-34`, `:47`, `:53-55`, `:474-493`                                 |            [560], [563], [572]             | Work schema, delivery token, group `(app, worker)`     |
|  [03]   | `queue-store.md`     | `:3`, `:30-33`, `:184-189`                                                                 |            [560], [563], [571]             | `zirbana.job` per database, mover's retention          |
|  [04]   | `queue-model.md`     | `:238-252`, `:265-272`                                                                     |        [559] to [564], [570], [572]        | As row [02], 47 left                                   |
|  [05]   | `integrations.md`    | `:143`, `:159`, `:174`, `:249`, `:364-366`, `:410`, `:460-462`                             |            [573], [596], [597]             | Refused at planning until a sending form, mover moves  |
|  [06]   | `delivery.md`        | `:101`, `:278`, `:366`, `:403-405`, `:423`, `:484-500`, `:544-579`, `:612`, `:620`         |  [562], [569], [572], [589], [596], [624]  | `alert(when)`, receipts, `instance(..., { move })`     |
|  [07]   | `growth.md`          | `:39`, `:223`, `:277`, `:344`, `:385`, `:434`                                              |         [553], [572], [586], [597]         | `oncall`, hosted log on PostgreSQL's form              |
|  [08]   | `shape-whole.md`     | `hetzner` at 25 lines from `:19` to `:706`                                                 |                   [552]                    | `digitalocean`                                         |
|  [09]   | `shape-whole.md`     | `:108`, `:146`, `:150`, `:168`, `:239`, `:275`, `:641`, `:682`, `:700`                     |                   [586]                    | `oncall`, one issue per Alertmanager group             |
|  [10]   | `shape-whole.md`     | `:73`, `:148`, `:241`, `:304`, `:319`, `:608`, `:637`                                      |                [596], [597]                | `events`, Zitadel's HTTP provider, refusal at planning |
|  [11]   | `shape-whole.md`     | `:228`, `:263-264`, `:295-300`, `:398-404`, `:516-526`, `:639`, `:645`, `:704`, `:716`     | [559], [562], [564] to [568], [573], [592] | Decided homes, mover, bounds, records                  |
|  [12]   | `shape-whole.md`     | `:166`, `:268`, `:270`, `:274`, `:292`, `:365`, `:602`, `:623`, `:663-668`, `:726`, `:767` |  [565], [579], [620], [625], [632], [636]  | As decided                                             |
|  [13]   | `observation.md`     | `:457`                                                                                     |                   [622]                    | Repository owners and collaborators                    |

## [04]-[CONTRADICTIONS]

Lines of governing documents at `e45d588`:
- [01]: Decision [576] binds "a remote forward ... port 0", and decision [578] keeps the forward carrying a `git daemon` at one port per repository, so [576] names [578]'s exception or [578] amends it
- [02]: Decision [560] reads "pgmq and pg_partman leave the queue, the PostgreSQL member's preload, and the image of slice S1", while `4e8873c` kept pg_partman as a request's extension under decisions [318] and [444], and `phase-06-plan.md:202` keeps it too; text that holds: "pgmq leaves the image, and pg_partman leaves the queue and the preload, staying an extension a request creates"
- [03]: `STANDARD.md` section 06 rows [06] and [W2] list S1 again, S8, S10's Python and Rust writers, and W2 slices [01] to [06] as owed, which `4e8873c`, `65c8349`, `4458b15`, `7aa1260`, and `f891e92` committed

## [05]-[UNVERIFIED]

- Plan and research rows of sections 02 and 03 beyond five spot-checked lines rest on their second reader, settled by `sed -n '<line>p' docs/research/<file>`
- `phase-06-plan.md:171`, `:498` name `rustcrypto` for `rusty-s3` where decision [544] names `aws-lc-rs`, and `:375` exempts `CreateBucket` and `PutObject` where decision [558] presigns every call
- Whether `backup` of an environment survives decision [620], which puts the first backup target at the backend's object storage form (`delivery.md:24`, `:30`, `shape-whole.md:277`)
- Whether the rows of section 01 [03] move before SHAPE sections 03.1, 03.2, and 03.5 are redrawn whole
