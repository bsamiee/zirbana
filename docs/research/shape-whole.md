# [SHAPE_WHOLE]

Design of the whole definition of one company built from nothing, third round: the first two rounds' draft of this file held against the seven topic files that landed since (`queue-model.md`, `work-model.md`, `work-tools.md`, `growth.md`, `integrations.md`, `delivery.md`, `observation.md`) and integrated with them as one definition. Each place where two of those files, or one of them and this file, state one thing two ways is settled here as one form with the fact that selects it (section 05.1), and the definition of section 02 uses the settled form alone. Specs, the seven files, and code were read at `BASE` `cfe6a82` on 2026-11-24, every file of `READS` committed before this round began and none still being written at its start or before its second round. One trial ran here that day: every self-hosted member of the day-one definition at once on this Mac's Colima guest (Docker 29.5.2, 4 CPUs, 5.77 GiB), in containers named `zirbana-trial-design-whole-3-*` and removed after, with its script, logs, and readings under `<scratchpad>/agents/design-whole-3/trial/`; and `age` 1.3.2 against SSH keys of each type. Vendor facts rest on the topic files, which cite each page they read that day. Section 09 records what three attacking readers changed, and section 05.1 what three reports committed after `BASE` changed.

## [01]-[TOPIC]

Tally is three people with no money: a web app where a customer signs in with a passkey, an API the browser and later a phone call, invoices paid through Stripe Checkout whose outcome arrives as a vendor event, a worker that renders invoices and sends mail, and receipts uploaded from the browser into object storage. Everything of that company that is not product code is one definition: machines, the private network, names between apps, stores, the directory of users, mail and its records, vendor events, delivery, backups and their proof, observation with its alerts, secrets, and who may do what. The engine derives every value one statement implies, records each derived choice in state the first time it makes it so a later release never re-derives it, and holds every join between two services. A consumer states only what no rule derives: a domain, a machine and its size, the apps and their needs, which names users see, and each vendor that no other value names. The same file grows to fifty people, a cluster, a hosted database, staging and previews, and a second region by environment rows alone.

## [02]-[DEFINITION]

### [02.1]-[NO_MONEY]

Three files:

```typescript
// backend.ts
import { backend, environment, identity, machine, route } from 'zirbana';
import { cloudflare } from 'zirbana/cloudflare';
import { hetzner } from 'zirbana/hetzner';
import { resend } from 'zirbana/resend';
import { tailscale } from 'zirbana/tailscale';
import { api } from './apps/api/app.ts';
import { web } from './apps/web/app.ts';

export default backend('tally', {
    network: tailscale.tailnet(),
    forms: [cloudflare.r2(), resend.mail()],
    apps: [web, api],
    environments: [
        environment('production', {
            zone: cloudflare.zone('tally.example'),
            machines: [machine('one', hetzner.server({ size: 'cpx22', region: 'hel1' }))],
            routes: [route(web.processes.web), route(api.processes.web, { subdomain: 'api' }), route(identity, { subdomain: 'auth' })],
        }),
    ],
});
```

```typescript
// apps/web/app.ts
import { app, identity, kv, node } from 'zirbana';
import { api } from '../api/app.ts';

export const web = app('web', node('./apps/web'), {
    needs: { api: api.processes.web, auth: identity({ callback: '/auth/callback' }), sessions: kv() },
    processes: { web: { entry: ['build/server.js'], port: 3000 } },
});
```

```typescript
// apps/api/app.ts
import { app, bucket, identity, mail, postgres, python, queue } from 'zirbana';
import { stripe } from 'zirbana/stripe';

export const api = app('api', python('./apps/api'), {
    needs: {
        db: postgres({ structure: './sql' }),
        files: bucket(),
        jobs: queue(),
        auth: identity(),
        mail: mail({ from: 'hello' }),
        payments: stripe.events(['v1.checkout.session.completed', 'v1.invoice.paid']),
    },
    processes: {
        web: { entry: ['api/main.py'], port: 8000 },
        work: { entry: ['api/work.py'] },
    },
});
```

- 41 lines across three files, blank lines left out, where the second round's draft wrote 56 across four
- `network` names the tailnet, the one slot no other value implies, stated with the first machine so a second machine adds no row (section 05.1 row [02])
- `forms` of the backend is each category's form in every environment with machines, and an environment's `forms` states only a form that differs, so staging and previews run production's forms with no line (section 06 row [new-1])
- `route(identity, { subdomain: 'auth' })` names the environment's directory by its builder passed uncalled, as `instance(postgres, ...)` names a part, since its host is one users see and passkeys bind to (section 05.1 row [09])
- `web` holds `identity({ callback })`, so it is a sign-in client; `api` holds `identity()`, so it is a resource server whose tokens it checks, and `web`, naming `api.processes.web`, receives `api`'s `AUDIENCE` beside its `HOST` and `PORT` (`integrations.md` [new-2])
- `stripe.events` is a queue of Stripe's thin events, named by their `v1.` types, filled by the engine's relay at a host only Stripe sees, so no route row states it (section 05.1 rows [11], [12]); its record also hands the account's key as `API_KEY`, the one Stripe key the app holds (`integrations.md` [new-10])
- `forms` takes R2 for the bucket and stored state, since browser uploads need a public host and SeaweedFS idles at 368 to 547 MiB (`delivery.md` section 04), and Resend for mail, since Hetzner Cloud blocks ports 25 and 465 for a new account (`integrations.md` section 04.2)
- No line states observation, alerts, probes, backups, secrets, the registry, the repository, the workflow, CI's credentials, names between apps, certificates, DNS records, mail records, or people: section 03 derives each

### [02.2]-[GROWN]

Fifty people, staging before production, a preview per pull request, a cluster of three machines, PostgreSQL and observation at vendors, a pager, and teams. The app files stay byte for byte, `backend.ts` changes its `environments` line alone, and `environments/` is the folder a platform team owns:

```typescript
// environments/production.ts
import { environment, grant, identity, machine, place, route } from 'zirbana';
import { cloudflare } from 'zirbana/cloudflare';
import { github } from 'zirbana/github';
import { grafana } from 'zirbana/grafana';
import { hetzner } from 'zirbana/hetzner';
import { neon } from 'zirbana/neon';
import { pagerduty } from 'zirbana/pagerduty';
import { api } from '../apps/api/app.ts';
import { web } from '../apps/web/app.ts';

export const zone = cloudflare.zone('tally.example');
export const routes = [route(web.processes.web), route(api.processes.web, { subdomain: 'api' }), route(identity, { subdomain: 'auth' })];
const box = (name: string) => machine(name, hetzner.server({ size: 'cpx22', region: 'hel1' }));

export const production = environment('production', {
    zone,
    routes,
    machines: ['one', 'two', 'three'].map(box),
    scheduling: 'cluster',
    forms: [neon.postgres(), grafana.cloud()],
    place: [place(api.processes.web, { replicas: 3 }), place(api.processes.work, { replicas: 2 })],
    access: [grant(github.team('platform'), 'operate'), grant(github.team('engineering'), 'develop')],
    alerts: [pagerduty.service('<service>')],
});
```

```typescript
// environments/staging.ts
import { environment, machine } from 'zirbana';
import { github } from 'zirbana/github';
import { hetzner } from 'zirbana/hetzner';
import { routes, zone } from './production.ts';

export const staging = environment('staging', {
    zone,
    routes,
    label: 'staging',
    machines: [machine('stage', hetzner.server({ size: 'cpx22', region: 'hel1' }))],
    daemons: [github.runner()],
});

// environments/preview.ts
import { environment, expiring, machine } from 'zirbana';
import { hetzner } from 'zirbana/hetzner';
import { routes, zone } from './production.ts';

export const preview = environment('preview', {
    zone,
    routes,
    machines: [machine('previews', hetzner.server({ size: 'cpx22', region: 'hel1' }))],
    each: 'pull-request',
    lifetime: expiring('3d', { renew: 'activity' }),
});

// backend.ts, the environments line alone
    environments: [staging, production, preview],
```

### [02.3]-[DIFFERENCE]

- Rows added are environment rows and environments: `machines`, `scheduling`, `forms`, `place`, `access`, `alerts`, `label`, two environments, and a runner daemon
- No app row, app code, or test changes: `HOST` of every `needs` key is a name the engine holds under every form (`growth.md` [new-5]), every `URL` names its TLS mode and every PostgreSQL need holds `READ_URL` from day one, connecting as a read-only role (section 06 row [new-15]), and every process keeps its `OTEL_*` values pointing at its node's Collector
- `network` and the backend's `forms` stay as they were: the tailnet joins the new machines and CI (`growth.md` [new-4]), and staging and previews take R2 and Resend from the backend
- `neon.postgres()` in production's `forms` moves its three PostgreSQL instances, `main`, `identity`, and `relay`, each to a Neon project in the vendor's region nearest `hel1`, by a move the plan derives from the diff and shows before the merge (section 06 row [new-5]); the old instances stay retired, with their data, until `zirbana delete` names them after each target's first tried restore
- `grafana.cloud()` replaces the self-hosted stores, the same rule files and alert routes reaching its ruler and alert manager (section 06 row [new-10]); the self-hosted stores stay read-only until their retention ends, since no member moves a telemetry store's history
- `scheduling: 'cluster'` states no `servers` and no `registry`: three machines in one location derive three K3s servers, and images reach nodes through K3s's embedded registry seeded from archives kept in the backup bucket (`growth.md` [new-9], [new-10], `behind/second-round-growth.md` F5, F11)
- `environments` lists staging before production, so a merge releases production only after staging's release is recorded `released` (`delivery.md` [new-2]); an `each` environment takes no place in that order
- `label: 'staging'` prefixes each of staging's names (`staging.tally.example`, `staging-api`, `staging-auth`, `hooks-staging`), so staging reuses production's `routes`; previews take `pr-<number>` the same way (section 06 row [new-16])
- `github.runner()` serves the environment that declares it alone, and production's applies and tried restores run on a hosted runner (`delivery.md` [new-4], amended)

### [02.4]-[STEPS]

Each step is a diff of section 02.1, applied alone; none changes an app file:

| [INDEX] | [STEP]               | [LINES]                                                                                               | [ENGINE_DERIVES]                                                                                                                                                                             |
| :-----: | :------------------- | :---------------------------------------------------------------------------------------------------- | :------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | Three machines       | `machines: [one, two, three]`, `place(api.processes.web, { replicas: 3 })`                            | Placement by memory and spread, recorded; each machine joins the tailnet, takes a subnet, a CoreDNS, and a proxy over every copy                                                             |
|  [02]   | A store at a vendor  | `forms: [neon.postgres()]` on production                                                              | A move per PostgreSQL instance by logical replication and a PgBouncer pause, the plan showing each phase                                                                                     |
|  [03]   | A cluster            | `scheduling: 'cluster'`                                                                               | Three servers on embedded etcd, embedded registry, a move of each stateful instance into its cluster form                                                                                    |
|  [04]   | Staging and previews | Two environments                                                                                      | Release order by the list, copies per pull request sharing the environment's directory, relay, and telemetry, one wildcard certificate                                                       |
|  [05]   | Reach in a region    | `machine('us', hetzner.server({ size: 'cpx21', region: 'ash' }))`, `place(postgres, { replicas: 2 })` | A Cloudflare Tunnel with a connector beside each proxy, each proxy listing its region's copies first; new copies spread over regions; one standby of `main` in `ash` read through `READ_URL` |
|  [06]   | Residency            | `environment('production-us', { zone, label: 'us', machines: [usOne] })`                              | Not served by environment rows until section 05.3 row [05] is drafted                                                                                                                        |
|  [07]   | Fifty people         | `access` rows, `alerts` rows, `forms: [grafana.cloud()]`                                              | Secret recipients and SSH rules by role, a page route per destination beside issues, the stores at the vendor                                                                                |

- Row [05]'s `place(postgres, ...)` names `main`, the derived instance serving apps' requests, and `replicas` of a stateful instance is its primary and its standbys, so one word counts copies of every placed thing; on a hosted form a standby outside the vendor's region is refused by name, as Neon creates read replicas in its project's region alone
- Row [05]'s `cpx21` is Hetzner's plan in its US locations, €32.49 a month against CPX22's €16.99 in `hel1`, since a size name is the vendor's own per location
- Copies already running stay where they run when `us` arrives (`growth.md` section 03.1), and new or raised copies spread over regions first
- Row [06] is refused today by `integrations.md` [new-6], which refuses two environments on one live vendor account: a vendor integration belongs to the account it represents, so a cell adds no Stripe account (`behind/second-round-integrations.md` F2), and forwarding a US customer's event from production's relay into the cell's queue is a send between environments no form holds yet
- A residency boundary holds every store, backup target, queue, telemetry instance, mail domain, and hosted form of the cell in its jurisdiction, so each environment's backup bucket takes its own location, a hosted form its vendor's region nearest its machines, and `of` gives up residency of sign-in data, which the plan states (`behind/second-round-growth.md` F4, design-whole-3 growth F5)

