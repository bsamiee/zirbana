# [SHAPE_WHOLE]

Design of the whole definition of one company built from nothing, every category of `research/coverage.md` inside it, written as `SHAPE.md` would become: one company of three people with no money at day one, the same company grown as differences alone, three companies that stress the form differently, the structure that keeps a large definition readable in three declaring languages, every word a consumer writes, the open rows it closes and raises, and replacement text for `SHAPE.md` with the landed code each change reaches. Specs and code were read at `HEAD` `18801d2` on 2026-11-24 through `git show`, and vendor facts that day from each vendor's pricing page and API reference. No container ran, since the session that asked for this file forbade one, so no memory figure here is measured by this file, and each row that needs one names its run. Of the part files, `work-tools.md` landed before the second round and `observation.md` and `delivery.md` during it, and each is read and reconciled; `work-model.md`, `growth.md`, and `integrations.md` had not landed at the third check, and each section resting on one of them says so and rests on this author's reading of `coverage.md`. Unlike other research files this one proposes forms, since the session that asked for it asked for one form per question, and each proposal is drafted as a row of section 09 for the directing session to accept or refuse. Section 11 records what three attacking readers overturned.

## [01]-[COMPANY]

Tally is three people with no money: a web app where a customer signs in, an API a browser and later a phone call, invoices paid through Stripe Checkout whose outcome arrives by webhook, a worker that renders invoices and sends mail, and receipts uploaded from the browser into object storage. Everything of that company that is not product code is the definition of section 02: machines, network, stores, delivery, secrets, observation, sign-in, mail, payments, backups, and who may do what. The engine derives every value one statement implies and records each derived choice in state the first time it makes it, so a later release or a new vendor capability never re-derives it. A consumer states only what no rule derives: a domain, a machine and its size, the apps and their needs, which names reach which process or part, and each vendor that no other value names.

What the company pays and signs up for, on the vendors' pages of 2026-11-24:

| [INDEX] | [VENDOR]      | [GIVES]                                          | [FREE_TIER]                                                                                        | [COST]                 |
| :-----: | :------------ | :----------------------------------------------- | :------------------------------------------------------------------------------------------------- | :--------------------- |
|  [01]   | GitHub        | Repository, CI, people, SSH keys                 | Private Actions $12 of minutes a month, about 2,000 Linux minutes; 500 MB artifacts and Packages   | $0                     |
|  [02]   | Cloudflare    | Zone, R2 for uploads, stored state, and backups  | R2 10 GB-month, 1 million Class A and 10 million Class B requests, egress free                     | Domain registration    |
|  [03]   | Hetzner       | One machine                                      | None                                                                                               | CPX22 €16.99 in `hel1` |
|  [04]   | Resend        | Mail from the domain                             | 3,000 a month, 100 a day, 3 domains                                                                | $0                     |
|  [05]   | Stripe        | Checkout and its events                          | No monthly fee                                                                                     | Fee per charge         |
|  [06]   | Grafana Cloud | Observation store, alerting, probes from outside | 10k active series, 50 GB each of logs, traces, and profiles, 14 days, 3 users, 100k API probe runs | $0                     |

- Hetzner's cost-optimized line (CX23 2 vCPU 4 GB at €5.99, CAX11 at €6.49) reads "This product is currently unavailable" on its site, so the cheapest 4 GB machine on sale is CPX22, €16.99 a month in Helsinki and €19.99 in Nuremberg, and Ashburn and Hillsboro sell CPX11 to CPX51 alone
- An owned computer, `ssh({ host, user })`, costs nothing, so a spare computer serves the same file with one value changed
- R2 needs its subscription enabled through Cloudflare's dashboard before any bucket exists, a console step of section 02.4
- Doppler's free Developer plan holds 3 users, 10 projects, and 4 environments, and Tailscale's free Personal plan 6 users and SSH to 5 hosts; Tally needs neither, since section 02.3 gives secrets and the private network self-hosted forms
- GitHub Free has no protected branch and no ruleset on a private repository, and any write collaborator's workflow on a branch reads every Actions secret, so a team that wants a person who develops and cannot apply pays for GitHub Team or keeps the repository public: the one choice of this file that only the owner's money settles, section 07.2 row [01]

What runs where:
- A laptop alone runs all of Tally for development: `zirbana up` starts PostgreSQL, Valkey, SeaweedFS in place of R2, Mailpit in place of Resend, a development identity member, and Stripe's CLI forwarding test events once `stripe login` or a test key is given, and `exec` runs each app, for $0 and one sign-up, a Stripe account
- Production needs the first machine, since compute is a machine in this model and a vendor's functions are outside the first spec (`BRIEF.md` section 07)
- No free tier read keeps compute up, so production with no machine is no form this model holds

`work-tools.md` section 09 measured PostgreSQL 19.0 with pgmq at 342 MiB after load at `shared_buffers` 512 MB and Valkey 9.2.0 at 4.6 MiB idle. Two PostgreSQL servers, one Valkey, Traefik, the collector, the identity member, the webhook receiver, and three app processes on 4 GB are the run of section 07.2 row [02].

## [02]-[DAY_ONE]

### [02.1]-[DEFINITION]

Four files, in the layout of section 05:

```typescript
// backend.ts
import { backend, environment, machine, route } from 'zirbana';
import { cloudflare } from 'zirbana/cloudflare';
import { grafana } from 'zirbana/grafana';
import { hetzner } from 'zirbana/hetzner';
import { resend } from 'zirbana/resend';
import { api } from './apps/api/app.ts';
import { users } from './apps/shared.ts';
import { web } from './apps/web/app.ts';

export const zone = cloudflare.zone('tally.example');
export const routes = [
    route(web.processes.web),
    route(api.processes.web, { subdomain: 'api' }),
    route(users, { subdomain: 'auth' }),
    route(api.needs.payments, { subdomain: 'hooks' }),
];

export default backend('tally', {
    apps: [web, api],
    environments: [
        environment('production', {
            zone,
            routes,
            forms: [cloudflare.r2(), resend.mail(), grafana.cloud()],
            machines: [machine('one', hetzner.server({ size: 'cpx22', region: 'hel1' }))],
        }),
    ],
});
```

```typescript
// apps/shared.ts
import { identity } from 'zirbana';

export const users = identity('users', { callback: ['/auth/callback'] });
```

```typescript
// apps/web/app.ts
import { app, kv, node } from 'zirbana';
import { api } from '../api/app.ts';
import { users } from '../shared.ts';

export const web = app('web', node('./apps/web'), {
    needs: { api: api.processes.web, users, sessions: kv() },
    processes: { web: { entry: 'build/server.js', port: 3000 } },
});
```

```typescript
// apps/api/app.ts
import { app, bucket, mail, postgres, python, queue } from 'zirbana';
import { stripe } from 'zirbana/stripe';
import { users } from '../shared.ts';

export const api = app('api', python('./apps/api'), {
    needs: {
        db: postgres({ structure: './sql' }),
        files: bucket(),
        jobs: queue(),
        mail: mail({ from: 'hello' }),
        payments: stripe.payments({ events: ['checkout.session.completed', 'invoice.paid'] }),
        users,
    },
    processes: {
        web: { entry: 'api/main.py', port: 8000 },
        work: { entry: 'api/work.py' },
    },
});
```

- 56 lines across four files, blank lines left out
- Repository, secret store, stored state, backup, private network, registry, collector, dashboards, probes, people, and the workflow file state no line: section 02.3 derives each
- `web` reaches `api` inside the environment, since it renders on the server and calls the API there
- `users` is one named request two apps hold: `web` signs a customer in through it, and `api` checks the access token it issued against `AUDIENCE` and `JWKS_URL`
- Four routes are stated, so none is derived: two reach processes, `auth` reaches the identity member, and `hooks` reaches the receiver of Stripe's events
- `forms` takes three hosted forms: R2 for uploads, whose subscription stored state needs anyway, sparing the machine SeaweedFS's memory and disk; Resend for mail, since a new machine's port 25 sends nothing a mailbox trusts; and Grafana Cloud for observation, so a store off the machine reports the machine's death and 4 GB holds no observation stack
- No `alerts` row is stated, so every alert opens an issue in the definition's own repository (`observation.md` section 03 join [11])

### [02.2]-[WHAT_THE_ENGINE_MADE]

From those lines, on the first `zirbana apply production`:

| [INDEX] | [THING]             | [MADE]                                                                                                                                                                                                                                           | [FROM]                      |
| :-----: | :------------------ | :----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :-------------------------- |
|  [01]   | Machine             | Server `one`, CPX22 in `hel1`, with the baseline: Docker, Git, `tend` (the engine's own timer that sweeps expired things), and the collector                                                                                                     | `machine` row               |
|  [02]   | PostgreSQL `main`   | Database `api` holding its schema and its queues `jobs` and `payments`, with headroom for replication slots                                                                                                                                      | `db`, `jobs`, `payments`    |
|  [03]   | PostgreSQL `users`  | An instance of its own for the identity member, so restoring `main` never rolls back a sign-up                                                                                                                                                   | `identity`                  |
|  [04]   | Valkey `main`       | One server for kept keys, `noeviction`, an ACL user for `web`                                                                                                                                                                                    | `sessions: kv()`            |
|  [05]   | R2 bucket           | `api-files`, a key for `api`, CORS of `GET`, `HEAD`, `PUT`, `POST` from each route origin of the environment                                                                                                                                     | `files: bucket()`, `forms`  |
|  [06]   | Traefik             | Ports 80 and 443 on `one`, the four routes, a certificate each                                                                                                                                                                                   | `routes`                    |
|  [07]   | Identity member     | OIDC issuer at `auth.tally.example`, client `users` with each holder's `callback`, JWT access tokens, its mail through the Resend form                                                                                                           | `identity`, `route`, `mail` |
|  [08]   | Webhook receiver    | `https://hooks.tally.example/api/payments` verifying `Stripe-Signature` and sending into queue `payments` keyed by event id                                                                                                                      | `stripe.payments`, `route`  |
|  [09]   | App processes       | `web.web`, `api.web`, `api.work`, one copy each, released by `DESIGN.md` section 09.3's sequence                                                                                                                                                 | `processes`                 |
|  [10]   | DNS at Cloudflare   | A and AAAA records for the apex, `api`, `auth`, and `hooks`, DNS only, each tagged as the engine's                                                                                                                                               | `zone`, `routes`            |
|  [11]   | Mail records        | Resend's DKIM TXT, MX and SPF TXT under `send`, owned once per zone; a DMARC TXT at `p=none` only where the zone holds none                                                                                                                      | `mail`, `zone`              |
|  [12]   | Certificates        | Let's Encrypt by DNS-01 through the zone's credential, issued once per environment and handed to each proxy                                                                                                                                      | `zone`, `routes`            |
|  [13]   | Resend domain       | `tally.example` in `eu-west-1`, the region nearest `hel1`, and a key with `sending_access` on that domain alone                                                                                                                                  | `mail`, `forms`             |
|  [14]   | Stripe endpoint     | The receiver's address, two events, API version `2026-11-18.endive` recorded at creation, its `secret` kept                                                                                                                                      | `stripe.payments`           |
|  [15]   | Buckets at R2       | `tally-state` and `tally-backup`, recorded as this backend's slots                                                                                                                                                                               | `cloudflare.zone`, `forms`  |
|  [16]   | Secret store        | Values in `tally-state`, encrypted by age to each operator's ed25519 or RSA key from GitHub and to the CI key                                                                                                                                    | Repository                  |
|  [17]   | Credentials         | Login roles of `api` and `users`, the Valkey user, the bucket key, the OIDC client, each made and rotated by the engine                                                                                                                          | Each need                   |
|  [18]   | Variables           | `ZIRBANA_<KEY>_<PROPERTY>` per need, and `OTEL_EXPORTER_OTLP_ENDPOINT`, `OTEL_SERVICE_NAME`, `OTEL_RESOURCE_ATTRIBUTES`                                                                                                                          | `needs`, the backend        |
|  [19]   | Observation         | Collector on `one` sending OTLP to a Grafana Cloud stack in its EU region, a dashboard per app, member, and machine                                                                                                                              | `grafana.cloud()`           |
|  [20]   | Probes from outside | One HTTPS probe per route that answers `GET` and one of the issuer's discovery document, from one location, every 2 minutes, 86,400 runs a month                                                                                                 | `routes`                    |
|  [21]   | Alerts              | Route down, 5xx rate, queue age, dead messages, disk past 80%, backup age, certificate age, each an issue of the definition's repository, mailed by GitHub to whoever watches it                                                                 | No line                     |
|  [22]   | Backups             | pgBackRest of both instances to `tally-backup`: WAL continuously, a full weekly, a differential daily, 14 days kept, each weekly full restored into a throwaway instance (`delivery.md` join [10]); Valkey's append-only file copied there daily | Each instance               |
|  [23]   | Workflow            | `.github/workflows/zirbana.yml` and `actions.lock`: plan on a pull request, apply on a push to the default branch, drift daily                                                                                                                   | Repository                  |
|  [24]   | Machine access      | Each operator's GitHub key and the CI deploy key in `authorized_keys` of `one`                                                                                                                                                                   | Repository                  |
|  [25]   | Each app's file     | `apps/web/src/zirbana/resources.ts` and `apps/api/<package>/zirbana`, from the document                                                                                                                                                          | `needs`                     |

- Rows [10] and [11] write no record the zone already holds and never remove one the engine did not tag, so mail a domain already receives keeps working
- Under `local` the same files make rows [02] to [04] as development parts, SeaweedFS for row [05], Mailpit for rows [11] and [13], a development identity member, and Stripe's CLI in a container forwarding test events to the receiver, and none of rows [10], [12], [14] to [16], or [19] to [24]
- Removing a stateful row marks its instance retired and deletes no data, as `DESIGN.md` section 11 states, and its deletion is an act of its own

### [02.3]-[JOINS]

Each place where two systems must agree, and the one statement that makes them agree:

| [INDEX] | [JOIN]                                                             | [STATED_BY]                         | [BY_HAND]                                                           |
| :-----: | :----------------------------------------------------------------- | :---------------------------------- | :------------------------------------------------------------------ |
|  [01]   | Mail domain, its records, its region, its sending key              | `mail({ from })` with `zone`        | `resend_domain`, four `cloudflare_dns_record`, a key                |
|  [02]   | Stripe endpoint, its secret, its route, verification, queue, dedup | `stripe.payments` and a route       | `stripe_webhook_endpoint`, a secret passed, a handler, a key column |
|  [03]   | Identity client and each holder's redirect URI                     | `identity` with `routes`            | Realm JSON listing each URL per environment                         |
|  [04]   | Identity member's mail                                             | No line                             | `smtpServer` of the realm, a second Resend key                      |
|  [05]   | Token audience between web and API                                 | One named request                   | An audience mapper and a setting in the API                         |
|  [06]   | Certificate, DNS record, and route                                 | `routes` with `zone`                | Proxy file, issuer, `cloudflare_dns_record` per name                |
|  [07]   | Collector and every app's exporter                                 | No line                             | Alloy file and an endpoint variable per app                         |
|  [08]   | Observation store, dashboards, alerts, probes                      | `grafana.cloud()` with `routes`     | Grafana provider resources, a contact point, checks                 |
|  [09]   | Bucket CORS and the environment's own origins                      | `bucket()` with `routes`            | CORS rule naming each origin per environment                        |
|  [10]   | State, backup, and upload buckets at one vendor                    | `cloudflare.zone`, `forms`          | Buckets made by hand, an account token for S3 keys                  |
|  [11]   | People, their roles, secret access, machine keys                   | No line: the repository             | Organization members, `.sops.yaml` recipients, `authorized_keys`    |
|  [12]   | Environment and its secret values                                  | Environment name                    | A sops file or a secret store config per environment                |
|  [13]   | Another app's address under every placement                        | `needs: { api: api.processes.web }` | A host and port per environment                                     |
|  [14]   | Queue and the database it commits with                             | `queue()` in the app's needs        | Procrastinate or an outbox in the app                               |
|  [15]   | Registry and machine                                               | No line                             | Registry credentials on each machine                                |
|  [16]   | CI workflow and the definition                                     | No line                             | Workflow YAML kept by hand                                          |

- Row [02] is one statement where three tools meet: the endpoint made by `POST /v1/webhook_endpoints`, whose `secret` that call alone returns, a receiver that verifies each delivery, and a send into a queue keyed by event id, so a repeated delivery is one message; `work-tools.md` section 06 finds no candidate that does all three, since Hatchet verifies Stripe with no dedup and Trigger.dev keeps an event id 6 hours in Redis
- Row [02] by hand is 15 lines of Stripe's own OpenTofu provider 0.3.1 and the handler code beside it, so the saving is the handler, the key, and the secret's path, never a console
- Row [11] rests on two facts: GitHub serves each user's public SSH keys, and age encrypts to `ssh-ed25519` and `ssh-rsa` keys and to no key an agent holds, so a person whose key sits in 1Password, Secretive, or a security key adds an age key of their own by a merged change
- Rows [04] and [05] are joins a person by hand writes and the draft of this file had missed, found by section 11's first attacker

### [02.4]-[WHAT_A_PERSON_STILL_DOES]

Steps no statement removes, since each needs an account, money, or a person's identity:
1. Buy the domain and add its zone to Cloudflare
2. Enable R2 in Cloudflare's dashboard
3. Make one Cloudflare token holding DNS, R2, and token-writing permissions, the last for R2's S3 keys
4. Make a Hetzner project and its token
5. Make a Resend account and a full-access key, from which the engine makes the sending key
6. Make a Stripe account and copy its test and live secret keys
7. Make a Grafana Cloud stack and a token for its provisioning API
8. Run `zirbana secret set` for each of those six secrets and `zirbana apply production` once from a laptop

The bucket of stored state needs its S3 key before the secret store can be read, so that key sits outside it: in each operator's own environment and as one Actions secret the first apply writes.

## [03]-[GROWTH]

Each step is a diff of section 02.1, applied in order, and no step changes an app file. Steps rest on this author's reading where `growth.md` and `delivery.md` have not landed. Section 11's second attacker applied each step and nine more, and its breaks are landed below.

### [03.1]-[THREE_MACHINES]

```diff
+const [one, two, three] = ['one', 'two', 'three'].map((name) => machine(name, hetzner.server({ size: 'cpx22', region: 'hel1' })));
-            machines: [machine('one', hetzner.server({ size: 'cpx22', region: 'hel1' }))],
+            machines: [one, two, three],
+            place: [place(api.processes.web, { replicas: 3 }), place(main, { on: three })],
```

- Adding machines alone moves nothing: every placement the engine made is recorded in state, and a new machine takes new work alone (decision [new-2])
- `place(api.processes.web, { replicas: 3 })` spreads three copies over the three machines, and each machine's proxy balances to every copy over the private network
- `place(main, { on: three })` moves instance `main`, where `main` is `instance(postgres, 'main')`, the name a derived instance takes, and the plan states the move it derived: a logical replica on `three`, a cutover, and the old container retired (decision [new-9])
- No `on` of the environment, no `network`, and no `servers` is written, where today's shape requires `on` and `network` (`coverage.md` section 05)
- The private network is WireGuard the engine writes into each machine's baseline (decision [new-3]), and `tailscale.tailnet()` under `vendors` replaces it where people reach machines from their own devices
- Certificates stay one issue per environment, so three proxies need no three issues against Let's Encrypt's 5 a week for one set of names
- Whether each route's record holds every proxy machine or one balancer is `growth.md`'s

### [03.2]-[A_STORE_AT_A_VENDOR]

```diff
-            place: [place(api.processes.web, { replicas: 3 }), place(main, { on: three })],
+            place: [place(api.processes.web, { replicas: 3 })],
-            forms: [cloudflare.r2()],
+            forms: [cloudflare.r2(), neon.postgres()],
```

- `neon.postgres()` names Neon, so Neon is a vendor of the backend, and its region is the one its provider data maps from the environment's machines, required only where they span regions
- The plan derives the move: a subscription from `main` into Neon, a cutover, and retirement of `main` after a backup (decision [new-9]); instance `users` moves too unless an `instances` row keeps it on `one` with `hosting: 'self'`
- A request option Neon cannot hold refuses the form, naming `forms` of `production` and the request, so the fix is another environment value (decision [new-8])
- Queues move with their database, since each app's queues sit in its own (`queue-model.md` decision [new-1])
- Every category's properties hold `TLS` and every `URL` names its TLS mode from day one, so a hosted form that requires TLS changes no app code (decision [new-15])
- `growth.md` settles whether Neon serves PostgreSQL 19, pgmq, pg_partman's background worker, and the replication settings `queue-model.md` [new-6] raises; a hosted form holding an older major refuses the move by name

### [03.3]-[A_CLUSTER]

```diff
+            scheduling: 'cluster',
```

- Three machines run three K3s servers with embedded etcd, chosen once and recorded, so no `servers` line and no change when a machine whose name sorts first is added (decision [new-5])
- The registry is a Zot instance of the cluster baseline storing its blobs in the state bucket, so it survives the cluster it serves (decision [new-4])
- `place` rows keep their meaning as required node constraints, and a process's `keep` holds `ready` and `stop` alone, so no value is rewritten (decision [new-7])
- Each stateful instance takes its member's `cluster` form, and the plan derives each move
- One environment holds one `scheduling` value (`BRIEF.md` decision [08]), so moving one app to a cluster while another stays on machines is a second environment, and section 07.2 row [08] raises how an app of one environment reaches a process of another

### [03.4]-[A_PREVIEW_PER_BRANCH]

```diff
+const previews = machine('previews', hetzner.server({ size: 'cpx22', region: 'hel1' }));
+        environment('preview', { zone, routes, machines: [previews], each: 'pull-request', lifetime: expiring('3d', { renew: 'activity' }) }),
```

- `each: 'pull-request'` makes one copy of every app and its shares per open pull request inside the one `preview` environment, so one machine, one proxy, and one cluster serve every copy (decision [new-11])
- Copy `n`'s route names are each route's subdomain joined to `pr-<n>` by a hyphen (`pr-12.tally.example`, `api-pr-12.tally.example`), one label below the apex, since Cloudflare's universal certificate covers the apex and the first level alone
- Each copy's databases are fresh from each request's `structure`, its secrets the `preview` values of the store, Stripe's test key among them, and its mail captured by a Mailpit of the environment, so a preview sends no real mail
- Mail records and the Resend domain belong to the zone once, so closing a pull request removes no production record
- Stripe allows 16 endpoints an account, so previews share one test endpoint, and which copy receives an event is section 07.2 row [09]

### [03.5]-[A_SECOND_REGION]

Latency, one environment over two regions:

```diff
+const us = machine('us', hetzner.server({ size: 'cpx21', region: 'ash' }));
-            machines: [one, two, three],
+            machines: [one, two, three, us],
+            instances: [instance(postgres, 'main', { replicas: 1 })],
```

Residency, a second environment for a second jurisdiction, which holds machines of its own:

```diff
+        environment('production-us', { zone, routes: usRoutes, machines: [usOne] }),
```

- A machine's region comes from its vendor value, so no `region` line of an environment
- The engine places stateless copies in the region of the data they read, recorded, so a copy never lands 100 ms from its database by accident
- `replicas: 1` of an instance adds one standby in a region its primary is not in, read through `READ_URL`, which every PostgreSQL need holds from day one equal to `URL` (decision [new-15])
- Residency is an environment per jurisdiction holding every app, the cell form of `coverage.md` section 01.4, and both forms cannot hold one machine, since a machine is in one environment
- Stripe sends each enabled event of an account to every endpoint, so two cells on one Stripe account each receive the other's events, and a cell takes a Stripe account of its own through its environment's secret values
- Steering one name to the nearest cell needs a DNS vendor's paid balancer or an app that redirects, and `growth.md` settles which

### [03.6]-[FIFTY_PEOPLE]

```diff
+            access: [grant(github.team('platform'), 'operate'), grant(github.team('engineering'), 'read')],
```

- With no `access` row, an organization's owners and a personal repository's owner and collaborators operate, which serves three founders
- `grant(team, role)` narrows one environment, `role` one of `'operate'`, `'develop'`, `'read'`, and `github.team` needs a GitHub organization, which is free
- Operators are the recipients of an environment's secrets and hold its machine keys; developers are recipients of `local` and `preview` values alone; readers see dashboards and logs
- The set of people is recorded in state, each change of it is a line of the plan a merge approves, and a plan that would empty it is refused (decision [new-10])
- Removing a person rotates every generated credential they could read at that apply, and the plan names each vendor credential to rotate by hand
- GitHub Free leaves every Actions secret readable to a write collaborator's branch workflow, so `'develop'` holds against CI only on GitHub Team or a public repository
- Vendors with no member API (Hetzner's project members, Stripe's team) stay outside a grant, named in the plan

### [03.7]-[WHERE_TODAYS_SHAPES_BREAK]

| [INDEX] | [STEP]       | [TODAY_FORCES]                                          | [FORM_THAT_SERVES]                                               |
| :-----: | :----------- | :------------------------------------------------------ | :--------------------------------------------------------------- |
|  [01]   | Machines     | `on` and `network` required, routed replicas refused    | Placement derived and recorded, WireGuard, [new-2], [new-3]      |
|  [02]   | Machines     | `replicas` edited in an app's process row               | `replicas` of a `place` row, [new-6]                             |
|  [03]   | Third app    | A private queue no other app can name                   | `api.needs.jobs` as a reference, [new-16]                        |
|  [04]   | Hosted store | Refused for four categories by decision [450]           | Hosted forms per category, `growth.md`                           |
|  [05]   | Hosted store | App's option removed where a form lacks it              | Refusal names the environment's form, [new-8]                    |
|  [06]   | Hosted store | TLS and read replicas absent from properties            | `TLS` and `READ_URL` from day one, [new-15]                      |
|  [07]   | Hosted store | A stated move with no shape                             | Move derived from the diff, [new-9]                              |
|  [08]   | Cluster      | `on` removed, `servers` and `registry` added            | Derived and recorded, [new-2], [new-4], [new-5]                  |
|  [09]   | Cluster      | `keep` and lifetimes rewritten                          | Process keep of `ready` and `stop`, [new-7]                      |
|  [10]   | Preview      | No form                                                 | `each` and `lifetime` of an environment, [new-11]                |
|  [11]   | Region       | No form                                                 | Region from the vendor value, instance `replicas`                |
|  [12]   | People       | No form                                                 | Repository roles, `access` rows, [new-10]                        |
|  [13]   | Zone changed | Every derived name moves, voiding sessions and passkeys | Names are route rows, so the diff shows each, and the plan warns |

## [04]-[THREE_MORE_COMPANIES]

### [04.1]-[AI_PRODUCT]

Long jobs and a vector index: an API in Node, an indexer in Python on a GPU machine, embeddings in pgvector, model calls through a gateway.

```typescript
// apps/indexer/app.ts
export const indexer = app('indexer', python('./apps/indexer'), {
    needs: { db: postgres({ extensions: ['vector'] }), files: bucket(), jobs: api.needs.jobs, models: model() },
    processes: { work: { entry: 'indexer/work.py', gpus: 1, memory: '12GiB' } },
});

// environments/production.ts
machines: [one, machine('gpu', hetzner.server({ size: '<gpu plan>', region: 'fsn1' }))],
forms: [openai.models()],
```

- `gpus` and `memory` sit on the process, since code that needs CUDA needs it everywhere, and the environment holds the machine that has one
- `jobs: api.needs.jobs` names the API's queue, which the API receives and the indexer sends to, the reference form of decision [new-16]
- `model()` requests an OpenAI-compatible endpoint with `URL` and `KEY`, through a gateway that holds the vendor's key and records cost per app (`coverage.md` section 04.1 rows [25] and [26]); own GPUs later are `forms: [vllm({ model: '<name>' })]`
- Long jobs rest on durable steps, which `work-model.md` settles
- Breaks: under `local` on a Mac a process with `gpus` runs through `exec` on the host alone, since Docker in a Linux guest reaches no Apple GPU

### [04.2]-[TENANT_SAAS]

```typescript
export const api = app('api', node('./apps/api'), {
    needs: { db: postgres({ structure: './sql', tenants: 'schema' }), users: identity('users', { organizations: true }) },
});

// backend.ts
environments: [environment('eu', { zone, routes: euRoutes, machines: [eu1] }), environment('us', { zone, routes: usRoutes, machines: [us1] })],
```

- `tenants: 'schema'` gives the app's role `CREATE` on its database and applies `structure` to each schema the app makes under its prefix, which `queue-model.md` section 06 row [02] needs
- `organizations: true` gives each customer an organization of the identity member, with SSO and SCIM made at run time by the app
- Breaks: a directory mapping each customer to its cell is one app's data that both cells read, and section 07.2 row [08] raises it

### [04.3]-[DEVICE_FLEET]

```typescript
export const ingest = app('ingest', rust('./apps/ingest', { bin: 'ingest' }), {
    needs: { devices: mqtt({ clients: 'certificate' }), telemetry: stream({ retention: '30d' }), commands: queue() },
});

// environments/production.ts
routes: [route(ingest.needs.devices, { subdomain: 'mqtt' })],
```

- `mqtt()` requests a broker with a private CA for devices, and its route opens TCP 8883 with TLS passthrough to the broker, the same route-to-a-part form `auth` and `hooks` take on day one
- Breaks: a TCP route, a device CA per environment, and time series lack a form, and TimescaleDB is refused on PostgreSQL 19 (`DESIGN.md:409`)

### [04.4]-[THE_TEN]

| [INDEX] | [COMPANY]          | [SERVED_WITH_NO_SECOND_FILE]                              | [GAP]                                     |
| :-----: | :----------------- | :-------------------------------------------------------- | :---------------------------------------- |
|  [01]   | Marketplace        | `stripe.payments` with Connect events, `place` replicas   | Payout schedules, websocket drain         |
|  [02]   | Tenant SaaS        | Section 04.2                                              | Cross-cell directory                      |
|  [03]   | AI product         | Section 04.1                                              | Durable steps, GPU machine values         |
|  [04]   | Ledger             | Queue in the posting's transaction, cells as environments | Fixed egress address, mTLS to partners    |
|  [05]   | Device fleet       | Section 04.3                                              | TCP routes, device CA, time series        |
|  [06]   | Media pipeline     | Queues between apps by reference, `gpus`, `place`         | Spot capacity, a CDN in front of a bucket |
|  [07]   | Analytics product  | `clickhouse()` request                                    | ClickHouse has no phase                   |
|  [08]   | Mobile backend     | `push()` beside `mail()`                                  | APNs key and FCM file as secrets          |
|  [09]   | Shop               | Day-one form whole                                        | None read                                 |
|  [10]   | Developer platform | `webhooks()` outbound request                             | Rate limits per key                       |

## [05]-[STRUCTURE]

### [05.1]-[FILES]

```text
<repository>
├── backend.ts                 # vendors, apps, and the list of environments
├── environments
│   ├── production.ts          # machines, zone, routes, forms, place, access
│   └── preview.ts
└── apps
    ├── shared.ts              # named requests two apps hold
    └── <app>
        └── app.ts             # source, needs, settings, processes
```

- An app's file names no machine, environment, port of a part, credential, or vendor of a category with a standard interface, so a team owning an app edits one file
- An environment's file imports apps only to name their processes and needs in `routes` and `place`
- `environments/` is the folder a platform team of fifty owns, and a code owners rule over it is the review boundary
- At day one the environments sit inside `backend.ts`, and moving one out is a cut and an import
- An app names another app's queue by reference only where the two files import in one direction, and two apps that each need the other hold a named request in `apps/shared.ts`, since a cycle of ES modules reads an uninitialized `const`

### [05.2]-[VALUES_A_CONSUMER_NAMES]

- A zone, passed to each environment and through it to every route and the mail domain
- Routes, one list passed to production and preview
- Machines and instances, each a value `machines`, `place`, and `instances` take
- Named requests (`users`), passed to each app that holds one
- A process or a need, named by reference (`api.processes.web`, `api.needs.jobs`), in `needs`, `routes`, and `place`
- An environment's common fields as one object spread into two (`{ ...common, machines: [us] }`), plain data under rule [05]

### [05.3]-[WHAT_A_CHECKER_CATCHES]

| [INDEX] | [FAULT]                                 | [TYPESCRIPT] | [PYTHON_TY] | [CSHARP] | [ENGINE]    |
| :-----: | :-------------------------------------- | :----------- | :---------- | :------- | :---------- |
|  [01]   | Misspelled field or closed word         | Editor       | Editor      | Compiler | At check    |
|  [02]   | A zone where a machine goes             | Editor       | Editor      | Compiler | At check    |
|  [03]   | A process or need its app lacks         | Editor       | At check    | At check | At check    |
|  [04]   | A key app code reads that `needs` lacks | Editor       | Editor      | Compiler | Not reached |
|  [05]   | A plan or region its vendor rejects     | No           | No          | No       | At plan     |
|  [06]   | Two vendors for one slot at first apply | No           | No          | No       | At check    |
|  [07]   | An option a form lacks                  | No           | No          | No       | At plan     |
|  [08]   | Two names yielding one variable         | No           | No          | No       | At check    |
|  [09]   | A route subdomain two routes state      | No           | No          | No       | At check    |

- Row [03] holds in TypeScript through each map's keys as a literal type, which `x-zirbana` `attach` prints for processes and would print for needs; Python and C# index `api.processes["web"]` with a key no checker reads
- Row [04] holds on the run plane through each app's generated file (`SHAPE.md` section 05.1)

### [05.4]-[THREE_LANGUAGES]

```python
# apps/api/app.py, where `apps` is a package
from zirbana import app, bucket, mail, postgres, python, queue
from zirbana.stripe import stripe
from apps.shared import users

api = app("api", python("./apps/api"), needs={
    "db": postgres(structure="./sql"), "files": bucket(), "jobs": queue(), "mail": mail(from_="hello"),
    "payments": stripe.payments(events=["checkout.session.completed", "invoice.paid"]), "users": users,
}, processes={"web": {"entry": "api/main.py", "port": 8000}, "work": {"entry": "api/work.py"}})
```

```csharp
#:package Zirbana@<version>
var users = Identity("users", callback: ["/auth/callback"]);
var api = App("api", Python("./apps/api"), needs: new() {
    ["db"] = Postgres(structure: "./sql"), ["files"] = Bucket(), ["jobs"] = Queue(), ["mail"] = Mail(from: "hello"),
    ["payments"] = Stripe.Payments(events: ["checkout.session.completed", "invoice.paid"]), ["users"] = users },
    processes: new() { ["web"] = new(entry: "api/main.py", port: 8000), ["work"] = new(entry: "api/work.py") });
var web = App("web", Node("./apps/web"), needs: new() { ["api"] = api.Processes["web"], ["users"] = users, ["sessions"] = Kv() },
    processes: new() { ["web"] = new(entry: "build/server.js", port: 3000) });
var zone = Cloudflare.Zone("tally.example");
Emit(Backend("tally", apps: [web, api],
    environments: [Environment("production", zone: zone, forms: [Cloudflare.R2(), Resend.Mail(), Grafana.Cloud()],
        routes: [Route(web.Processes["web"]), Route(api.Processes["web"], subdomain: "api"), Route(users, subdomain: "auth"), Route(api.Needs["payments"], subdomain: "hooks")],
        machines: [Machine("one", Hetzner.Server(size: "cpx22", region: "hel1"))])]));
```

- Python spells `from` as `from_`, as `python/builders.rs` does for each keyword
- A C# definition is one file under `BRIEF.md` decision [26], so its apps are values of that file; whether a .NET 11 file-based app compiles a second `.cs` file is section 07.2 row [11]
- TypeScript imports of `.ts` files need `allowImportingTsExtensions` or `rewriteRelativeImportExtensions`, which `SHAPE.md` section 03.1's own imports already need
- Each language prints the one document, and no field or default differs between them (`SHAPE.md` section 07.1)

## [06]-[VOCABULARY]

### [06.1]-[EVERY_WORD]

| [INDEX] | [WORD]                                                                                                                     | [OF]                       | [STANDING]                                                                                            |
| :-----: | :------------------------------------------------------------------------------------------------------------------------- | :------------------------- | :---------------------------------------------------------------------------------------------------- |
|  [01]   | `backend`                                                                                                                  | Root builder               | Kept                                                                                                  |
|  [02]   | `vendors`                                                                                                                  | `backend`                  | New, replaces `account`: a hosted account slot no value names                                         |
|  [03]   | `alerts`                                                                                                                   | `environment`, `app`       | New: destinations of an environment, `above` and `below` rows of an app (`observation.md` section 02) |
|  [04]   | `apps`, `environments`, `local`                                                                                            | `backend`                  | Kept                                                                                                  |
|  [05]   | `docker` with `cpus`, `memory`, `start`                                                                                    | `local`                    | Kept                                                                                                  |
|  [06]   | `environment`                                                                                                              | Root builder               | Kept                                                                                                  |
|  [07]   | `zone`                                                                                                                     | `environment`, `route`     | New on an environment                                                                                 |
|  [08]   | `machines`, `hosting`, `scheduling`, `forms`, `members`, `instances`, `routes`, `settings`, `containers`, `daemons`        | `environment`              | Kept                                                                                                  |
|  [09]   | `place` with `on`, `replicas`                                                                                              | `environment`              | Widened to every placed thing                                                                         |
|  [10]   | `each`                                                                                                                     | `environment`              | New, `'pull-request'`                                                                                 |
|  [11]   | `lifetime`                                                                                                                 | `environment`, `container` | Widened to an environment                                                                             |
|  [12]   | `access`, `grant`                                                                                                          | `environment`              | New, `'operate'`, `'develop'`, `'read'`                                                               |
|  [13]   | `machine`, `ssh` with `host`, `user`                                                                                       | Root builders              | Kept                                                                                                  |
|  [14]   | `app`, `needs`, `processes`                                                                                                | Root builder               | Kept                                                                                                  |
|  [15]   | `entry`, `port`                                                                                                            | Process                    | Kept                                                                                                  |
|  [16]   | `keep`                                                                                                                     | Process, container, daemon | Narrowed on a process to `ready`, `stop`                                                              |
|  [17]   | `gpus`, `memory`, `cpus`                                                                                                   | Process                    | New                                                                                                   |
|  [18]   | `once`, `command`                                                                                                          | Process                    | New, `once: 'release'` runs to completion before each release (`delivery.md` section 02.1)            |
|  [19]   | `node`, `python`, `dotnet`, `rust` with `bin`, `files`, `image`; `build`, `cache`, `env`                                   | Source                     | Kept                                                                                                  |
|  [20]   | `postgres` with `extensions`, `structure`, `tenants`                                                                       | Request                    | Kept, `tenants` new                                                                                   |
|  [21]   | `bucket` with `public`, `cors`, `expire`, `versions`                                                                       | Request                    | Kept, `cors` defaults to the environment's origins                                                    |
|  [22]   | `cache`, `kv`, `stream` with `retention`, `queue` with name and `retention`                                                | Request                    | Kept                                                                                                  |
|  [23]   | `mail` with `from`, `name`                                                                                                 | Request                    | New                                                                                                   |
|  [24]   | `identity` with name, `callback`, `organizations`                                                                          | Request                    | New                                                                                                   |
|  [25]   | `model`, `mqtt`, `push`, `webhooks`, `clickhouse`                                                                          | Request                    | New, section 04                                                                                       |
|  [26]   | `setting`, `secret`, `set`                                                                                                 | Settings                   | Kept                                                                                                  |
|  [27]   | `route` with `subdomain`, `path`, `timeout`                                                                                | `routes`                   | Changed: zone from its environment, a part as target, `timeout` new                                   |
|  [28]   | `instance` with `major`, `serves`, `replicas`                                                                              | `instances`                | Kept, `replicas` new                                                                                  |
|  [29]   | `container`, `daemon`, `file`, `start`, `restart`, `attempts`, `ready`, `stop`                                             | `containers`, `daemons`    | Kept                                                                                                  |
|  [30]   | `ephemeral`, `expiring`, `stable`, `renew`                                                                                 | Lifetime                   | Kept                                                                                                  |
|  [31]   | `hetzner.server`, `cloudflare.zone`, `cloudflare.r2`, `resend.mail`, `grafana.cloud`, `neon.postgres`, `tailscale.tailnet` | Vendor values              | Kept or new                                                                                           |
|  [32]   | `stripe.payments` with `events`, `version`; `github.team`                                                                  | Vendor values              | New                                                                                                   |
|  [33]   | `fixture`, `sandbox`                                                                                                       | Test, act                  | Kept                                                                                                  |

Words today's `SHAPE.md` has that the whole no longer needs:

| [INDEX] | [WORD]                                              | [WHY]                                                                                                                                        |
| :-----: | :-------------------------------------------------- | :------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | `account`                                           | Each slot takes the one vendor that offers it, [new-1]                                                                                       |
|  [02]   | `repository`                                        | Read from the definition's Git remote (`SHAPE.md:109`)                                                                                       |
|  [03]   | `zones` of an account                               | Collected from the zone values environments pass                                                                                             |
|  [04]   | `network`                                           | WireGuard derived, `tailscale.tailnet()` under `vendors`                                                                                     |
|  [05]   | `secrets`                                           | Self-hosted form by age, a hosted one under `vendors`                                                                                        |
|  [06]   | `store` of an account                               | Bucket at the vendor that offers object storage, [new-1]; `backup` stays as an optional list of further targets (`delivery.md` section 02.2) |
|  [07]   | `registry`                                          | Derived, [new-4]                                                                                                                             |
|  [08]   | `on` of an environment, instance, container, daemon | Placement derived and recorded, `place` for the rest, [new-2]                                                                                |
|  [09]   | `servers`                                           | Derived and recorded, [new-5]                                                                                                                |
|  [10]   | `replicas` of a process row                         | `place(process, { replicas })`, [new-6]                                                                                                      |
|  [11]   | `keep` of an instance                               | Its member holds it                                                                                                                          |
|  [12]   | `restart`, `attempts`, `start` of a process         | No workload controller honors them all, [new-7]                                                                                              |

Places where two words meant one thing, or one word two:
- `on` and `place` both placed a thing, and `place` now holds every placement
- `store` named the account's bucket and the member that holds a queue (`SHAPE.md:64`), and the account's `store` leaves
- `cache` is a source field (folders kept between builds) and a request builder, a double use that stays to be renamed: `cache` of a source becomes `keep` nowhere, since `keep` is taken, so the rename is open in section 07.2 row [12]
- `files` is a source builder and a common need key, which is the writer's choice of key alone
- `instance` is the kernel's builder and a vendor's resource word (`declaring-forms.md` section 02.5), a collision for any vendor that names a machine `instance`
- `server` is Hetzner's builder and, in prose, a K3s server and a PostgreSQL server; no consumer writes the second and third
- `machine` stays a kind and a value of `scheduling`, the double use `SHAPE.md:64` accepts
- `neon.postgres()` is a form and `stripe.payments()` a request, both from vendor modules: a value under `forms` serves a category, and a value under `needs` serves an app

### [06.2]-[DEFAULTS]

Every default the day-one file takes, with the field that changes it, so no default is hidden:

| [INDEX] | [OF]               | [DEFAULT]                                                                                | [CHANGED_BY]                                             |
| :-----: | :----------------- | :--------------------------------------------------------------------------------------- | :------------------------------------------------------- |
|  [01]   | PostgreSQL major   | The catalog's, 19                                                                        | `instance(postgres, 'main', { major })`                  |
|  [02]   | PostgreSQL tuning  | `shared_buffers` a quarter of the memory its machine gives it, connections by its shares | `members: [postgres({...})]`                             |
|  [03]   | Queue retention    | 7 days                                                                                   | `queue({ retention })`                                   |
|  [04]   | `kv()` memory      | `maxmemory 1gb`, `noeviction` (`DESIGN.md` decision [264])                               | `members: [valkey({...})]`                               |
|  [05]   | Process limits     | None on memory or CPU                                                                    | `memory`, `cpus` of a process                            |
|  [06]   | Process health     | Running, with no probe                                                                   | `keep.ready` of a process                                |
|  [07]   | Process stop       | `SIGTERM`, 30 seconds                                                                    | `keep.stop` of a process                                 |
|  [08]   | Route timeout      | Traefik's own, no read timeout                                                           | `timeout` of a route                                     |
|  [09]   | Route records      | DNS only, not proxied                                                                    | `forms: [cloudflare.proxy()]`                            |
|  [10]   | `www`              | No record                                                                                | A route with `subdomain: 'www'`                          |
|  [11]   | IPv4 of a machine  | One primary IPv4 and IPv6 of its vendor                                                  | Provider data, unverified price                          |
|  [12]   | DMARC              | `p=none`, written only where none exists                                                 | A record the writer keeps in the zone                    |
|  [13]   | Mail sender name   | The backend's name                                                                       | `mail({ name })`                                         |
|  [14]   | Mail region        | Nearest the environment's machines                                                       | Provider data                                            |
|  [15]   | Probes             | One location, every 2 minutes                                                            | Fitted to the form's free allowance, printed in the plan |
|  [16]   | Backups            | WAL continuous, full weekly, differential daily, 14 days                                 | `backup` targets, `delivery.md`                          |
|  [17]   | Logs on a machine  | Docker's `local` driver, 100 MB a container                                              | Fixed                                                    |
|  [18]   | Stripe API version | Newest at the endpoint's creation, recorded                                              | `stripe.payments({ version })`                           |
|  [19]   | Identity tokens    | JWT access tokens, 5 minutes, refresh 30 days                                            | Member values, `integrations.md`                         |
|  [20]   | Cron               | None in the definition                                                                   | `schedule` of the worker library                         |

### [06.3]-[COUNT]

Words a consumer writes for the day-one file of section 02.1:
- Builders, 19: `backend`, `environment`, `machine`, `route`, `app`, `node`, `python`, `postgres`, `bucket`, `queue`, `kv`, `mail`, `identity`, `cloudflare.zone`, `cloudflare.r2`, `hetzner.server`, `resend.mail`, `grafana.cloud`, `stripe.payments`
- Fields, 17: `apps`, `environments`, `zone`, `routes`, `forms`, `machines`, `size`, `region`, `subdomain`, `callback`, `needs`, `processes`, `entry`, `port`, `structure`, `from`, `events`
- 36 words, in 56 lines of one format, with 8 console steps and 6 secrets pasted (section 02.4)

The same company in today's `SHAPE.md` writes 37 words (`account`, `repository`, `zones`, `secrets`, `store`, `backup`, `github.repository`, `doppler.project`, `cloudflare.r2`, `settings`, `secret`, `setting`, and the rest it shares with this file) and still has no sign-in, observation, alerts, probes, or mail records, with a webhook handler and an SMTP client in app code.

By hand with the best tools of 2026-11-24 (OpenTofu 1.13.10 with hcloud 1.70.2, cloudflare 5.29.0, github 6.13.0, grafana 4.55.0, and Stripe's provider 0.3.1, Kamal 2.12.0, Keycloak 26.8.2, Grafana Alloy v1.22.0, sops 3.13.3 with age 1.3.2, dbmate 2.38.2, Procrastinate 3.12.0), section 11's first attacker wrote 33 files in 12 formats: 1,154 lines, 1,051 of them configuration and 103 of glue code, about 460 distinct configuration words by a heuristic it puts at ±10%, 14 console steps, 12 secrets pasted, and 10 more generated locally.

## [07]-[QUESTIONS]

### [07.1]-[CLOSED]

| [INDEX] | [ROW]                          | [ANSWER]                                                                                                                                                                                                   |
| :-----: | :----------------------------- | :--------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | `STANDARD.md` [193]            | Every category of `coverage.md` has a request, a field, a vendor value, or no line, section 06.1                                                                                                           |
|  [02]   | `STANDARD.md` [194]            | Each line of `coverage.md` section 05 meets its form in section 03.7                                                                                                                                       |
|  [03]   | `STANDARD.md` [182]            | A queue's `URL` names its receiving app's database, as `queue-model.md` [new-1] drafts                                                                                                                     |
|  [04]   | `STANDARD.md` [165], in part   | DNS-01 through the zone's credential issues behind a proxied record and for any name; Cloudflare's universal certificate covers the apex and the first level (Cloudflare's universal SSL limitations page) |
|  [05]   | `STANDARD.md` [191], [192]     | A refusal of an option a form lacks names the environment's `forms` value and the request, [new-8]                                                                                                         |
|  [06]   | `STANDARD.md` [51]             | Hetzner's cost-optimized plans read unavailable on its site, and Ashburn sells CPX11 to CPX51 alone                                                                                                        |
|  [07]   | `shapes.md` 07[37], [38], [40] | `account` leaves, `registry` and `servers` are derived and recorded                                                                                                                                        |
|  [08]   | `shapes.md` 07[09]             | `keep` of a self-hosted part belongs to its member                                                                                                                                                         |
|  [09]   | `coverage.md` 06[03]           | A move is derived from the diff and shown in the plan                                                                                                                                                      |
|  [10]   | `coverage.md` 06[04]           | OTel's own variables beside `ZIRBANA_`, [new-12]                                                                                                                                                           |
|  [11]   | `coverage.md` 06[07], [08]     | `mail` a category and Stripe's events a vendor request, [new-13], [new-14]                                                                                                                                 |
|  [12]   | `queue-model.md` 10, last row  | A queue's receiver is the app that declares it, and another app names it by reference, [new-16], replacing [new-3]'s `receive`                                                                             |

### [07.2]-[RAISED]

| [INDEX] | [QUESTION]                                                                                                              | [SETTLED_BY]                                                                                                                     |
| :-----: | :---------------------------------------------------------------------------------------------------------------------- | :------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | Whether Tally pays GitHub Team at $4 a user a month so `'develop'` cannot read CI's keys, or keeps everyone `'operate'` | The owner, by money: $12 a month at three people, $200 at fifty, against no split                                                |
|  [02]   | Whether 4 GB holds section 02.2's self-hosted forms                                                                     | One `up` of the day-one file on a 4 GB guest, `docker stats` after an hour                                                       |
|  [03]   | Whether every operator's GitHub key is one age reads                                                                    | `age -R` over `github.com/<user>.keys` for ed25519, RSA, ECDSA, and a security key                                               |
|  [04]   | Whether Stripe makes restricted keys by API, so an app holds less than the account's key                                | Stripe's API reference for keys                                                                                                  |
|  [05]   | Whether Stripe's CLI in a container forwards to the receiver with a secret the engine reads                             | `stripe listen --print-secret` in `stripe/stripe-cli`                                                                            |
|  [06]   | Which identity member fits the one machine, or whether a hosted free tier is the day-one form                           | `integrations.md`                                                                                                                |
|  [07]   | Whether a self-hosted observation stack on the one machine reports that machine's death                                 | `observation.md` join [12] probes from the DNS vendor or code host; day one here takes Grafana's form to keep the stack off 4 GB |
|  [08]   | How an app of one environment reaches a process of another, for cells and a split cluster                               | The owner's choice of cells, then a form of `needs` across environments                                                          |
|  [09]   | Which preview copy receives a Stripe test event on the one shared endpoint                                              | A trial of routing by a metadata key the receiver reads                                                                          |
|  [10]   | Whether derived placement stays the same across engine releases                                                         | A golden test of placement from a fixed recorded state                                                                           |
|  [11]   | Whether .NET 11 file-based apps compile a second `.cs` file                                                             | `dotnet run backend.cs` with a second file                                                                                       |
|  [12]   | What `cache` of a source is renamed to, beside the `cache()` request                                                    | The next pass over `SHAPE.md` section 03.3                                                                                       |
|  [13]   | Whether renaming an environment moves its state or destroys and recreates it                                            | A drafted decision of a recorded identity per environment, before phase [07]                                                     |
|  [14]   | Whether Grafana Cloud's free tier holds the alert rules and contact points of section 02.2 row [21]                     | Its alerting documentation                                                                                                       |
|  [15]   | Whether the hosted price of a primary IPv4 at Hetzner enters `plan`'s cost                                              | Hetzner's pricing page for primary IPs                                                                                           |

## [08]-[SHAPE_CHANGES]

Replacement text for each section of `SHAPE.md` that changes, in that document's form. Sections 01, 04, 06, and 08 stand, with the acts of section 04 gaining `rollback <app>` and `restore <instance> --to <time>`.

### [08.1]-[RULES]

Rule [03] of section 02 becomes:

```markdown
|  [03]   | Vendor values come from a vendor | A vendor's module produces each value, a plan or a region is a known name that completes or any string its vendor accepts, and an app names a vendor only where its category has no standard interface |
```

Rule [09] follows rule [08]:

```markdown
|  [09]   | Stated once                      | A value one statement implies is derived and recorded the first time it is made, and no fact needs a second statement           |
```

### [08.2]-[ROOT]

Section 03.1 becomes:

````markdown
### [03.1]-[ROOT]

```typescript
// backend.ts
import { backend, environment, machine } from 'zirbana';
import { cloudflare } from 'zirbana/cloudflare';
import { hetzner } from 'zirbana/hetzner';
import { resend } from 'zirbana/resend';
import { portfolio } from './apps/portfolio/app.ts';

const zone = cloudflare.zone('<domain>');

export default backend('<name>', {
    apps: [portfolio],
    environments: [environment('production', { zone, forms: [resend.mail()], machines: [machine('web', hetzner.server({ size: '<plan>', region: '<region>' }))] })],
});
```

- One file states environments and the vendors no value names, and imports each app's own declaration
- A vendor is a vendor of the backend where any value names it (`cloudflare.zone`, `hetzner.server`), and `vendors` names each other one
- Each slot of the backend takes the one vendor that offers it, recorded at first apply: the repository from the Git remote, DNS from the zones, stored state and backups in buckets at the vendor that offers object storage, a registry by the engine, and the secret store and private network in their self-hosted forms unless a vendor under `vendors` offers one
- Two vendors offering one slot at first apply are refused, naming both, and naming the slot's value under `vendors` (`cloudflare.r2()`) chooses one
- A vendor's credential sits in the secret store under the variable names its provider reads (`HCLOUD_TOKEN`, `CLOUDFLARE_API_TOKEN`), and the stored state's own key in each operator's environment and in one Actions secret
- A name a writer chooses is a lowercase letter, then lowercase letters, digits, and inner hyphens, 63 characters at most
- A backend with `local` alone needs no vendor: its stored state sits in files under the user's home
````

### [08.3]-[ENVIRONMENT]

Section 03.2's sketch and table become:

````markdown
```typescript
const main = instance(postgres, 'main', { major: 19, replicas: 1 });

environment('production', {
    zone,
    machines: [web, box],
    hosting: 'self',
    scheduling: 'machine',
    forms: [cloudflare.r2()],
    members: [rustfs()],
    instances: [main],
    place: [place(portfolio.processes.web, { replicas: 2 }), place(main, { on: box })],
    access: [grant(github.team('platform'), 'operate')],
});
```

| [INDEX] | [FIELD]      | [VALUES]                          | [DEFAULT]         | [EFFECT]                                                           |
| :-----: | :----------- | :-------------------------------- | :---------------- | :----------------------------------------------------------------- |
|  [01]   | `zone`       | Zone value                        | None              | Zone its routes answer under and its mail sends from               |
|  [02]   | `machines`   | Machine values                    | None              | Capacity this environment places things on                         |
|  [03]   | `hosting`    | `'self'`, `'vendor'`              | `'self'`          | Form every part takes unless `forms` names another                 |
|  [04]   | `scheduling` | `'machine'`, `'cluster'`          | `'machine'`       | Docker per machine, or one K3s cluster across them                 |
|  [05]   | `forms`      | Form values                       | None              | One category takes that form, against `hosting`                    |
|  [06]   | `members`    | Member values                     | Catalog defaults  | A category is served by that member, with its values               |
|  [07]   | `instances`  | `instance(part, name, {...})`     | `main` per member | A tuned, second, or replicated instance                            |
|  [08]   | `apps`       | App values                        | Every app         | Narrows which apps run here                                        |
|  [09]   | `place`      | `place(thing, { on, replicas })`  | Derived, recorded | Where a process, instance, container, or daemon runs, and how many |
|  [10]   | `routes`     | `route(target, {...})` rows       | Derived           | Names under `zone` that reach a process, container, or part        |
|  [11]   | `settings`   | `set(app, {...})` rows            | Each app's own    | Values of an app's settings here                                   |
|  [12]   | `containers` | Container values                  | None              | Containers of this environment                                     |
|  [13]   | `daemons`    | Daemon values                     | None              | Programs a host's supervisor runs on each machine                  |
|  [14]   | `each`       | `'pull-request'`                  | None              | A copy of every app and its shares per open pull request           |
|  [15]   | `lifetime`   | Lifetime value                    | `stable()`        | When the environment, or each copy of `each`, stops existing       |
|  [16]   | `access`     | `grant(team, role)` rows          | Repository roles  | Who operates, develops, or reads here                              |
|  [17]   | `backup`     | Bucket values                     | Derived target    | Further targets every stateful instance also backs up to           |
|  [18]   | `alerts`     | Destination values                | Repository issues | Where every alert of this environment goes                         |

- The engine places each thing on a machine of its environment by its needs and its data's region, and records where it landed; a placed thing stays there until a `place` row or a form moves it
- A derived instance is named `main`, so `instance(postgres, 'main', {...})` tunes the derived one and a second name makes a second instance
- A change of an instance's machine or form is a move the plan derives and shows, and the apply that follows the merge carries it out
- Under `'machine'` a private network joins the machines of an environment as WireGuard the engine writes, with no row
- Under `'cluster'` the K3s servers are chosen once, one under three machines and three from three on, and recorded
- An option a form cannot hold refuses that form, naming the environment's `forms` value and the request that needs the option
- A daemon runs on each machine of its environment unless a `place` row names one
````

### [08.4]-[APP]

In section 03.3, the process lines become:

```markdown
- `entry` of a process row is a file of app code inside the built app, and what that code does is section 05
- `gpus`, `memory`, and `cpus` of a process row are what one copy needs, and a machine of its environment must hold them
- `once: 'release'` runs a process to completion in each release, after structure that adds and before the new processes start, its `command` an argument list (`delivery.md` section 02.1)
- `keep` of a process row holds `ready` and `stop`, since a process restarts whenever it exits under every scheduling
- How many copies of a process run is a `place` row of its environment, one where none is stated
```

And the request lines gain:

```markdown
- An app names another app's need by reference (`api.needs.jobs`), and the app that declares a queue receives it while each app that names it sends
- `cors` of a bucket lists the origins a browser sends from, and with none stated holds each route origin of its environment
- `mail({ from, name })` requests sending from `<from>@<zone>` of each environment, and gives `SMTP_URL` and `FROM`
- `identity(name, { callback })` requests an OIDC client whose redirect URIs are each `callback` path under each route of each app holding it, and gives `ISSUER`, `CLIENT_ID`, `CLIENT_SECRET`, `AUDIENCE`, and `JWKS_URL`, with JWT access tokens
- A vendor's request (`stripe.payments({ events, version })`) is written where its category has no standard interface, since app code calls that vendor's own API
- `stripe.payments` gives `SECRET_KEY` and `PUBLISHABLE_KEY` beside a queue's `STORE`, `URL`, and `NAME`, and each event arrives on that queue once, verified and keyed by its id; a changed `version` makes a second endpoint and retires the first, and the key keeps the overlap to one message
- Every category's properties hold `TLS`, every `URL` names its TLS mode, and every PostgreSQL need holds `READ_URL`, equal to `URL` until a standby exists
```

### [08.5]-[PLACEMENT_AND_ROUTES]

Section 03.5 becomes:

````markdown
### [03.5]-[PLACEMENT_AND_ROUTES]

```typescript
environment('production', {
    zone,
    machines: [web, box],
    place: [place(portfolio.processes.work, { on: box }), place(portfolio.processes.web, { replicas: 2 })],
    routes: [route(portfolio.processes.web), route(search, { subdomain: 'search' }), route(users, { subdomain: 'auth' })],
});
```

- `place(thing, { on, replicas })` takes a process, an instance, a container, or a daemon, and under `'cluster'` `on` is a required node constraint
- `replicas` of a `place` row is how many copies run in total, over its `on` machines or over every machine where it names none
- Replicas of a routed process on several machines are reached through each machine's proxy over the private network
- `route(target, { subdomain, path, timeout })` takes a process, a container, or a part that serves a name (an identity member, a webhook receiver, a broker) under its environment's `zone`, and `zone` of a route names a second zone
- A route is derived only where an environment states none, an app has one process with a port, and the environment has one zone
- Two routes of one zone and subdomain across the backend are refused at check, naming both
- Each route receives a certificate by DNS-01 through its zone's credential, issued once per environment, a DNS record the engine tags as its own, and a probe from outside
````

### [08.6]-[VARIABLES]

Section 05.1 gains:

```markdown
- Each process also receives `OTEL_EXPORTER_OTLP_ENDPOINT`, `OTEL_EXPORTER_OTLP_PROTOCOL`, `OTEL_SERVICE_NAME`, and `OTEL_RESOURCE_ATTRIBUTES`, the variables every OpenTelemetry SDK reads with no code, and no other name outside `ZIRBANA_`
```

### [08.7]-[LAYOUT]

Section 09's tree gains `apps/shared.ts` and `environments/`, and its absent list gains a collector file, a dashboard file, an alert rule, a probe file, a `.sops.yaml`, a webhook secret, and DNS records kept by hand.

### [08.8]-[CODE]

| [INDEX] | [FILE]                               | [CHANGE]                                                                                                                                                                                                                                                |
| :-----: | :----------------------------------- | :------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
|  [01]   | `crates/document/src/account.rs`     | `Account` becomes `vendors: Vec<Vendor>`; `broken`'s `NoStore` and `NoSecrets` refusals leave                                                                                                                                                           |
|  [02]   | `crates/document/src/document.rs`    | `Document.account` becomes `vendors`                                                                                                                                                                                                                    |
|  [03]   | `crates/document/src/environment.rs` | `on` and `servers` leave; `backup` becomes a list; `zone`, `each`, `lifetime`, `access`, `alerts` enter; `Place` takes four target kinds and `replicas`; `Route` takes a part and `timeout`; `Instance.on` and `Instance.keep` leave, `replicas` enters |
|  [04]   | `crates/document/src/app.rs`         | `Process.replicas` leaves; `gpus`, `memory`, `cpus`, `once`, `command` enter; `Process.keep` narrows; `Request` gains `Mail`, `Identity`, a need reference, and vendor requests; `needs` prints an `attach` reference as `processes` does               |
|  [05]   | `crates/types/src/keep.rs`           | A process's `Keep` of `ready` and `stop` beside the whole one of daemons and containers                                                                                                                                                                 |
|  [06]   | `crates/types/src/refusal.rs`        | `By::NoStore`, `By::NoSecrets`, `By::Unclustered` leave; `Field` gains the subjects of [new-8]                                                                                                                                                          |
|  [07]   | `crates/resolver/src/lib.rs`         | `placed` takes recorded placements as a value and derives the rest; `on` of an environment leaves                                                                                                                                                       |
|  [08]   | `crates/catalog/src/lib.rs`          | `Category` gains `Mail`, `Identity`, `Telemetry`, `Network`, `Secrets`; `interface` adds `TLS` to every list and `READ_URL` to a database's                                                                                                             |
|  [09]   | `crates/providers/src`               | `resend`, `stripe`, `grafana`, `neon` files; `cloudflare` states the slots it offers; each holds a region map from machine regions                                                                                                                      |

## [09]-[DRAFTED_ROWS]

Rows in the form of `DESIGN.md` section 16:

> | [new-1] | A backend's vendors are each vendor any value names and each one `vendors` names; each slot (repository, DNS, stored state, backup, registry, secret store, private network) takes the one vendor that offers it or its self-hosted form and is recorded at first apply, two candidates then refused and chosen by naming the slot's value under `vendors`; the stored state's bucket key sits outside the secret store; replaces decision [29]'s person-made bucket and `account` | One statement per vendor, where each integration added an account word (section 06.1); R2 needs its subscription enabled in the dashboard first (Cloudflare's R2 start page, 2026-11-24) |

> | [new-2] | The engine places what no `place` row names by its needs and its data's region and records every placement in state, a new machine taking new work alone; an environment's `on` and every `on` field leave | `coverage.md` section 05, first and cluster tables row [01] |

> | [new-3] | The private network's self-hosted form is WireGuard the engine writes into each machine's baseline under keys in state, and `tailscale.tailnet()` its hosted form | A second machine required `network` (`coverage.md` section 05 row [02]) |

> | [new-4] | A registry is the engine's SSH tunnel under `'machine'` and a Zot instance of the cluster baseline storing blobs in the state bucket under `'cluster'`, with no row | GHCR's free 500 MB is shared with artifacts (GitHub's billing page, 2026-11-24) |

> | [new-5] | A cluster's K3s servers are chosen once, one under three machines and three from three on, and recorded | `servers` required with several machines (`coverage.md` section 05 cluster row [02]) |

> | [new-6] | How many copies of a process run is `replicas` of a `place` row of its environment, one where unstated | Copies differ per environment, so an app row cannot hold them under `BRIEF.md` decision [70] |

> | [new-7] | A process's `keep` holds `ready` and `stop`, and a process restarts whenever it exits, with Docker's backoff and a controller's alike | `restart` and `attempts` rewritten for a cluster (`coverage.md` section 05 cluster row [06]) |

> | [new-8] | An option a form cannot hold refuses the form, naming the environment's `forms` value and the request, and never asks an app row to change | `BRIEF.md` decision [70]; `coverage.md` section 05 hosted row [03] |

> | [new-9] | A move of stored data is derived from a diff that changes an instance's machine or form, its method chosen from both forms, shown in the plan, and carried out by the apply after the merge that approved it; amends `BRIEF.md` section 05's "declared value with its own shape" and `DESIGN.md` section 13's "no plan moves data by itself" | A stated move restates the diff, against rule [09] of section 08.1 |

> | [new-10] | People are an organization's members or a personal repository's owner and collaborators, recorded in state, each change a line of the plan and an empty set refused; operators receive an environment's secrets by their GitHub `ssh-ed25519` or `ssh-rsa` key or an age key they add, and hold its machine keys; `access` narrows an environment by `grant(team, role)` | GitHub serves each user's keys; age reads `ssh-ed25519` and `ssh-rsa` and no agent (age's README); collaborator `permission` holds on organization repositories alone (GitHub's REST reference) |

> | [new-11] | `each: 'pull-request'` makes a copy of every app and its shares per open pull request inside one environment, removed at close or at its `lifetime`, its routes `<subdomain>-pr-<n>`, its databases from `structure`, its mail captured | One proxy per machine and one cluster per environment hold (`DESIGN.md` sections 07.2 and 07.4); the universal certificate covers one level |

> | [new-12] | Each process receives OpenTelemetry's own `OTEL_*` variables beside `ZIRBANA_`, amending decision [45] | SDKs read them with no code (`coverage.md` [T04] [T05]) |

> | [new-13] | Mail is a category: `mail({ from, name })` with hosted forms in the region nearest its machines and Mailpit under `local` and in previews, its records owned once per zone, written only where absent; replaces decision [481] | 9 of 10 companies send mail in a first year; Resend's domain create defaults to `us-east-1` and returns no DMARC record (Resend's API reference) |

> | [new-14] | A vendor with no standard interface is a request of its vendor module, `stripe.payments({ events, version })` first, its endpoint made by API with its version recorded at creation, its deliveries verified by the engine's receiver at a route of the environment and sent to a queue keyed by event id; amends `SHAPE.md:550` and `BRIEF.md` decision [72] | Stripe's endpoint create returns `secret` once and takes `api_version`, which update cannot change; 16 endpoints an account (Stripe's API reference and webhooks page) |

> | [new-15] | Every category's properties hold `TLS`, every `URL` names its TLS mode, and a PostgreSQL need holds `READ_URL`, equal to `URL` until a standby exists | A hosted form that requires TLS, or a standby added, otherwise changes app code |

> | [new-16] | An app names another app's need by reference, and the app that declares a queue receives it; replaces `queue-model.md` [new-3]'s `receive` | A private queue renamed to a named one changes its id and strands its messages |

## [10]-[PHASE]

Rows [new-1] to [new-9], [new-15], and [new-16] change `document`, `resolver`, `catalog`, and `types` before phase [07] reads them, since phase [07] builds the first machine on `account`, `on`, and `network`. One reshape phase runs before phase [07]'s front:
1. `document` and `types`: `vendors`, the environment's new fields, `place` widened, `replicas` and `keep` moved, need references, golden documents first
2. `catalog`: `TLS` and `READ_URL` in each property list, beside slice 1
3. `resolver`: slots, placement from a recorded placement value, `main` as a derived instance's name, the refusal of [new-8], after slices 1 and 2
4. Generators: the new builders in TypeScript and Python, after slice 1
5. Phase [07]'s plan rebased on slices 1 to 3, its S6 holding the WireGuard join

Rows [new-10] to [new-14] enter the phases after [07] that `observation.md`, `integrations.md`, and `delivery.md` plan.

## [11]-[SECOND_ROUND]

Three fresh readers took the draft and the purpose and none of this author's reasons: one wrote Tally by hand, one grew the draft by fifteen diffs, and one read it as a new engineer. Their files sit under `<scratchpad>/agents/shape-whole/` in `by-hand/`, `growth/`, and `reader/`.

What each overturned, all landed:

| [INDEX] | [FINDING]                                                                                                                   | [BY]            | [LANDED_AS]                                                                    |
| :-----: | :-------------------------------------------------------------------------------------------------------------------------- | :-------------- | :----------------------------------------------------------------------------- |
|  [01]   | A third app could not name the API's private queue without editing the API's file                                           | Growth          | [new-16], need references                                                      |
|  [02]   | `READ_URL` appearing with a standby, and no TLS property, changed app code                                                  | Growth          | [new-15]                                                                       |
|  [03]   | The API's token check needed an audience and JWT access tokens the draft never stated                                       | Growth, by hand | `AUDIENCE`, `JWKS_URL` of `identity`                                           |
|  [04]   | `auth.` and `hooks.` names derived silently, colliding across environments and routes                                       | Growth, reader  | Route rows to parts, section 02.1                                              |
|  [05]   | Previews owned the zone's mail records, so closing a pull request could delete production's                                 | Growth          | Records owned once per zone, previews capture mail                             |
|  [06]   | `each` put many environments on one machine, against one proxy per machine                                                  | Growth          | Copies inside one environment, [new-11]                                        |
|  [07]   | Hetzner sells object storage, so two state candidates existed at day one, and new provider data would refuse a working file | Growth          | Slots recorded at first apply, [new-1]                                         |
|  [08]   | The secret store and the state bucket each needed the other to be read                                                      | Growth          | Bucket key outside the store, section 02.4                                     |
|  [09]   | Servers "first by name" and unrecorded stateless placement would reshuffle on growth                                        | Growth          | Recorded, [new-2], [new-5]                                                     |
|  [10]   | `place(postgres, ...)` was ambiguous with a second instance                                                                 | Growth          | Derived instance named `main`                                                  |
|  [11]   | Identity shared a restore point with the API's data                                                                         | Growth          | Instance `users` of its own                                                    |
|  [12]   | Each proxy issuing its own certificates meets Let's Encrypt's weekly limit                                                  | Growth          | One issue per environment                                                      |
|  [13]   | An in-cluster registry cannot restore the cluster it serves                                                                 | Growth          | Zot blobs in the state bucket                                                  |
|  [14]   | Write collaborators decrypting every secret, and row [14] against row [24] of the engine table                              | Reader          | Operators alone receive production values                                      |
|  [15]   | GitHub Free has no protected branch on a private repository, and branch workflows read every Actions secret                 | By hand         | Owner's money choice, section 07.2 row [01]                                    |
|  [16]   | Collaborator roles and `github.team` need an organization                                                                   | By hand         | Section 03.6, [new-10]                                                         |
|  [17]   | age reads no ECDSA, security, or agent-held key                                                                             | By hand         | Age keys added by a merge, [new-10]                                            |
|  [18]   | `cpx22` is not sold in `ash`                                                                                                | By hand         | `cpx21` in section 03.5                                                        |
|  [19]   | Probes at one a minute ran past Grafana's 100k free runs                                                                    | By hand, reader | Every 2 minutes, fitted and printed                                            |
|  [20]   | Grafana's email contact point takes no SMTP setting, so alerts through Resend was no join                                   | By hand         | Alerts as repository issues, `alerts` rows for more                            |
|  [21]   | R2 needs its subscription enabled in the dashboard, so first apply cannot make the bucket                                   | By hand         | Console step of section 02.4                                                   |
|  [22]   | Stripe's `api_version` is fixed at creation, and 16 endpoints an account                                                    | By hand         | `version` field, overlap by key, one preview endpoint                          |
|  [23]   | Resend defaults to `us-east-1` and returns no DMARC record                                                                  | By hand         | Region nearest the machines, DMARC where absent                                |
|  [24]   | Browser uploads had no public host on self-hosted SeaweedFS                                                                 | By hand, reader | `forms: [cloudflare.r2()]` at day one                                          |
|  [25]   | Identity's own mail was a missed join                                                                                       | By hand         | Section 02.3 row [04]                                                          |
|  [26]   | No console step or pasted secret was listed                                                                                 | By hand         | Section 02.4                                                                   |
|  [27]   | Memory and CPU limits, health paths, timeouts, a release task, and from-name had no field                                   | By hand, reader | Process `memory`, `cpus`, `once`; route `timeout`; `mail` `name`; section 06.2 |
|  [28]   | Hidden defaults: DMARC, probes, backup retention, records proxied, IPv4                                                     | Reader          | Section 06.2                                                                   |
|  [29]   | The C# sample called an undefined `Web` and dropped `routes`                                                                | Reader          | Section 05.4 rewritten                                                         |
|  [30]   | Two Valkey servers in one line and one in another; three wordings of the state bucket's vendor                              | Growth          | One Valkey, one rule                                                           |

Refused, each with its fact:
- A machine pool scheduled as a cluster inside one environment (growth E1): `BRIEF.md` decision [08] states `scheduling` once per environment, the owner's choice of 2026-11-14, and the reach across environments it needs is section 07.2 row [08]
- Identity's client secret held by `api`, which signs no one in (reader 11): a redirect URI at a path the API does not serve answers 404 and grants nothing, and a client secret exchanges only a code issued to that client, which the API never receives
- Valkey's append-only file as no backup (by hand): `DESIGN.md` section 06.2 copies `appendonlydir` into the backup bucket, off the machine, and section 02.2 row [22] now says so
- Rule [09] refusing a stated default (growth C3): the rule was rewritten so no fact needs two statements, and a stated route that equals a derived one is accepted
- Each by-hand capability with no field of its own (cache rules, rate limits, CAA, firewall rules, OIDC lifetimes): each is a member value or a vendor form value (`responseCache` of `DESIGN.md` section 06.3, `integrations.md` for identity), never an app row, and section 06.2 names each owner
- Overstated by-hand cost of row [02] (by hand 10): accepted as a fact and written into section 02.3; the saving stands as the handler, the key, and the secret's path

`observation.md` and `delivery.md` landed during this round, and three forms of theirs replaced this draft's: observation's hosted form sits under `forms` of an environment and its destinations under `alerts` of an environment, with repository issues where none is stated, in place of a backend's `vendors` and `alerts`; mail's hosted form sits under `forms` by the same rule; and a release task is `once: 'release'` with `command`, in place of `when`. `delivery.md` keeps `backup` as a list of further targets, which this file keeps beside its derived first target.

What none could settle: whether 4 GB holds day one, which identity member fits it, and how one environment reaches another, each in section 07.2.

## [12]-[UNVERIFIED]

- Unverified: memory of section 02.2's self-hosted forms on 4 GB, settled by section 07.2 row [02]
- Unverified: Neon's PostgreSQL 19, pgmq, pg_partman, and replication settings, settled by `growth.md` or Neon's extension page
- Unverified: whether Hetzner's API sells a cost-optimized plan its site reads unavailable, settled by `GET /v1/server_types` with a token
- Unverified: Grafana Cloud's free alert rules and contact points, settled by section 07.2 row [14]
- Unverified: each identity member's memory and token defaults, settled by `integrations.md`
- Unverified: .NET 11 file-based apps over two files, settled by section 07.2 row [11]
- Unverified: Resend's EU region name and the default of section 06.2 row [14], settled by Resend's domain API reference
- Unverified: the IPv4 price at Hetzner, settled by section 07.2 row [15]