### [02.5]-[LANGUAGES]

The API in Python and in C#, each printing the document TypeScript prints:

```python
# apps/api/app.py
from zirbana import app, bucket, identity, mail, postgres, python, queue
from zirbana.stripe import stripe

api = app("api", python("./apps/api"), needs={
    "db": postgres(structure="./sql"), "files": bucket(), "jobs": queue(), "auth": identity(), "mail": mail(from_="hello"),
    "payments": stripe.events(["v1.checkout.session.completed", "v1.invoice.paid"]),
}, processes={"web": {"entry": ["api/main.py"], "port": 8000}, "work": {"entry": ["api/work.py"]}})
```

```csharp
#:package Zirbana@<version>
var api = App("api", Python("./apps/api"), needs: new() {
    ["db"] = Postgres(structure: "./sql"), ["files"] = Bucket(), ["jobs"] = Queue(), ["auth"] = Identity(), ["mail"] = Mail(from: "hello"),
    ["payments"] = Stripe.Events(["v1.checkout.session.completed", "v1.invoice.paid"]) },
    processes: new() { ["web"] = new(entry: ["api/main.py"], port: 8000), ["work"] = new(entry: ["api/work.py"]) });
var web = App("web", Node("./apps/web"), needs: new() { ["api"] = api.Processes["web"], ["auth"] = Identity(callback: "/auth/callback"), ["sessions"] = Kv() },
    processes: new() { ["web"] = new(entry: ["build/server.js"], port: 3000) });
Emit(Backend("tally", network: Tailscale.Tailnet(), forms: [Cloudflare.R2(), Resend.Mail()], apps: [web, api],
    environments: [Environment("production", zone: Cloudflare.Zone("tally.example"),
        machines: [Machine("one", Hetzner.Server(size: "cpx22", region: "hel1"))],
        routes: [Route(web.Processes["web"]), Route(api.Processes["web"], subdomain: "api"), Route(Identity, subdomain: "auth")])]));
```

- Python spells `from` as `from_`, as `python/builders.rs` does for each keyword, and passes `identity` uncalled as TypeScript does
- C#'s `Route(Identity, ...)` passes a method group, which the kernel prints as that builder's word; whether every language's kernel prints a builder passed uncalled is the generator's case of section 05.3 row [06]
- A C# definition is one file under `BRIEF.md` decision [26], so its apps are values of that file

### [02.6]-[WORDS]

Words a consumer writes for section 02.1, 36 in all:
- Builders, 19: `backend`, `environment`, `machine`, `route`, `app`, `node`, `python`, `identity`, `kv`, `postgres`, `bucket`, `queue`, `mail`, `cloudflare.zone`, `cloudflare.r2`, `hetzner.server`, `resend.mail`, `tailscale.tailnet`, `stripe.events`
- Fields, 17: `network`, `forms`, `apps`, `environments`, `zone`, `machines`, `routes`, `size`, `region`, `subdomain`, `needs`, `processes`, `entry`, `port`, `callback`, `structure`, `from`

Words that leave `SHAPE.md`, each with the rule that removes it:

| [INDEX] | [WORD]                                                             | [WHY]                                                                                                   |
| :-----: | :----------------------------------------------------------------- | :------------------------------------------------------------------------------------------------------ |
|  [01]   | `account`                                                          | The backend states `network` and `forms`, and every other slot is derived (section 06 row [new-1])      |
|  [02]   | `repository`, `zones`, `store`, `secrets`                          | Read from the Git remote, collected from environments, derived, and self-hosted (rows [new-1], [new-3]) |
|  [03]   | `network` of `account`                                             | `network` of the backend, required with machines (row [new-2])                                          |
|  [04]   | `registry`, `servers`                                              | Derived (`growth.md` [new-9], [new-10])                                                                 |
|  [05]   | `on` of an environment, instance, container, daemon                | `place(thing, { on })` holds every placement (row [new-4])                                              |
|  [06]   | `replicas` of a process row and of an instance                     | `place(thing, { replicas })` (row [new-4])                                                              |
|  [07]   | `keep` of an instance; `restart`, `attempts`, `start` of a process | Its member holds it; a process restarts whenever it exits (row [new-17])                                |
|  [08]   | `move`, `moves`, the stated move                                   | Derived from the diff (row [new-5])                                                                     |
|  [09]   | `version` of a vendor's events                                     | Thin events carry no object, so the app fetches at its own SDK's version (row [new-9])                  |
|  [10]   | `receive`                                                          | The app whose process runs a worker over a queue receives it (`work-model.md` [new-2])                  |

Words that enter, each a fact no other statement holds:

| [INDEX] | [WORD]                                                    | [OF]                      | [FACT_IT_CARRIES]                                                                                    |
| :-----: | :-------------------------------------------------------- | :------------------------ | :--------------------------------------------------------------------------------------------------- |
|  [01]   | `network`, `forms`                                        | `backend`                 | The tailnet, and each category's form in every environment with machines, state and secrets included |
|  [02]   | `label`                                                   | `environment`             | The prefix of every name of an environment that shares its zone and routes with another              |
|  [03]   | `zone`                                                    | `environment`             | The zone its routes and mail answer under                                                            |
|  [04]   | `each`, `lifetime`                                        | `environment`             | A copy per pull request, and when an environment or each copy stops                                  |
|  [05]   | `access`, `grant`, `github.team`                          | `environment`             | Who operates, develops, or reads, which only a person decides                                        |
|  [06]   | `alerts`; `above`, `below`                                | `environment`; `app`      | Where alerts go, and an app's own thresholds on its own instruments                                  |
|  [07]   | `once`, `gpus`, `memory`, `cpus`; `entry` as a list       | Process                   | A run per release, what one copy needs, a program or a file of app code                              |
|  [08]   | `identity` with `callback`; `mail` with `from`, `receive` | Request                   | A sign-in client's path, a sender's local part, received mail                                        |
|  [09]   | `webhooks`, `push`, `<vendor>.events`                     | Request                   | Delivery to customers, to devices, and from a vendor                                                 |
|  [10]   | `logins`, `organizations`, `of`                           | `instance(identity, ...)` | How users sign in to the directory, tenants, and a second environment reaching the first             |
|  [11]   | `github.runner`                                           | Daemon                    | Apply jobs on the company's own machine                                                              |
|  [12]   | `test`                                                    | Source                    | Command that tests an app where its base's convention differs                                        |

Places where two words meant one thing, or one word two, after this round:
- `on` and `place` both placed a thing, and `place` alone places now
- `replicas` sat on a process row and on an instance, and sits on a `place` row alone now
- `store` named the account's bucket and the member holding a queue (`SHAPE.md:64`), and the first leaves
- `cache` is a source field (folders kept between builds) and a request builder, a double use section 05.3 row [04] keeps open
- `identity` is a request builder, passed uncalled the environment's directory, and the builder `instance` takes, the one convention `instance` and `place` already use for every part, so a reader meets one word for three readings of one category
- `forms` sat on an environment alone and now sits on the backend as each category's form, an environment stating only a difference, as `BRIEF.md` section 04 places a choice at its highest level

### [02.7]-[DEFAULTS]

Every default the day-one file takes, with the field that changes it:

| [INDEX] | [OF]                 | [DEFAULT]                                                                                                                                                                                               | [CHANGED_BY]                                                                        |
| :-----: | :------------------- | :------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | :---------------------------------------------------------------------------------- |
|  [01]   | PostgreSQL major     | The catalog's, 19                                                                                                                                                                                       | `instance(postgres, 'main', { major })`                                             |
|  [02]   | PostgreSQL instances | Three derived per environment: `main` for every app's databases, `identity` for the directory, `relay` for the relay; a builder passed uncalled names `main`                                            | `instance(postgres, '<name>', { serves })`, `instance(postgres, 'identity', {...})` |
|  [03]   | Role bounds          | `idle_in_transaction_session_timeout` 1 min, `transaction_timeout` 5 min, `CONNECTION LIMIT` from copies                                                                                                | None (`work-model.md` [new-6])                                                      |
|  [04]   | Valkey               | One server per app and category for `kv()` and streams, one cache server for every app                                                                                                                  | `instance(kv, ...)`                                                                 |
|  [05]   | Queue retention      | 7 days                                                                                                                                                                                                  | `queue({ retention })`                                                              |
|  [06]   | Process limits       | None on memory or CPU                                                                                                                                                                                   | `memory`, `cpus` of a process                                                       |
|  [07]   | Process health, stop | Running, no probe; `SIGTERM`, 30 s                                                                                                                                                                      | `keep.ready`, `keep.stop` of a process                                              |
|  [08]   | Route records        | DNS only, a certificate per name by DNS-01                                                                                                                                                              | `cloudflare.proxy()` in `forms`                                                     |
|  [09]   | Directory            | Zitadel, logins `passkey` and `password`, JWT access tokens                                                                                                                                             | `instance(identity, 'main', { logins })`                                            |
|  [10]   | Directory host       | `auth.<zone>`, `auth-<label>.<zone>` under a `label`                                                                                                                                                    | `route(identity, { subdomain })`                                                    |
|  [11]   | Mail domain          | `mail.<zone>`, once per zone, DMARC `p=reject` there, the apex untouched                                                                                                                                | `resend.mail({ domain })`                                                           |
|  [12]   | Mail sender name     | The backend's name                                                                                                                                                                                      | `mail({ name })`                                                                    |
|  [13]   | Vendor events host   | `hooks.<zone>/<vendor>`, `hooks-<label>.<zone>` under a `label`                                                                                                                                         | None: vendors alone see it                                                          |
|  [14]   | Telemetry            | Collector per machine, three Victoria stores, 30 days, Grafana started on demand                                                                                                                        | `forms: [grafana.cloud()]`, `instance(telemetry, 'main', { retention })`            |
|  [15]   | Alerts               | An issue in the definition's repository for every alert, assigned to its people                                                                                                                         | `alerts` of the environment adds a page route for severity `page`                   |
|  [16]   | Probes               | Every route from every machine each 30 s, from outside each minute by a Cloudflare Worker                                                                                                               | None                                                                                |
|  [17]   | Backups              | First target `<backend>-<environment>-backup` at the state vendor in its machines' location, under a bucket lock, WAL continuous, full daily, 7 days, a restore tried daily on the environment's runner | `backup` lists further targets                                                      |
|  [18]   | Secret store         | Records in the state bucket encrypted by age to each operator's age key, kept in the OS keychain                                                                                                        | `doppler.project()` in the backend's `forms`                                        |
|  [19]   | Registry             | The engine's SSH tunnel to each machine, K3s's embedded registry under a cluster, and each image a kept release names held as an archive by digest in the backup bucket                                 | None                                                                                |
|  [20]   | Logs on a machine    | `json-file`, its size cap from each container's limits                                                                                                                                                  | None                                                                                |
|  [21]   | `READ_URL`           | Equal to `URL`'s host, connecting as a role with `default_transaction_read_only = on`                                                                                                                   | `place(postgres, { replicas })` adds a standby                                      |
|  [22]   | Exception groups     | Service, `exception.type`, and the top frame of app code, with source maps on for `node`                                                                                                                | None                                                                                |

## [03]-[ENGINE]

### [03.1]-[MADE]

From section 02.1, on the first `zirbana apply production`:

| [INDEX] | [THING]               | [MADE]                                                                                                                                                                                                              | [FROM]                      |
| :-----: | :-------------------- | :------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | :-------------------------- |
|  [01]   | Machine               | Server `one`, CPX22 in `hel1`, with the baseline: Docker, Git, `tend`, `tailscaled` with tag `tag:tally-production`, Tailscale SSH, and subnet `10.210.1.0/24`, CoreDNS, the Collector, the relay                   | `machine`, `vendors`        |
|  [02]   | PostgreSQL `main`     | Database `api` with its structure and the work schema's table of `jobs` and of `payments`, the runtime role's bounds                                                                                                | `db`, `jobs`, `payments`    |
|  [03]   | PostgreSQL `identity` | An instance of its own, database `identity`, so a restore of `main` never rolls back a sign-up                                                                                                                      | `identity`                  |
|  [04]   | PostgreSQL `relay`    | An instance of its own, database `relay`, bounded by its own retention, whose verified events each receiving app's core moves from as from a sender's table                                                         | `stripe.events`             |
|  [05]   | Valkey `web-kv`       | `noeviction`, append-only, `maxmemory` its own                                                                                                                                                                      | `sessions: kv()`            |
|  [06]   | R2                    | Buckets `tally-state` and `tally-production-backup` under bucket lock rules, and `tally-api-files`; the last with CORS of each route origin and a key for `api`                                                     | `forms`, `files: bucket()`  |
|  [07]   | Traefik               | Ports 80 and 443 on `one`, three routes and the relay's host, each copy listed with health checks                                                                                                                   | `routes`                    |
|  [08]   | Directory             | Zitadel and its login UI at `auth.tally.example`; project `web` with a confidential client redirecting to `https://tally.example/auth/callback`; project `api`                                                      | `identity`, `route`         |
|  [09]   | Relay                 | `zirbana relay` at `hooks.tally.example`, verifying each Stripe delivery, committing it keyed by event id, writing it to its own table, from which `api`'s core moves it as from a sender (`work-model.md` [new-2]) | `stripe.events`             |
|  [10]   | Stripe                | A thin event destination for the live account with two event types, its signing secret kept                                                                                                                         | `stripe.events`             |
|  [11]   | DNS at Cloudflare     | A and AAAA for the apex, `api`, `auth`, and `hooks`, each tagged as the engine's                                                                                                                                    | `zone`, `routes`            |
|  [12]   | Mail                  | Domain `mail.tally.example` at Resend in its region nearest `hel1`, its DKIM, `send` MX and SPF records, `_dmarc.mail` at `p=reject; adkim=s`, a key scoped to that domain                                          | `mail`, `forms`, `zone`     |
|  [13]   | Directory's mail      | Zitadel's SMTP from `noreply@mail.tally.example` through that key                                                                                                                                                   | `identity`, `mail`          |
|  [14]   | Certificates          | One per name by ACME DNS-01 through the zone's token, held in the store, written to every proxy, renewed on schedule                                                                                                | `routes`, `zone`            |
|  [15]   | Secret store          | Records in `tally-state` encrypted by age to each operator's age key, made at that person's first command and added by a merged change, and to CI's own key held as an Actions secret                               | Repository                  |
|  [16]   | Credentials           | Login roles, the Valkey user, the bucket key, the OIDC client, the relay's endpoint secret, Zitadel's master key, each generated or made and rotated                                                                | Each need                   |
|  [17]   | Variables             | `ZIRBANA_<KEY>_<PROPERTY>` per need and setting, and `OTEL_*` per process                                                                                                                                           | `needs`, the backend        |
|  [18]   | Telemetry             | VictoriaMetrics, VictoriaLogs, VictoriaTraces on a network of their own; vmalert over the rules; Alertmanager routing to the relay; Grafana's files, started by `connect telemetry`                                 | No line                     |
|  [19]   | Probes                | `http_check` of each route on every Collector each 30 s, and a Cloudflare Worker on a cron trigger each minute                                                                                                      | `routes`, the zone's vendor |
|  [20]   | Alerts                | Route down, 5xx rate, queue age, dead work, disk, backup age, certificate age, a new exception type, each an issue the relay opens and closes                                                                       | No line                     |
|  [21]   | GitHub App            | One app made through GitHub's manifest flow at the first apply, installed on the repository, its key in the store                                                                                                   | Repository                  |
|  [22]   | Backups               | pgBackRest of three instances to `tally-production-backup`, encrypted, the bucket's lock refusing deletion within retention; `valkey-cli --rdb` of `web-kv` daily; a restore tried daily on the runner              | Each stateful instance      |
|  [23]   | Workflow              | `.github/workflows/zirbana.yml` and `actions.lock`: plan and test on a pull request, apply on a push, drift and tried restores daily                                                                                | Repository                  |
|  [24]   | Each app's file       | `apps/web/src/zirbana/resources.ts` and `apps/api/<package>/zirbana`, from the document                                                                                                                             | `needs`                     |

- Under `local` the same files start PostgreSQL, Valkey, SeaweedFS in place of R2, Mailpit in place of Resend, a development directory, the relay, and the Collector and stores as development parts, with Grafana on demand (`observation.md` [new-15]), and none of rows [10] to [12], [14], [15], [19], [21], or [23]; the relay there reads the sandbox account's event list with the sandbox key and forwards each new event as on a machine, so a checkout on a laptop fills `payments` with no public host
- Rows [11] and [12] write no record the zone already holds and never remove one the engine did not tag, and the apex keeps every record a person wrote
- With no `receive`, `mail.tally.example` holds no MX, so a customer's reply to `hello@mail.tally.example` bounces; `plan` says so, and `mail({ from, receive: true })` is the one way to take replies
- A preview copy shares its environment's directory, relay, and telemetry, registering its own clients and redirects by API, so a copy costs its processes, a PostgreSQL, and a Valkey; `plan` refuses a copy past its machines' memory and prints how many fit

### [03.2]-[JOINS]

Each place where two services must agree, the one statement that makes them agree, and the file that holds its detail:

| [INDEX] | [JOIN]                                                           | [STATED_BY]                                  | [DETAIL]                                          |
| :-----: | :--------------------------------------------------------------- | :------------------------------------------- | :------------------------------------------------ |
|  [01]   | Machine's tailnet node, tag, subnet, policy, Docker rules        | The machine row and `tailscale.tailnet()`    | `growth.md` section 03.2                          |
|  [02]   | `HOST` of a key with its target's name on every form             | The `needs` key                              | `growth.md` section 03.3                          |
|  [03]   | Each copy's address with every proxy and every hosts file        | `place` and the route                        | `growth.md` section 03.4                          |
|  [04]   | Route, its record, its certificate, its probe                    | The route and `zone`                         | `growth.md` [new-7], `observation.md` [new-9]     |
|  [05]   | Bucket CORS and the environment's own origins                    | `bucket()` and `routes`                      | This file                                         |
|  [06]   | State, backup, and upload buckets at one vendor                  | `forms` naming `cloudflare.r2()`             | Section 06 row [new-1]                            |
|  [07]   | Identity project per app, client per sign-in app, redirect list  | `identity()` and each route reaching the app | `integrations.md` section 03                      |
|  [08]   | Token audience between two apps                                  | A process reference under `needs`            | `integrations.md` [new-2]                         |
|  [09]   | Directory's host, issuer, certificate                            | `route(identity, ...)`                       | Section 06 row [new-6]                            |
|  [10]   | Directory's mail                                                 | No line: the environment's mail form         | `integrations.md` section 03 row [07]             |
|  [11]   | Mail domain, records, region, scoped key, DMARC                  | `mail({ from })` with `zone`                 | Section 06 row [new-8]                            |
|  [12]   | Vendor endpoint, its secret, verification, dedup, queue          | `stripe.events([...])`                       | `integrations.md` [new-6], [new-7]                |
|  [13]   | Queue and the database it commits with                           | A queue in the app's `needs`                 | `work-model.md` [new-1]                           |
|  [14]   | Sender and receiver of a named queue                             | One named value in two apps' `needs`         | `work-model.md` [new-2], [new-3]                  |
|  [15]   | Collector and every exporter                                     | No line                                      | `observation.md` [new-2]                          |
|  [16]   | Each part and its receiver, each container and its log path      | The part's member, the container             | `observation.md` [new-3], [new-4]                 |
|  [17]   | Definition and dashboards, rules, and alert routes               | Apps, processes, routes, parts, `alerts`     | `observation.md` [new-7], section 06 row [new-10] |
|  [18]   | Alert and an issue                                               | No line: the repository and the relay        | Section 06 rows [new-10], [new-11]                |
|  [19]   | Engine's acts and the timeline                                   | Each apply and release                       | `observation.md` [new-12]                         |
|  [20]   | People, secret recipients, SSH rules of the tailnet policy       | No line: the repository; `access` rows       | Section 06 rows [new-2], [new-3]                  |
|  [21]   | Workflow and the definition, CI and the store, runner            | No line; `github.runner()`                   | `delivery.md` [new-1] to [new-4]                  |
|  [22]   | Release, structure, `once`, the proxy's watch                    | `structure`, `once`, `ready`                 | `delivery.md` [new-6], [new-7]                    |
|  [23]   | Backup, its target, its tried restore                            | No line; `backup` for more                   | `delivery.md` [new-12], [new-14]                  |
|  [24]   | Preview copy and its parts, names, certificate                   | `each`                                       | `delivery.md` [new-10], section 06 row [new-16]   |
|  [25]   | Hosted form and its vendor resource, roles, work schema          | `forms`                                      | `growth.md` [new-13], `work-model.md` [new-7]     |
|  [26]   | A changed form or placement of a stateful instance, and its move | The diff                                     | Section 06 row [new-5]                            |
|  [27]   | Cluster servers, etcd, node labels, embedded registry            | `scheduling` and the machine rows            | `growth.md` [new-9], [new-10]                     |
|  [28]   | Price of each machine and target, and the plan                   | Each machine and target                      | `delivery.md` [new-16]                            |

### [03.3]-[DERIVED_FACTS]

Each derived fact the engine persists, where it sits, when it is written, and what changes it:

| [INDEX] | [FACT]                                                         | [OWNER]                                    | [WRITTEN]                         | [CHANGED_BY]                                                                                                                                                                |
| :-----: | :------------------------------------------------------------- | :----------------------------------------- | :-------------------------------- | :-------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | Each slot's vendor and form (state, backup, secrets, registry) | Store's record of the backend              | First apply                       | A `forms` or `network` value naming another, which the plan shows as a move                                                                                                 |
|  [02]   | Each placement: machine of every copy and instance             | Store's record per environment             | Apply that places it              | A `place` row, a removed machine, a form, a lowered count                                                                                                                   |
|  [03]   | Machine index and subnet `10.210.<index>.0/24`                 | Store's record                             | Machine's creation                | Nothing; a removed machine's index is never reused                                                                                                                          |
|  [04]   | Cluster servers                                                | Store's record                             | First apply under `'cluster'`     | A lost server, a fall below three machines                                                                                                                                  |
|  [05]   | Generated credentials and keys                                 | Secret store                               | First need                        | Rotation where its issuer rotates it, a person's removal, the need's removal; Zitadel's master key, Svix's main secret, and a VAPID pair are kept for their instance's life |
|  [06]   | Vendor resources and their returned secrets                    | OpenTofu state, under the root key         | Apply                             | The definition                                                                                                                                                              |
|  [07]   | Mail region, directory issuer, Stripe destination              | OpenTofu state or the store's record       | Their creation                    | Never by a release; a zone or route change shows a warning                                                                                                                  |
|  [08]   | Release records                                                | `releases/<environment>/<id>.json`         | Each apply that changes a process | Nothing: appended                                                                                                                                                           |
|  [09]   | Backup, restore, and tried-restore records                     | Store, beside releases                     | Each scheduled run and restore    | Nothing: appended                                                                                                                                                           |
|  [10]   | People and their keys                                          | Store's record, read from GitHub each plan | Each plan                         | A membership change on GitHub, a plan line a merge approves                                                                                                                 |
|  [11]   | Certificates                                                   | Store                                      | First route of a name             | Renewal on schedule, a route's removal                                                                                                                                      |
|  [12]   | Hosts files of each machine                                    | Each machine's CoreDNS file                | Each release and placement        | `tend` dropping an offline peer                                                                                                                                             |
|  [13]   | Move in progress and its phase                                 | Store's record                             | Apply after the merge             | Each later apply, until cut over and the source retired                                                                                                                     |

### [03.4]-[WHAT_A_PERSON_STILL_DOES]

Steps no statement removes, since each needs an account, money, or a person's identity:
1. Buy the domain and add its zone to Cloudflare, then enable R2 in its dashboard
2. Make one Cloudflare token holding DNS, R2, Workers, and token-writing permissions
3. Make a Hetzner project and its token
4. Make a Resend account and a full-access key, from which the engine makes the scoped key
5. Make a Stripe account and copy its live and sandbox secret keys
6. Make a Tailscale account and an OAuth client for keys and the policy
7. Run `zirbana secret set` for those six values and `zirbana apply production` once from a laptop, confirming GitHub's page that creates and installs the app of section 03.1 row [21]

Inputs no derivation removes: the domain, each machine's vendor, size, and region, each app's source and needs, each user-facing subdomain, the sender's local part, the Stripe event types, each sign-in callback path, the directory's logins, each vendor's root credential, alert destinations beyond issues, and team grants. Every other value of section 03.1 is derived.

The state bucket's own S3 key sits outside the secret store, which it holds: in each operator's environment and as one Actions secret the first apply writes.

### [03.5]-[SHARING]

Where two requests share a server, a limit, or a failure, against `queue-model.md` section 05, and the bound that holds each:

| [INDEX] | [SHARING]                                                        | [BOUND]                                                                                                                                                   | [HOLDS]                                                                                                    |
| :-----: | :--------------------------------------------------------------- | :-------------------------------------------------------------------------------------------------------------------------------------------------------- | :--------------------------------------------------------------------------------------------------------- |
|  [01]   | Every app's databases on PostgreSQL `main`                       | Per role: connections, `transaction_timeout`, `temp_file_limit`; disk, WAL, restore point none                                                            | In part: a database restore act copies one back (`work-model.md` [new-11]), and `serves` splits by one row |
|  [02]   | An app's data and its own queue tables                           | None; both are that app's (`queue-model.md` section 05 row [07])                                                                                          | Taken on purpose                                                                                           |
|  [03]   | Directory, relay, and app data                                   | An instance each                                                                                                                                          | Yes                                                                                                        |
|  [04]   | `kv()` and streams of two apps                                   | A Valkey server per app and category                                                                                                                      | Yes                                                                                                        |
|  [05]   | Two apps' caches                                                 | One server, `allkeys-lru`: eviction is a cache's contract                                                                                                 | Yes                                                                                                        |
|  [06]   | Every container of a machine and its CoreDNS, Traefik, Collector | None per container; each is one per machine as Docker's own DNS is                                                                                        | Accepted: one failure domain per machine                                                                   |
|  [07]   | Telemetry stores and PostgreSQL on one disk                      | `-retention.maxDiskUsagePercent`, `-storage.minFreeDiskSpaceBytes`, each container's memory limit                                                         | Yes (`observation.md` section 05.6)                                                                        |
|  [08]   | Two apps' metrics and traces in one store                        | None per app; logs capped per container at the source                                                                                                     | In part (`observation.md` section 05.6 row [05])                                                           |
|  [09]   | Production and staging sending from one mail domain              | Resend's account limits, 100 a day and 3,000 a month free, shared by every environment on one account                                                     | No: staging can spend production's day; a cell's own account is the bound                                  |
|  [10]   | Previews and staging on one Stripe sandbox account               | One endpoint per account and mode, every event to every endpoint                                                                                          | No: section 05.3 row [04]                                                                                  |
|  [11]   | Every route's certificate                                        | One per name, so a name's failure reaches no other                                                                                                        | Yes                                                                                                        |
|  [12]   | Every job of the repository's Actions                            | GitHub's minutes of the account                                                                                                                           | Accepted; `github.runner()` takes applies                                                                  |
|  [13]   | State, backups, and uploads at one vendor account                | None: one account, one token family; R2 keeps no object version and its write tokens may delete, so each state and backup bucket takes a bucket lock rule | In part: a lock bounds deletion, never the account's own failure                                           |
|  [14]   | Preview copies and their environment's directory and relay       | A client and redirect set per copy; the directory's and relay's instance is the environment's                                                             | Accepted: copies are tests of one environment                                                              |

## [04]-[MEMBERS]

### [04.1]-[RELEASES]

Each member a self-hosted form runs and each vendor a hosted form reaches, at the newest release the topic files read on 2026-11-24:

| [INDEX] | [CONCERN]         | [MEMBER_OR_VENDOR]                            | [RELEASE]                  | [LICENSE]             | [SOURCE]                    |
| :-----: | :---------------- | :-------------------------------------------- | :------------------------- | :-------------------- | :-------------------------- |
|  [01]   | Relational, queue | PostgreSQL, the work schema of the worker     | 19.0                       | PostgreSQL            | `work-model.md` 04.1        |
|  [02]   | Kept KV, cache    | Valkey                                        | 9.2.0                      | BSD-3-Clause          | `work-model.md` 04.1        |
|  [03]   | Object storage    | R2; SeaweedFS under `local`                   | Service; 4.55              | Service; Apache-2.0   | `delivery.md` 04            |
|  [04]   | Private network   | Tailscale                                     | v1.104.7                   | BSD-3-Clause client   | `growth.md` 04              |
|  [05]   | Names             | CoreDNS                                       | v1.15.0                    | Apache-2.0            | `growth.md` 04              |
|  [06]   | Proxy             | Traefik                                       | v3.8.0                     | MIT                   | `growth.md` 04              |
|  [07]   | Cluster           | K3s                                           | v1.37.2+k3s1               | Apache-2.0            | `growth.md` 04              |
|  [08]   | Directory         | Zitadel and its login UI; Zitadel Cloud       | v4.20.5                    | AGPL-3.0              | `integrations.md` 04.1      |
|  [09]   | Mail              | Resend; Mailpit under `local`                 | Service; v1.34.0           | Service; MIT          | `integrations.md` 04.2      |
|  [10]   | Outbound webhooks | Svix server; Svix Cloud                       | `server-v1.105.0`          | MIT                   | `integrations.md` 04.3      |
|  [11]   | Vendor events     | The engine's relay                            | This product               | MIT                   | `integrations.md` [new-7]   |
|  [12]   | Pipeline          | OpenTelemetry Collector built by `ocb`        | v0.166.0                   | Apache-2.0            | `observation.md` 04.1       |
|  [13]   | Stores of signals | VictoriaMetrics, VictoriaLogs, VictoriaTraces | v1.157.0, v1.54.0, v0.13.0 | Apache-2.0            | `observation.md` 04.1       |
|  [14]   | Rules and routes  | vmalert, Alertmanager                         | v1.157.0, v0.35.1          | Apache-2.0            | `observation.md` 04.1       |
|  [15]   | Dashboards        | Grafana; Grafana Cloud                        | v13.3.2                    | AGPL-3.0              | `observation.md` 04.1       |
|  [16]   | Backup            | pgBackRest                                    | 2.60.1                     | MIT                   | `delivery.md` 04            |
|  [17]   | Secret store      | `age` over the state bucket; Doppler          | 1.3.2; service             | BSD-3-Clause; service | This file, `delivery.md` 04 |
|  [18]   | Hosted relational | Neon                                          | PostgreSQL 19.0            | Service               | `growth.md` 03.6            |
|  [19]   | Machines          | Hetzner Cloud                                 | `hcloud` provider v1.70.2  | Service               | `growth.md` 04              |

### [04.2]-[MEASURED]

Every self-hosted member of section 03.1 at once on this Mac's Colima guest, idle 3 minutes after the last started (90 s for the three of the second run), `docker stats` working set in MiB, with three app stand-ins (a Node 26 server, a Python 3.15 server, a Python loop) where the apps' own code would run (`trial/stats.txt`, `trial/stats2.txt`):

| [INDEX] | [GROUP]          | [MEMBERS_AND_MIB]                                                                       | [MIB] |
| :-----: | :--------------- | :-------------------------------------------------------------------------------------- | :---- |
|  [01]   | Stores           | PostgreSQL `main` 31.9, of the directory 100.9, of the relay 49.5; Valkey `web-kv` 17.7 | 200.0 |
|  [02]   | Directory        | Zitadel 179.3, its login UI 140.6                                                       | 319.9 |
|  [03]   | Machine baseline | Traefik 27.8, CoreDNS 10.8, `tailscaled` 9.4 (logged out), Collector by `ocb` 35.8      | 83.8  |
|  [04]   | Telemetry stores | VictoriaMetrics 22.9, VictoriaLogs 15.1, VictoriaTraces 15.2                            | 53.2  |
|  [05]   | Apps, stand-ins  | Node server 47.9, Python server 17.6, Python loop 4.5                                   | 70.0  |
|  [06]   | Day one, total   | Rows [01] to [05]                                                                       | 726.9 |
|  [07]   | On demand        | Grafana 13.3.2, twelve unused plugins disabled, while a person reads                    | 272.0 |
|  [08]   | Not in Tally     | Svix server 43.2 with its Valkey 4.4, which `webhooks()` adds                           | 47.6  |

- The guest's used memory rose from 532 to 1,071 MiB across the first run, page cache aside, so the members and Docker's shims took about 540 MiB of anonymous memory beside a working set of about 990 MiB, the difference being file cache each container's working set counts
- Day one holds about 730 MiB idle and 1,000 with Grafana open, so a 4 GB CPX22 holds it with about 3 GB for the apps' own memory, their load, PostgreSQL's buffers under load (`work-tools.md` measured 342 MiB at 512 MB of `shared_buffers`), and page cache; a 2 GB plan would hold it idle and no more
- The relay has no build and is absent; the Collector of the second run exported to no store, so its 35.8 MiB is a floor, where `observation.md` [L9] measured 45 after an hour under load
- Zitadel's login UI, a Next.js server, is the largest single cost after Zitadel's API: the directory takes 44% of day one's idle memory
- Every container and the network were removed after; the trial pulled `registry.k8s.io/coredns/coredns:v1.15.0`, `ghcr.io/tailscale/tailscale:v1.104.7`, the three Victoria images from Quay, `grafana/grafana:13.3.2`, `node:26-slim`, and `python:3.15-slim`, and removed them; its cleanup also removed six images other agents made during the run, reported to the directing session at once

### [04.3]-[COST]

What the company with no money pays and signs up for, from the topic files' price pages of 2026-11-24 and the run above:

| [INDEX] | [VENDOR]   | [GIVES]                                             | [MONTHLY]           | [SIGN_UP] |
| :-----: | :--------- | :-------------------------------------------------- | :------------------ | :-------- |
|  [01]   | GitHub     | Repository, CI, people, keys, the App               | $0, $12 of minutes  | Yes       |
|  [02]   | Cloudflare | Zone, R2 for state, backups, and uploads, the probe | Domain registration | Yes       |
|  [03]   | Hetzner    | One CPX22, 2 vCPU and 4 GB, in `hel1`               | €16.99              | Yes       |
|  [04]   | Resend     | Mail from `mail.tally.example`                      | $0 to 3,000 a month | Yes       |
|  [05]   | Stripe     | Checkout and its events                             | Fee per charge      | Yes       |
|  [06]   | Tailscale  | The private network, CI's and operators' reach      | $0                  | Yes       |

- Six sign-ups and seven console steps (section 03.4), where the second round's draft held six sign-ups with Grafana Cloud in place of Tailscale and no private network
- Hetzner's cost-optimized line reads unavailable on its site, so CPX22 is the cheapest 4 GB machine on sale (`delivery.md` section 04 row [14])
- A laptop alone runs all of Tally under `local` for $0 and one sign-up, Stripe's
- Production needs the first machine, since no free tier read keeps compute up and a vendor's functions are outside the first spec (`BRIEF.md` section 07)
- The measured set lacks vmalert and Alertmanager, about 15 MiB together (`observation.md` [T6]), and the relay

What the same company pays grown, section 02.2, from the topic files' prices:

| [INDEX] | [THING]                              | [MONTHLY]                                                                                                                                                                                |
| :-----: | :----------------------------------- | :--------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | Machines                             | Five CPX22, €84.95: three for the cluster, staging, previews                                                                                                                             |
|  [02]   | Neon                                 | Three always-on projects (`main`, `identity`, `relay`) at 0.25 CU, about $58 with storage, since a polling core and the directory's connections keep each awake (`growth.md` section 02) |
|  [03]   | Grafana Cloud                        | $0 under 10,000 series and 50 GB of logs and of traces, then $19 and usage                                                                                                               |
|  [04]   | Resend, PagerDuty, Tailscale, GitHub | Resend Pro $20 past 3,000 a month; PagerDuty free for 5 users; Tailscale and GitHub on the plans the owner builds on                                                                     |

Where the company with no money could pay less, for the owner, since only its money and its accounts choose:

| [INDEX] | [OPTION]                                   | [COST]                                                                                                                                                                                            |
| :-----: | :----------------------------------------- | :------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
|  [01]   | Self-hosted Zitadel, as drafted            | CPX22 at €16.99; the directory takes about 420 MiB with its store, 58% of day one's idle memory                                                                                                   |
|  [02]   | `zitadel.cloud()` in the backend's `forms` | One more sign-up, free to 100 daily active users; day one near 310 MiB, which a CPX12 of 2 GB at €9.99 holds idle; whether its free plan takes a custom domain, which passkeys bind to, is unread |

## [05]-[QUESTIONS]

### [05.1]-[SETTLED_BETWEEN_TOPICS]

Each place where the topic files, or one of them and the second round's draft, state one thing two ways, and the one form this round takes:

| [INDEX] | [QUESTION]                        | [ONE_SIDE]                                                                                                                                  | [OTHER_SIDE]                                                                                                 | [FORM]                                                                                                                                            | [FACT]                                                                                                                                                           |
| :-----: | :-------------------------------- | :------------------------------------------------------------------------------------------------------------------------------------------ | :----------------------------------------------------------------------------------------------------------- | :------------------------------------------------------------------------------------------------------------------------------------------------ | :--------------------------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | Root of vendors                   | `account` record (`growth.md`, `integrations.md`, `delivery.md`, `observation.md`)                                                          | `vendors` list and derived slots (this file, round two)                                                      | `network` and `forms` on the backend, every other slot derived and recorded (second round: a `vendors` list hid its slots behind a catalog order) | Each `account` field but `network` and `secrets` repeats a fact the definition holds (`SHAPE.md:109`, zones in environments)                                     |
|  [02]   | Private network                   | WireGuard the engine writes (round two [new-3])                                                                                             | Tailscale, joined by recipe (`growth.md` [new-4])                                                            | Tailscale under `vendors`, `growth.md`'s recipe                                                                                                   | Owner's ruling of 2026-11-24 (`growth.md` section 08); a recipe ran on two Docker machines                                                                       |
|  [03]   | Secret store                      | Doppler (`integrations.md`, `delivery.md`)                                                                                                  | age over the state bucket (round two)                                                                        | age over the state bucket as the self-hosted form, to age keys each operator's first command makes; Doppler its hosted form in `forms`            | A bare definition with machines stays valid with no secret vendor; age 1.3.2 decrypts from a key file alone, never through `ssh-agent`                           |
|  [04]   | Where placement is stated         | `on` of every thing, a hard constraint (`growth.md` [new-2])                                                                                | `place` rows alone (round two)                                                                               | `place(thing, { on, replicas })` alone                                                                                                            | `SHAPE.md` rule [04]: one concept, one word; a process row cannot hold `on`, so `place` is needed either way                                                     |
|  [05]   | A move of stored data             | `moves` rows written and removed (`growth.md` [new-14])                                                                                     | Derived from the diff (round two [new-9])                                                                    | Derived and shown by the plan, the source retired with its data until `zirbana delete`                                                            | A row restates the diff; `DESIGN.md:1039` already makes removal a retirement and deletion a separate act                                                         |
|  [06]   | Registry under a cluster          | Zot storing blobs in the state bucket (round two [new-4])                                                                                   | K3s's embedded registry, a tar on two nodes (`growth.md` [new-10])                                           | Embedded registry                                                                                                                                 | A pod pulled an image dropped on the server in 263 ms with no registry; Zot was never run                                                                        |
|  [07]   | Certificates                      | One issue per environment (round two)                                                                                                       | One per name, Origin CA where proxied (`growth.md` [new-7]); a wildcard per preview (`delivery.md` [new-10]) | Per name by DNS-01, Origin CA where proxied, one wildcard for each `each` environment's copies                                                    | Let's Encrypt's 5 per exact set and 50 per domain a week; a changed set reissues every name of one certificate                                                   |
|  [08]   | Identity                          | One named request two apps hold (round two)                                                                                                 | A request per app, a directory per environment (`integrations.md` [new-1])                                   | A request per app; `callback` makes a sign-in client; the directory's values on `instance(identity, ...)`                                         | Zitadel lists every client of one project in `aud`, so one shared client lets one app's token pass at another                                                    |
|  [09]   | Hosts of parts                    | Stated routes (round two)                                                                                                                   | Derived `auth.<environment>.<zone>`, `hooks.<environment>.<zone>` (`integrations.md` [new-14])               | Hosts users see are routes, derived where none is stated; hosts only vendors see are derived alone; an environment's `label` prefixes both        | A passkey binds to its relying party's domain, so the directory's host is a person's fact; Stripe alone reads `hooks.`                                           |
|  [10]   | Mail domain                       | The apex, DMARC `p=none` where absent (round two)                                                                                           | `mail.<environment>.<zone>`, `p=reject` (`integrations.md` [new-5])                                          | `mail.<zone>` once per zone, `p=reject` there, the apex untouched                                                                                 | RFC 9989 fits `p=reject` to a transactional domain alone; Resend advises a subdomain; an environment label in a From address is a user-visible leak              |
|  [11]   | Stripe events                     | Snapshot events with a pinned `version` (round two [new-14])                                                                                | Thin events, no version (`integrations.md` [new-6])                                                          | Thin events through `stripe.events([...])`                                                                                                        | Stripe recommends thin events for a new integration, and a pinned version needed a second endpoint at each change                                                |
|  [12]   | Where an event is received        | A receiver at a stated route (round two)                                                                                                    | The relay, a daemon with a database of its own (`integrations.md` [new-7])                                   | The relay                                                                                                                                         | An internet-facing process holds no role in an app's database, and GitHub never retries                                                                          |
|  [13]   | Observation on day one            | Grafana Cloud's form (round two)                                                                                                            | Self-hosted with no row (`observation.md` [new-1])                                                           | Self-hosted, Grafana on demand on every environment                                                                                               | An outside probe reports a dead machine with no store up; section 04.2 holds the members in 4 GB                                                                 |
|  [14]   | Who evaluates alert rules         | Grafana on machines, vmalert on `local` (`observation.md` [U14])                                                                            | One evaluator owed                                                                                           | vmalert over VictoriaMetrics everywhere, Alertmanager routing, the relay opening issues                                                           | Every rule is PromQL over metrics (`observation.md` [new-11]); Alertmanager takes PagerDuty, mail, and webhooks; Grafana's `for` counts only its own evaluations |
|  [15]   | Credential of the alert path      | A fine-grained token or a GitHub App, the owner's (`observation.md` 05.9 [02])                                                              | None                                                                                                         | A GitHub App made at the first apply, also holding repository settings and Actions secrets                                                        | An installation token is minted from the App's key with no expiry a person renews                                                                                |
|  [16]   | Backups                           | Weekly full, 14 days, the append-only file copied (round two)                                                                               | Daily full, 7 days, `valkey-cli --rdb`, tried on the runner (`delivery.md` [new-12], [new-14])               | `delivery.md`'s                                                                                                                                   | `delivery.md` second round, faults [05] to [07]                                                                                                                  |
|  [17]   | `backup` field                    | Derived first target, `backup` for more (round two)                                                                                         | A list of at least one target (`delivery.md` [new-12])                                                       | First target derived at the state vendor, `backup` lists further targets                                                                          | The state vendor already holds a bucket every environment needs                                                                                                  |
|  [18]   | A run per release                 | `once` with `command` (round two)                                                                                                           | `entry` as a list with `once` (`delivery.md` [new-8])                                                        | `entry` as a list                                                                                                                                 | `command` beside `entry` is a second form (`delivery.md` fault [14])                                                                                             |
|  [19]   | Sharing a queue                   | A reference `api.needs.jobs`, its declarer receiving (round two [new-16])                                                                   | Named values two apps hold, the app running a worker receiving (`work-model.md` [new-2])                     | Named values; a private queue turned named is renamed in place by the plan                                                                        | Round two's own AI product had the declarer send and the other receive, and a reference cycle reads an uninitialized `const`                                     |
|  [20]   | Preview names                     | `<subdomain>-pr-<n>` (round two)                                                                                                            | `pr-<n>-<subdomain>` under one wildcard (`delivery.md` [new-10])                                             | `delivery.md`'s                                                                                                                                   | One wildcard per environment covers every copy                                                                                                                   |
|  [21]   | Valkey                            | One server, a user per app (round two)                                                                                                      | A server per app and category (`work-model.md` [new-10])                                                     | `work-model.md`'s                                                                                                                                 | One share filling a server refused 690 of 1,000 sets of another                                                                                                  |
|  [22]   | A placed telemetry instance       | `instance(telemetry, 'main', { on })` (`observation.md`)                                                                                    | `place` alone (this round)                                                                                   | `place(telemetry, { on })`, and `retention` on the instance                                                                                       | Row [04]                                                                                                                                                         |
|  [23]   | Copies of a stateful instance     | `instance(..., { replicas })` (round two)                                                                                                   | Copies on a `place` row                                                                                      | `place(postgres, { replicas })`                                                                                                                   | One word for copies of every placed thing                                                                                                                        |
|  [24]   | A hosted form lacking an option   | Refused naming the environment's `forms` (round two [new-8])                                                                                | Refused naming the vendors that hold it (`growth.md` [new-13])                                               | Both: the `forms` value, the request, and the vendors that hold the option                                                                        | Each answers a different reader                                                                                                                                  |
|  [25]   | Plan tiers and credential readers | GitHub Team for a develop role (round two 07.2 [01]); Tailscale Standard and who reads the write credential (`delivery.md` 05.8 [05], [06]) | None                                                                                                         | Removed                                                                                                                                           | Owner's ruling of 2026-11-24: a free or personal plan counts as its full plan, and who can read a credential is never raised                                     |

Three reports committed after `BASE` read this file's round-two draft and two topic files; each fault that reaches the whole definition, landed or refused:

| [INDEX] | [FAULT]                                                                                               | [OUTCOME]                                                                                                                                                                                                                                         |
| :-----: | :---------------------------------------------------------------------------------------------------- | :------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
|  [01]   | `behind/product.md` F9 (1): WireGuard against the owner's Tailscale                                   | Landed: row [02] above, [new-2]                                                                                                                                                                                                                   |
|  [02]   | `behind/product.md` F9 (2), `behind/second-round-growth.md` F1 and section 05: stated moves           | Refused for the row, landed for the contract: a `move` row restates the diff the merge approved, and `DESIGN.md:1039` keeps deletion a separate act; F1's verification, fence, recorded phase, refused revert, and retained source enter [new-5]  |
|  [03]   | `behind/product.md` F9 (3), (4): keep `account` and `on`, as least rework                             | Refused: its reason is the rework of landed code, which the brief puts below the form; every `account` field but two repeats a fact (row [01] above), and `on` beside `place` is two words for one concept                                        |
|  [04]   | `behind/product.md` F10 (1), (2), (4), (5): embedded registry, `entry` list, Origin CA, preview names | Landed: rows [06], [07], [18], [20] above                                                                                                                                                                                                         |
|  [05]   | `behind/product.md` F10 (3): an explicit `backup` list                                                | Refused: the state vendor's bucket exists for every backend with machines, so a stated first target repeats it; [new-13]                                                                                                                          |
|  [06]   | `behind/product.md` F11: queues, identity's seven values, thin events, mail's six values              | Landed: rows [08], [11], [19]; identity's values by role in [new-7], mail's in [new-8]                                                                                                                                                            |
|  [07]   | `behind/product.md` F12: Tailscale SSH, `WhoIs`, an exit node for egress                              | Landed for SSH and machine identity in [new-2]; egress by an exit node is section 05.3 row [12]                                                                                                                                                   |
|  [08]   | `behind/product.md` F15: one evaluator, Victoria as telemetry's store                                 | Landed: row [14], [new-10]                                                                                                                                                                                                                        |
|  [09]   | `behind/second-round-growth.md` F2: Upstash fails kept KV's and a stream's contracts                  | Landed: no hosted form of `kv()` or a stream enters the grown company; a hosted form enters only holding its category's contract, one category per builder                                                                                        |
|  [10]   | `behind/second-round-growth.md` F3: tailnet policy and ranges have no owner                           | Landed: [new-2]                                                                                                                                                                                                                                   |
|  [11]   | `behind/second-round-growth.md` F4: residency is more than machines                                   | Landed: section 02.4 notes, section 05.3 row [05]                                                                                                                                                                                                 |
|  [12]   | `behind/second-round-growth.md` F5, F6, F8, F9, F10                                                   | Stand in `growth.md`'s own revision: the worked cluster here sits in one location, and process `keep` narrows by [new-17]; Jobs, scheduler constraints, endpoint health, and edge per host are lifecycle and routing work of phases [07] and [11] |
|  [13]   | `behind/second-round-growth.md` F7: a shared instance's restore boundary                              | Landed: section 03.5 row [01], and the plan lists every request sharing an instance with the limits and restore point they share                                                                                                                  |
|  [14]   | `behind/second-round-growth.md` F11: an embedded mirror is no durable registry                        | Landed: section 02.7 row [19], release images kept as archives in the backup bucket                                                                                                                                                               |
|  [15]   | `behind/second-round-integrations.md` F1: moving to Zitadel Cloud loses passkeys                      | Landed: the grown company keeps its self-hosted directory, moving its store alone, which logical replication carries whole                                                                                                                        |
|  [16]   | `behind/second-round-integrations.md` F2: a cell needs no second Stripe account                       | Landed: section 02.4 notes                                                                                                                                                                                                                        |
|  [17]   | `behind/second-round-integrations.md` F4: relay and Svix on one instance                              | Landed: the relay's instance is its own and Svix takes another (section 04.2 row [08])                                                                                                                                                            |
|  [18]   | `behind/second-round-integrations.md` F5: thin event names                                            | Landed: `v1.checkout.session.completed` and `v1.invoice.paid` in every sketch; a forwarded event older than Stripe's 30 days of retrieval goes to the queue's dead place                                                                          |
|  [19]   | `behind/second-round-integrations.md` F6, F7, F8                                                      | Landed: [new-7], [new-8]                                                                                                                                                                                                                          |
|  [20]   | `behind/second-round-integrations.md` F10: Doppler's identities on Team alone; master keys            | Plan tier refused by the owner's ruling of 2026-11-24; master keys landed in section 03.3 row [05]                                                                                                                                                |
|  [21]   | `behind/second-round-integrations.md` F3, F9, F11                                                     | Stand in `integrations.md`'s own revision: outbound identity of sender, recipient, and key; VAPID per sender shared by cells; directory events not durable until a recovery contract holds                                                        |

### [05.2]-[CLOSED]

| [INDEX] | [ROW]                                          | [ANSWER]                                                                                                                                                    |
| :-----: | :--------------------------------------------- | :---------------------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | `STANDARD.md` [193]                            | Every category of `coverage.md` section 02 has a request, a field, a vendor value, or no line in section 02.6                                               |
|  [02]   | `STANDARD.md` [194]                            | Each line of `coverage.md` section 05 meets a form in section 02.4 and `growth.md` section 05                                                               |
|  [03]   | `STANDARD.md` [182]                            | A queue's `URL` is its app's database (`work-model.md` [new-1], [new-3])                                                                                    |
|  [04]   | `STANDARD.md` [198], its two choices and [U14] | Issues in the definition's repository through the relay and a GitHub App, one evaluator (rows [14], [15] above)                                             |
|  [05]   | Round two 07.2 [03], operators' keys           | age 1.3.2 encrypted to `ssh-ed25519` and `ssh-rsa` and ignored ECDSA, but decrypts from a key file alone, so operators take age keys of their own ([new-3]) |
|  [06]   | Round two 07.2 [04], Stripe restricted keys    | Stripe makes no scoped key by API (`integrations.md` [new-11]), so the app holds the account key as `API_KEY`                                               |
|  [07]   | Round two 07.2 [06], the directory member      | Zitadel (`integrations.md` 05 [01])                                                                                                                         |
|  [08]   | Round two 07.2 [07], a dead machine            | The outside probe reports through the issue path with no store up (`observation.md` [new-9])                                                                |
|  [09]   | Round two 07.2 [15], IPv4 in cost              | `plan` prices from Hetzner's `GET /v1/pricing` with the project token (`delivery.md` [new-16])                                                              |
|  [10]   | Round two 07.2 [02], 4 GB                      | Day one's self-hosted members idled at about 730 MiB together, 1,000 with Grafana open (section 04.2)                                                       |

### [05.3]-[OPEN]

| [INDEX] | [QUESTION]                                                                                                                                                                  | [CLOSED_BY]                                                                                                    |
| :-----: | :-------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :------------------------------------------------------------------------------------------------------------- |
|  [01]   | Whether GitHub's manifest flow creates and installs the App from a CLI's local redirect                                                                                     | One run against a throwaway repository, its key read back and an installation token minted                     |
|  [02]   | Whether a Cloudflare Worker mints an installation token and opens an issue each minute                                                                                      | One Worker on the owner's account (`observation.md` [U7])                                                      |
|  [03]   | Whether vmalert's notifications reach Alertmanager, its webhook the relay, and Grafana Cloud takes the same rule files                                                      | One rule fired on a machine stand-in, and one `mimirtool rules load` on a free stack                           |
|  [04]   | Which preview copy receives a Stripe sandbox event on the one sandbox endpoint                                                                                              | A trial of routing by a metadata key the checkout sets and the relay reads                                     |
|  [05]   | How an app of one environment reaches a process of another, for cells                                                                                                       | A drafted `needs` form across environments, held against the tenant SaaS of section 05.4                       |
|  [06]   | Whether every kernel prints a builder passed uncalled as its word                                                                                                           | The generator's golden case of `route(identity, ...)` in TypeScript, Python, and C#                            |
|  [07]   | Whether derived placement stays the same across engine releases                                                                                                             | A golden test of placement from a fixed recorded state                                                         |
|  [08]   | Whether .NET 11 file-based apps compile a second `.cs` file                                                                                                                 | `dotnet run backend.cs` with a second file                                                                     |
|  [09]   | What `cache` of a source is renamed to, beside the `cache()` request                                                                                                        | The next pass over `SHAPE.md` section 03.3                                                                     |
|  [10]   | Whether renaming an environment moves its state or recreates it                                                                                                             | A drafted decision of a recorded identity per environment, before phase [07]                                   |
|  [11]   | Whether Resend shares one domain's sending across two accounts' keys, for cells                                                                                             | Resend's domain API reference                                                                                  |
|  [12]   | Whether a fixed egress address is a Tailscale exit node of the environment                                                                                                  | A drafted form held against the ledger's partner banks, and one exit node's address read from a joined machine |
|  [13]   | Whether a derived move verifies a target against its source's catalog in bounded time                                                                                       | A move of a 10 GB database with large objects refused and one without them verified, under load                |
|  [14]   | Whether R2's bucket lock rules hold on its free plan, and whether an Object Read & Write token deletes                                                                      | R2's pricing page, and one `DeleteObject` under such a token on a locked bucket                                |
|  [15]   | What moving a personal repository into the organization `github.team` needs does to the repository slot and the App's installation                                          | Transfer of a throwaway repository with the App installed, then `gh api /repos/<o>/<r>/installation`           |
|  [16]   | Whether every path of an app's declaration is read from its declaring file, where `python('./apps/api')` reads from the root and `structure: './sql'` from the app's folder | The next pass over `SHAPE.md` section 03.3, one base for both                                                  |
|  [17]   | Whether Hetzner sells CPX22 in `hel1` through its API, where one page read on 2026-11-25 showed every CPX plan unavailable                                                  | `GET /v1/datacenters` with a token, each datacenter's available server types                                   |

### [05.4]-[COMPANIES]

The ten companies of `coverage.md` section 01 against the integrated form:

| [INDEX] | [COMPANY]          | [SERVED_WITH_NO_SECOND_FILE]                                                                                  | [GAP]                                                                |
| :-----: | :----------------- | :------------------------------------------------------------------------------------------------------------ | :------------------------------------------------------------------- |
|  [01]   | Marketplace        | `stripe.events` with `connect`, `place` copies over machines, staging before production                       | Websocket drain on a release, canary by a metric                     |
|  [02]   | Tenant SaaS        | Directory with `organizations`, a cell per region by environment, `of` for one sign-in                        | Workspace-to-cell routing table, row [05] of 05.3                    |
|  [03]   | AI product         | A named `jobs` queue between a Node API and a Python indexer, `gpus` and `memory` of a process, a GPU machine | Durable steps (`work-model.md` [new-8]), model gateway               |
|  [04]   | Ledger             | Completion in the posting's transaction, daily tried restore, cells as environments                           | Fixed egress address (section 05.3 row [12]), mutual TLS to partners |
|  [05]   | Device fleet       | Commands by queue, operators by the directory                                                                 | TCP routes, a device CA, time series                                 |
|  [06]   | Media pipeline     | Named queues between upload, transcode, and thumbnail apps, `place` pools with `on`                           | Spot capacity, a CDN in front of a bucket                            |
|  [07]   | Analytics product  | Telemetry and an analytical `clickhouse()` as two members                                                     | ClickHouse has no phase                                              |
|  [08]   | Mobile backend     | `push()` with APNs and FCM, Sign in with Apple through `logins`, a native client                              | SQLite per user                                                      |
|  [09]   | Shop               | The day-one form whole, `mail({ receive })` for replies, previews                                             | None read                                                            |
|  [10]   | Developer platform | `webhooks()` with Svix's attempt log, staged release with a checked revert                                    | Rate limits and keys for its own customers                           |

### [05.5]-[A_COMPANY_THAT_BREAKS_IT]

The central assumption is that compute is a machine an environment holds, so every part, join, and probe can sit beside it. A company built on a vendor's functions breaks it: an edge app on Cloudflare Workers with its queue on Cloudflare Queues and its sessions in Workers KV. Traced through the form:
- Its stores, directory, mail, vendor events, and observation's outside probe each have a form, since none needs its compute: R2 for objects, `neon.postgres()` for its data, Zitadel or Zitadel Cloud, Resend, the relay on a machine it would not otherwise run
- Its compute has none: running a worker as a vendor's function is outside the first spec (`BRIEF.md` decision [34]), and Cloudflare Queues renews no lease and dedups nothing, so it fails the queue's contract (`growth.md` section 03.6)
- Its sessions fail the kept key-value contract: Workers KV is eventually consistent and fails a lock (`growth.md` section 03.6)
- So the form serves that company only by a machine it did not want, the relay's and the telemetry's; the step that closes it is a function form of a process, a design of its own after the first spec, and nothing here blocks it, since a process row names no machine

## [06]-[DRAFTED_ROWS]

Rows in the form of `DESIGN.md` section 16. Each topic file's own drafted rows stand as their files state them, except where a row below replaces or amends one:

> | [new-1] | A backend states `network` where it has machines and `forms`, each category's form in every environment with machines, an environment's `forms` stating only a form that differs; each slot of the backend takes its form from those values or its self-hosted form: the repository from the Git remote, DNS from the environments' zones, stored state and every environment's first backup target at the object storage form of the backend's `forms`, else the one vendor of the backend offering object storage, two such vendors refused at check naming both and the `forms` value that chooses, the registry derived, and the secret store self-hosted unless `forms` names a hosted one; each choice is recorded at the first apply and printed by that plan, and a later change of a slot's value is a move the plan shows; the state bucket's own key sits outside the secret store; `account` and `vendors` leave; replaces decisions [162] and [180] and `BRIEF.md` decision [29]'s one bucket stated, and amends `growth.md` [new-4], `integrations.md` [new-4] and [new-12], and `delivery.md` [new-3] and [new-4] where they name `account` or one environment's forms | Every field of `account` but the tailnet and a hosted secret store repeats a fact the definition holds: the repository is its Git remote (`SHAPE.md:109`), zones sit on environments, and a bucket is at a vendor a value names; a form stated in one environment and read by every other, as R2's state slot and the one mail vendor were, gives a value a scope its field does not show, and `BRIEF.md` section 04 places each choice at its highest level (design-whole-3 second round: by-hand F5, growth F4, newcomer F1, F2) |

> | [new-2] | A backend with machines states `network: tailscale.tailnet()`, and every machine and CI join it by `growth.md` [new-4]'s recipe, amended: each environment's subnets are allocated without overlap across every backend that joins the tailnet and recorded, the policy is reconciled at the tailnet's scope keeping every rule and grant the engine did not write, a machine's network is a prerequisite each container's start waits on rather than a unit after Docker, operators and CI reach machines by Tailscale SSH rules in that policy (`accept` for CI's tag, `check` for a person), and a process's machine identity is its node's `WhoIs`; replaces this file's round-two [new-3], decision [44]'s optional network, and the GitHub keys in `authorized_keys` of round two | Owner's ruling of 2026-11-24 keeps Tailscale as the member on its personal plan as a full plan (`growth.md` section 08), and a tailnet stated with the first machine lets a second add no row (`BRIEF.md` section 08 row [12]); `tailscale_acl` writes the whole policy of a tailnet and a fixed `/16` holds 256 subnets (`behind/second-round-growth.md` F3), Docker restores containers inside its own start before any later unit runs (same F3, `moby@docker-v29.10.1:daemon/daemon.go#L545-L649`), and Tailscale SSH and `WhoIs` already sit in the member (`behind/product.md` F12) |

> | [new-3] | The secret store's self-hosted form is records in the state bucket encrypted by age to each operator's age key, which the engine makes at that person's first command and keeps in the OS keychain, its recipient added to the store's record by a merged change, and to CI's own age key, an Actions secret the first apply writes; its hosted form is `doppler.project()` in the backend's `forms`, under which `integrations.md` [new-12]'s federated identity serves CI; people are the repository's owners and collaborators, or an organization's members, recorded and changed by a plan line, `access` narrowing an environment by `grant(team, role)` | age 1.3.2 here encrypted to and decrypted with an ed25519 and an RSA key and ignored an ECDSA key as unsupported, and decrypts from a key file alone, refusing a key held by `ssh-agent` with "unknown identity type" (design-whole-3 by-hand trial), so a key in 1Password, the Secure Enclave, or a security key is listed on GitHub and can never decrypt; a bare definition with machines needs no secret vendor |

> | [new-4] | `place(thing, { on, replicas })` is the one placement word: `thing` is a process, a container, a daemon, an instance value, or a part's builder passed uncalled for the environment's derived instance, which for `postgres` is `main`, the instance serving apps' requests, beside the directory's `identity` and the relay's `relay`, each placed by its own name; `on` is a hard constraint, a node selector under `'cluster'`; `replicas` is the total copies, a stateful instance's being its primary and its standbys; what no row places is placed by `growth.md` [new-1] and recorded; `on` of an environment, instance, container, and daemon, `replicas` of a process row, and `replicas` of an instance leave; replaces `growth.md` [new-2] and [new-3] and amends [new-1], [new-12], `observation.md` [new-1], and decision [109], whose one derived instance per category and member becomes `main` beside the instances members own | One concept takes one word (`SHAPE.md` rule [04]), and an app's process can only be placed by a row of its environment, so a second word for parts and containers would be a second form of one fact |

> | [new-5] | A change of a stateful instance's machine or form is a move the plan derives, by the member's method of `growth.md` [new-14], shows with its phase, and carries out over the applies that follow the merge: the engine records source and target apart from later definition changes, verifies the initial copy, fences the source's writes at the server (`NOLOGIN` and termination, PgBouncer `PAUSE`), verifies the final copy against the source's catalog, repoints connections, and resumes from its recorded phase after an interruption; a diff that reverts the change while the move is unfinished is refused by name; a move is refused where the member's method cannot carry what the source holds (large objects, a structure change in the same release under logical replication); the source is retired with its volume and backups, and `zirbana delete <instance>` deletes it only after the target's first tried restore; replaces `growth.md` [new-14]'s `moves` rows and amends `BRIEF.md` section 05's "a declared value with its own shape" and section 08 rows [03], [04], [13], [18]'s "stated move", which the owner sees | A `moves` row restates the diff that already changed the form or machine, and `DESIGN.md:1039` already makes removal a retirement and deletion a separate stated act, which is the consent `growth.md` asked of a row's removal |

> | [new-6] | A host users see is a route: `route(identity, { subdomain })` names the environment's directory, and with none stated its host is `auth`; a host only a vendor sees is derived, `hooks`; an environment's `label` prefixes each of its names, its routes', the directory's, and the relay's, as `<label>`, `<label>-<subdomain>`, or `<subdomain>-<label>` for a derived host, all one level under the zone, so two environments share one route list; two names one zone holds twice are refused at check naming both; amends `integrations.md` [new-14] and [new-3], whose `subdomain` of the directory instance leaves | A passkey binds to the directory's domain, so its host is a person's fact a later rename breaks, Stripe alone reads the relay's host, and four rules that put an environment's name into a host (derived, preview, by hand, none) collapse to one prefix (design-whole-3 newcomer F8, growth F7) |

> | [new-7] | An identity request states the protocol role its app holds: `identity()` is a resource server, a project whose tokens the app checks, given `ISSUER`, `DISCOVERY_URL`, `JWKS_URL`, and `AUDIENCE`; `identity({ callback })` adds a sign-in client, confidential with `CLIENT_ID`, `CLIENT_SECRET`, and `CALLBACK` on an app with a process, public with PKCE and no `CLIENT_SECRET` on a `files` app, which holds no secret; `identity({ native: [...] })` adds a native client for the redirects it lists; the directory's values sit on `instance(identity, 'main', { logins, organizations, of })`, `logins` defaulting to `passkey` and `password`; amends `integrations.md` [new-1] and [new-2] | An app that signs no one in needs a project for its audience and no client, whose unserved redirect would be a second meaning of one request; a client's kind is a protocol role, and a public client holds no secret (`behind/second-round-integrations.md` F6), so the one role a base decides is the one where a static app can hold none |

> | [new-8] | Mail sends from one domain per zone, `mail.<zone>`, registered once at the mail vendor, its records written into the zone, `_dmarc` there at `p=reject; adkim=s`, and the apex left as found; `mail({ from })` is a send link as `webhooks()` is: `send(mail, message)` writes in the sender's transaction, the relay submits it through the vendor's HTTPS API with retries and puts delivery, bounce, and complaint into the app's queue `<key>.events`, and SMTP values stay for a component that speaks SMTP alone, the directory among them; `receive` writes that domain's MX and gives the app a queue of messages to its `from` address, the relay fetching body and attachments with a receiving key; each environment takes keys scoped to that domain, `local` and previews capture mail in Mailpit, and `domain` of the form value names another, the apex taking DMARC `p=none` only where none exists; amends `integrations.md` [new-4] and [new-5] | RFC 9989 fits `p=reject` to a transactional domain alone, Resend advises a subdomain, and a domain per environment put the environment's name in every From address users read; DigitalOcean blocks port 587 on every Droplet and an app's own SMTP retry is a hand-written retry decision [72] refuses (`behind/second-round-integrations.md` F7, F8) |

> | [new-9] | A vendor's events are `<vendor>.events([...], { connect })` as `integrations.md` [new-6] states, by the vendor's own event type names (`v1.invoice.paid`); the relay writes each verified event to a table of its own database, which each receiving app's core lists in `SENDERS` and moves from, so the relay holds no role in an app's database; an event older than the vendor's retrieval window (Stripe's 30 days) goes to the queue's dead place; `stripe.payments` with `version`, round two's [new-14], leaves; amends `integrations.md` [new-7]'s forward through `queue-model.md` [new-4], which `work-model.md` [new-1] replaced | Thin events carry no object, so an app fetches each at its own SDK's version, and a pinned version needed a second endpoint at each change |

> | [new-10] | Alert rules are evaluated by one vmalert over VictoriaMetrics in every environment, `local` included; on machines Alertmanager sends every alert to the relay, which opens, comments on, and closes one issue per fingerprint in the definition's repository, and each `alerts` destination receives alerts of severity `page` (a route down, a 5xx rate, backup age, certificate age); under `grafana.cloud()` the same rule files and routes load into its ruler and alert manager; Grafana evaluates nothing and runs on demand in every environment, `expiring('1h', { renew: 'activity' })` from `connect telemetry`; replaces `observation.md` [new-8] and amends [new-1], [new-7], and [new-15] | Every rule is PromQL over metrics (`observation.md` [new-11]), so one evaluator reads every metric store, Alertmanager holds PagerDuty, mail, and webhook receivers, and a Grafana started on demand answered in 0.94 s on its kept volume (`observation.md` [L5]) |

> | [new-11] | The engine makes one GitHub App through GitHub's manifest flow at the first apply, installed on the definition's repository, its key in the secret store; it holds the repository's settings, Actions secrets and variables, and issues, the relay and the outside probe minting installation tokens from it | One credential a person confirms once, never renewed by hand, replaces a fine-grained token per use (`observation.md` 05.9 [02]) |

> | [new-12] | Two apps share a queue by holding one named value, and the app whose process runs a worker over it receives it (`work-model.md` [new-1] to [new-3]); a private queue an app turns into a named one under the same key is renamed in place by the plan; this file's round-two [new-16] leaves | A reference to another app's need forms a module cycle where two apps need each other, and its own example had the declarer send |

> | [new-13] | Every environment with machines backs up to a derived first target, `<backend>-<environment>-backup` at the state vendor, in the location its machines' region maps to, under a bucket lock rule of the full retention and a day, the state bucket under one of 30 days with each record written under a new key per revision; `backup` lists further targets the scheduled run copies to; each environment's tried restore runs on that environment's runner, a hosted one where it declares none; amends `delivery.md` [new-12]'s "a list of at least one target" and its key with no delete | The state vendor already holds the bucket every backend with machines needs; R2 keeps no object version and its write tokens may delete, so a lock and not a key refuses deletion (design-whole-3 by-hand F1); one backup bucket for every environment breaks a residency boundary (growth F5) |

> | [new-14] | `zone` is a field of an environment, every route of it answers under that zone, and `route(target, { subdomain, path, timeout, zone })` names a second zone by its `zone`; `route(zone, target)` of `SHAPE.md` section 03.5 is replaced | Every route of an environment names one zone in every sketch read, and mail and the directory read the same zone |

> | [new-15] | Every category's properties hold `TLS`, every `URL` names its TLS mode, and every PostgreSQL need holds `READ_URL`, connecting from day one as a role with `default_transaction_read_only = on` so a write through it fails in tests, equal in host to `URL` until a standby exists; the plan that adds a standby names each app holding `READ_URL` and states that its reads may now lag | A hosted form that requires TLS, or a standby added, otherwise changes app code (round two fault [02]); a read that sees its own write through `READ_URL` breaks with no edit once a standby lags (design-whole-3 second round: all three readers) |

> | [new-16] | In an environment with `each`, each copy's names take the label `pr-<number>` under the environment's one wildcard certificate, so one route list serves it and production; every copy shares the environment's directory, relay, and telemetry, registering its own clients and redirects by API, and takes a PostgreSQL and a Valkey of its own; `plan` refuses a copy past its machines' memory, printing how many fit; amends `delivery.md` [new-10] | Two routes of one zone and subdomain are refused across a backend; a directory per copy costs about 420 MiB with its store (section 04.2), so five copies fill a 4 GB machine, and Google accepts no wildcard redirect for a social login (design-whole-3 second round: all three readers) |

> | [new-18] | `github.runner()` serves the environment that declares it alone: its applies and scheduled work run there, and an environment declaring none runs on a hosted runner; amends `delivery.md` [new-4]'s one repository variable | A runner on staging's machine otherwise ran production's applies and restores, making staging a failure domain of production (design-whole-3 growth F5, newcomer F1) |

> | [new-17] | A process row holds `entry` as an argument list, `once`, `gpus`, `memory`, `cpus`, and `keep` of `ready` and `stop` alone, since a process restarts whenever it exits under every scheduling; containers and daemons keep the whole `keep`; amends `delivery.md` [new-8] and keeps round two's [new-7] | Workload controllers force `restartPolicy: Always` (`growth.md` section 03.5), and a run to completion is `once` |

Each topic file's drafted rows against these:

| [INDEX] | [FILE]                 | [STANDS]                                                                                            | [AMENDED_OR_REPLACED_HERE]                                                                                                          |
| :-----: | :--------------------- | :-------------------------------------------------------------------------------------------------- | :---------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | `queue-model.md`       | [new-2] in part, [new-5], [new-8]                                                                   | [new-1], [new-3], [new-4], [new-6], [new-7] by `work-model.md`'s rows                                                               |
|  [02]   | `work-model.md`        | [new-1] to [new-12]                                                                                 | None                                                                                                                                |
|  [03]   | `growth.md`            | [new-1], [new-5] to [new-10], [new-12], [new-15], each as `behind/second-round-growth.md` amends it | [new-2], [new-3] by [new-4]; [new-4] by [new-1], [new-2]; [new-14] by [new-5]; [new-11] by that report's F6; [new-13] by its F2     |
|  [04]   | `integrations.md`      | [new-2], [new-6], [new-8] to [new-13], each as `behind/second-round-integrations.md` amends it      | [new-1] by [new-7]; [new-3], [new-14] by [new-6]; [new-4], [new-5] by [new-8]; [new-7] by [new-9]; [new-12] by [new-3]              |
|  [05]   | `delivery.md`          | [new-1], [new-2], [new-5] to [new-7], [new-9], [new-11], [new-13] to [new-17]                       | [new-3] by [new-1]; [new-4] by [new-18]; [new-8] by [new-17]; [new-10] by [new-16]; [new-12] by [new-13]                            |
|  [06]   | `observation.md`       | [new-2] to [new-7], [new-9], [new-11] to [new-14], [new-16]                                         | [new-1] by [new-4], [new-10]; [new-8] by [new-10]; [new-15] by [new-10]                                                             |
|  [07]   | Round two of this file | [new-1], [new-2], [new-5] to [new-8], [new-10], [new-11], [new-13], [new-15] as amended             | [new-3] by [new-2]; [new-4] by `growth.md` [new-10]; [new-9] by [new-5]; [new-12] stands; [new-14] by [new-9]; [new-16] by [new-12] |

## [07]-[CHANGES]

### [07.1]-[SPECS]

| [INDEX] | [LINE]                                         | [CHANGE]                                                                                                                                                  |
| :-----: | :--------------------------------------------- | :-------------------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | `BRIEF.md:91`, row [01] of section 05          | Account leaves: the backend states `network` and `forms`, every other slot derived                                                                        |
|  [02]   | `BRIEF.md:82`                                  | Which machine: derived and recorded, a `place` row placing a thing elsewhere                                                                              |
|  [03]   | `BRIEF.md:127`, `:197`, `:198`, `:207`, `:212` | "A stated move" becomes "the move the plan derives and shows" (row [new-5])                                                                               |
|  [04]   | `SHAPE.md` section 02 rule [03]                | An app names a vendor only where its category has no standard interface (`stripe.events`)                                                                 |
|  [05]   | `SHAPE.md:72-112`                              | Section 02.1's root; lines 104 to 112 leave for rows [new-1] to [new-3]                                                                                   |
|  [06]   | `SHAPE.md:116-163`                             | Environment table: `zone`, `place`, `each`, `lifetime`, `access`, `alerts` enter; `on`, `servers` leave; `backup` further targets                         |
|  [07]   | `SHAPE.md:169-233`                             | `identity`, `mail`, `webhooks`, `push`, `<vendor>.events` among requests; `entry` a list; `once`, `gpus`, `memory`, `cpus`; `replicas` leaves line 229    |
|  [08]   | `SHAPE.md:282-295`                             | `keep` of a process narrows; lifetimes under a cluster are Jobs (`growth.md` [new-11]); a daemon with no row runs on every machine                        |
|  [09]   | `SHAPE.md:301-342`                             | Section 03.5 takes `place(thing, { on, replicas })` and `route(target, {...})`; lines 324 to 336 leave                                                    |
|  [10]   | `SHAPE.md:386-396`                             | Acts gain `rollback`, `restore`, `delete`, `ci`, `relay`, and `connect telemetry`                                                                         |
|  [11]   | `SHAPE.md:437-444`                             | `OTEL_*` beside `ZIRBANA_`; property lists of identity, mail, vendor events, webhooks, push; `TLS` and `READ_URL`                                         |
|  [12]   | `SHAPE.md:550-551`                             | A vendor's events are a queue the relay fills; durable steps enter the first build                                                                        |
|  [13]   | `SHAPE.md:802-817`                             | The layout gains `environments/` and its absent list a collector file, dashboards, alert rules, probes, a `.sops.yaml`, a webhook secret, and DNS records |
|  [14]   | `DESIGN.md:1039`                               | Stands, now naming `zirbana delete <instance>` as the separate act                                                                                        |

### [07.2]-[CODE]

Landed code each row reaches, read at `BASE`; each topic file lists its own lines, and these are the ones the integration adds or changes:

| [INDEX] | [FILE]                               | [CHANGE]                                                                                                                                                                                                                                                                                                                           |
| :-----: | :----------------------------------- | :--------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | `crates/document/src/account.rs`     | `Account` leaves for `network` and the backend's `forms`; the `NoStore` and `NoSecrets` refusals leave; `Form` gains `resend.mail`, `neon.postgres`, `grafana.cloud`, `zitadel.cloud`, `svix.cloud`                                                                                                                                |
|  [02]   | `crates/document/src/document.rs`    | `Document.account` becomes `network` and `forms` of the backend                                                                                                                                                                                                                                                                    |
|  [03]   | `crates/document/src/environment.rs` | `on` and `servers` leave; `zone`, `each`, `lifetime`, `access`, `alerts` enter; `backup` a list of further targets; `Place` takes four target kinds, `on`, and `replicas`; `Route` takes a part and a builder's word, `zone`, and `timeout`; `Instance` loses `on`, `keep`, and gains `logins`, `organizations`, `of`, `retention` |
|  [04]   | `crates/document/src/app.rs`         | `Process.replicas` leaves; `entry` a list; `once`, `gpus`, `memory`, `cpus` enter; `keep` narrows; `Request` gains `Identity`, `Mail`, `Webhooks`, `Push`, and `<vendor>.events`; `alerts` of an app                                                                                                                               |
|  [05]   | `crates/types/src/refusal.rs`        | `By::NoStore`, `By::NoSecrets`, `By::Unclustered`, `By::Routed` leave; `Field` gains the subjects of the new fields                                                                                                                                                                                                                |
|  [06]   | `crates/resolver/src/lib.rs`         | `placed` takes recorded placements as a value; slots derived; a move derived from a changed form or machine; the `On`, `Servers`, and `NoNetwork` refusals leave                                                                                                                                                                   |
|  [07]   | `crates/catalog/src/lib.rs`          | `Category` gains `Identity`, `Mail`, `Webhooks`, `Telemetry`; every property list gains `TLS`, a database's `READ_URL`, a queue's `SENDERS`                                                                                                                                                                                        |
|  [08]   | `crates/planner/src/docker.rs:119`   | `json-file` in place of `local` (`observation.md` [new-3])                                                                                                                                                                                                                                                                         |
|  [09]   | `crates/providers/src`               | `resend`, `stripe`, `neon`, `grafana`, `tailscale`, `zitadel`, `svix` files; `cloudflare` and `hetzner` state the slots they offer                                                                                                                                                                                                 |
|  [10]   | `crates/cli`                         | Subcommands `relay`, `ci`, `rollback`, `restore`, `delete`                                                                                                                                                                                                                                                                         |

## [08]-[PHASE]

Rows [new-1] to [new-7], [new-14], [new-15], and [new-17] change `document`, `types`, `catalog`, and `resolver` before phase [07] reads them, since phase [07] builds the first machine on `account`, `on`, and an optional `network`. One reshape phase, [R], runs before phase [07]'s front, each slice test-first:

| [INDEX] | [SLICE]                                                                                                                                              | [WAITS_ON]                        |
| :-----: | :--------------------------------------------------------------------------------------------------------------------------------------------------- | :-------------------------------- |
|  [01]   | `document` and `types`: `network` and `forms` of the backend, `label`, environment fields, `place`, process fields, requests, golden documents first | Rows accepted                     |
|  [02]   | `catalog`: `TLS`, `READ_URL`, `SENDERS`, the new categories' property lists                                                                          | Beside slice [01]                 |
|  [03]   | Generators: the new builders in TypeScript and Python, a builder passed uncalled                                                                     | Slice [01], section 05.3 row [06] |
|  [04]   | `resolver`: slots, placement from a recorded value, `main` as a derived instance's name, derived moves, the refusals of [new-4] and [new-6]          | Slices [01], [02]                 |
|  [05]   | Phase [07]'s plan rebased on slices [01] to [04], its S6 holding the tailnet join and CoreDNS                                                        | Slice [04]                        |

Then, in the order each topic file plans, each now reading these rows:
- Phase [07], one machine, with `growth.md` section 07 slices [03] to [06] and `delivery.md`'s three pieces in S8, S13, and S15
- Observation `[O1]` to `[O3]` beside phase [07], its alerts slice taking row [new-10] and waiting on section 05.3 row [03]
- Integrations, after phase [07] and beside phase [08], its slices of `integrations.md` section 07 reading rows [new-6] to [new-9] and [new-11]
- Delivery, phase [08], with `delivery.md` section 07's slices
- Worker `[W2]` to `[W4]`, with `work-model.md` section 07's slices
- Hosted forms in phase [10] and the cluster in phase [11], as `growth.md` section 07 orders them

## [09]-[SECOND_ROUND]

Three fresh Opus readers took the draft and its purpose with none of this author's reasons, one building Tally by hand with today's tools, one growing it step by step, one reading it as a new engineer; each returned `fix` and none `overturn`. What each fault changed, all landed but where a row says refused:

| [INDEX] | [FAULT]                                                                                                                            | [BY]                               | [LANDED_AS]                                                                                                           |
| :-----: | :--------------------------------------------------------------------------------------------------------------------------------- | :--------------------------------- | :-------------------------------------------------------------------------------------------------------------------- |
|  [01]   | A form stated in production's `forms` set backend-wide slots and the one mail vendor, while staging and previews fell to SeaweedFS | By hand F5, growth F4, newcomer F1 | `forms` on the backend, an environment's stating a difference, [new-1]                                                |
|  [02]   | `vendors` read as every vendor and hid each slot behind a catalog order                                                            | Newcomer F2                        | `network` of the backend, `vendors` leaves, two candidates refused by name, [new-1], [new-2]                          |
|  [03]   | Three derived PostgreSQL instances left `place(postgres, ...)` and decision [109] naming no one                                    | All three                          | `main`, `identity`, `relay`, a builder naming `main`, [new-4]                                                         |
|  [04]   | A preview copy took a directory and a relay of its own, about 600 MiB a copy                                                       | All three                          | Copies share them, refused past memory, [new-16]                                                                      |
|  [05]   | Four ways an environment's name entered a host, staging restating three routes                                                     | Growth F7, newcomer F8             | `label`, one prefix for every name, [new-6]                                                                           |
|  [06]   | One backup bucket, one mail registration, `of`, and a runner on staging broke residency and failure domains                        | Growth F5, newcomer F1             | Backup per environment in its location, tried restores and runners per environment, `of`'s caveat, [new-13], [new-18] |
|  [07]   | R2 keeps no object version and its write tokens may delete, so "a key with no delete" held nothing                                 | By hand F1                         | Bucket lock rules, revisions under new keys, a sharing row, [new-13]                                                  |
|  [08]   | age decrypts from a key file alone, so agent-held operator keys never decrypt                                                      | By hand F2, with a run             | Age keys per operator in the OS keychain, [new-3]                                                                     |
|  [09]   | A region's machine took a public record and a proxy, sending Europeans to Ashburn                                                  | Growth F1                          | A Cloudflare Tunnel and region-first proxy lists, section 02.4 row [05]                                               |
|  [10]   | A standby in `ash` has no form once PostgreSQL is at Neon                                                                          | Growth F2                          | Steps applied alone, a standby outside a vendor's region refused                                                      |
|  [11]   | Cells were claimed served while their forward between environments has no form and `integrations.md` [new-6] refuses them          | All three                          | Row [06] marked not served until section 05.3 row [05]                                                                |
|  [12]   | `READ_URL` reading its own writes on day one breaks once a standby lags                                                            | All three                          | A read-only role from day one, the plan naming each reader, [new-15]                                                  |
|  [13]   | The relay reached apps through a form `work-model.md` replaced                                                                     | By hand F7                         | A relay table each receiving core moves from, [new-9]                                                                 |
|  [14]   | `local` had no Stripe events; a reply to `mail.` bounced; a pager replaced issues                                                  | Newcomer F5, F7, F10               | Sandbox event list read under `local`, a plan warning, issues always with page routes beside, [new-10]                |
|  [15]   | No member moves telemetry history into a vendor                                                                                    | Growth F8                          | Source read-only until its retention ends, section 02.3                                                               |
|  [16]   | Grown cost absent; the directory takes 58% of day one                                                                              | By hand F8, F11                    | Grown cost rows, and the directory's form as the owner's money choice, section 04.3                                   |
|  [17]   | Exceptions grouped by type alone into a bundle's frames                                                                            | By hand F10                        | Top in-app frame and source maps, section 02.7 row [22]                                                               |
|  [18]   | Missing imports, `cpx21`'s price in `ash`, the order of `environments`, a repository moved to an organization, three path bases    | Newcomer F11, F12                  | Imports and price corrected, `each` out of the order, section 05.3 rows [15] to [17]                                  |
|  [19]   | Prefer the explicit `backup` list and a `moves` row                                                                                | Earlier reports, F9, F10           | Refused, section 05.1 rows [02], [05] of the reports' table                                                           |

The by-hand reader's comparison: Kamal 2.12, Better Auth passkeys, Stripe's `constructEvent`, Resend over Domain Connect, Grafana Cloud with Alloy, and Sentry's free plan make about 10 files in 6 formats and 280 lines, 7 sign-ups, and about 10 console steps, idling near 200 MiB on a CPX12; the definition makes 3 files and 41 lines, 6 sign-ups, and 7 console steps at 727 MiB on a CPX22. The hand build holds no point-in-time restore, tried restore, drift, preview, revert with no rebuild, durable vendor event, derived alert, or cluster with no rewrite, and holds inline passkeys on the apex, sign-in branding, and errors grouped by frame with source maps, the last of which row [17] lands.

What stood under all three: the day-one app files, network and the place word, derived moves, the relay and thin events, self-hosted observation with one evaluator, and Tailscale from day one. What none could settle: cells (section 05.3 row [05]), and the directory's memory against a hosted directory's sign-up, the owner's.

## [10]-[UNVERIFIED]

- Unverified: the relay's memory, since no build exists; its first slice's live case settles it
- Unverified: the GitHub App's manifest flow from a CLI, settled by section 05.3 row [01]
- Unverified: vmalert to Alertmanager to the relay, and Grafana Cloud loading the same files, settled by section 05.3 row [03]
- Unverified: a Cloudflare Worker's probe and its installation token, settled by section 05.3 row [02]
- Unverified: whether a security key's `sk-ssh-ed25519` key is one age reads; age's README names none, and one key on such a device settles it
- Unverified: the memory of section 04.2 under a real app's load and after an hour, settled by the same script with `IDLE=3600` and a load generator
- Unverified: Neon serving the work schema as plain SQL with role bounds, settled by `growth.md` section 05's pgmq trial on a free project
