# [INTEGRATIONS]

Design of a company's integrations as one form, third round: a directory of users, mail sent and received, events from the vendors it pays, webhooks to its customers, and push to devices, which `BRIEF.md` decisions [71] and [72] bring inside the product. This round answers the eleven faults of `behind/second-round-integrations.md` (`overturn`), fault F9 of `behind/second-round-shape-whole.md`, and findings F11 and F14 of `behind/product.md`, each landed or refused in section 05.2, and it states Tally of `shape-whole.md` in that file's settled form (`network` and `forms` on the backend, `zone` on an environment, `route(identity, ...)`, `label`, `place`) and `work-model.md`'s queues (a home database per queue, `receive`, the transfer with receipts), read uncommitted at its start and again before its second round. Specs, research, and code were read at `BASE` `01a8f6b` on 2026-11-25. Releases were read that day from GitHub's release API, and source at each tag named by three research agents whose notes, each fact citing `path:line` at its tag or a quoted page, sit under `<scratchpad>/agents/design-integrations-2/` as `notes-identity.md`, `notes-webhooks.md`, and `notes-mail-push.md`. Trials ran that day on this Mac's Colima guest (Docker 29.5.2, 4 CPUs, 5.77 GiB) in containers named `zirbana-trial-design-integrations-2-*` on one network, every image already present and none pulled, all removed after, with scripts and outputs under `trial/` of that folder; memory is `docker stats` working set, three minutes after start and again after the functional checks and a Keycloak run. Drafted rows of section 06 use `[new-N]` and replace this file's round-two rows whole, and this file decides nothing.

## [01]-[TOPIC]

A company built from nothing signs its users in with passkeys, sends receipts and replies from its own domain, takes payment outcomes as vendor events, sends events to its customers' endpoints, and pushes to phones and browsers. Today each is a vendor console, a key pasted into each app, DNS records typed by hand, and verification, retry, dedup, and suppression code in each app (`coverage.md` section 02: a directory in ten of ten first years, mail in nine, outbound webhooks and payment events in seven, inbound webhooks in six, push in four). Here each is one request under an app's `needs`, and one engine process, the relay, holds the other side: it receives every vendor's event and commits it before answering, submits every send through the member's own interface, and moves both through the queues of `work-model.md`, so a send commits with the order that caused it and an event reaches its handler's transaction. What no rule derives stays a person's: the event types an app takes, a sender's local part, a sign-in path, the logins users see, and each vendor's root credential.

## [02]-[DEFINITION]

### [02.1]-[NO_MONEY]

Tally, three people, one machine, free tiers. `backend.ts` is `shape-whole.md` section 02.1's with no integration line beyond `resend.mail()` and the directory's route:

```typescript
// backend.ts
import { backend, environment, identity, machine, route } from 'zirbana';
import { cloudflare } from 'zirbana/cloudflare';
import { resend } from 'zirbana/resend';
import { tailscale } from 'zirbana/tailscale';
import { <vendor> } from 'zirbana/<vendor>';
import { api } from './apps/api/app.ts';
import { web } from './apps/web/app.ts';

export default backend('tally', {
    network: tailscale.tailnet(),
    forms: [cloudflare.r2(), resend.mail()],
    apps: [web, api],
    environments: [
        environment('production', {
            zone: cloudflare.zone('tally.example'),
            machines: [machine('one', <vendor>.server({ size: '<plan>', region: '<region>' }))],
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
import { app, bucket, identity, mail, postgres, push, python, queue, webhooks } from 'zirbana';
import { stripe } from 'zirbana/stripe';

export const api = app('api', python('./apps/api'), {
    needs: {
        db: postgres({ structure: './sql' }),
        files: bucket(),
        jobs: queue(),
        auth: identity({ events: ['user.removed'] }),
        mail: mail({ from: 'hello', events: ['received', 'bounced'] }),
        payments: stripe.events(['v1.checkout.session.completed', 'v1.invoice.paid']),
        hooks: webhooks(),
        push: push({ apple: 'example.tally.ios' }),
    },
    processes: { web: { entry: ['api/main.py'], port: 8000 }, work: { entry: ['api/work.py'] } },
});
```

App code, as `work-model.md` section 02.1 draws it, each send joining the transaction that marks the order paid:

```python
# apps/api/api/work.py
from psycopg.types.json import Jsonb
from stripe import StripeClient
from zirbana_worker import queue, run, worker
from api.zirbana import resources

r = resources()
stripe = StripeClient(r.payments.api_key)

async def paid(thin: dict, ctx) -> None:
    event = stripe.v2.core.events.retrieve(thin["id"])
    async with pool.connection() as conn, conn.transaction():
        order = await mark_paid(conn, event)
        await conn.execute("select zirbana.send(%s, %s, %s)", (r.hooks.name, Jsonb({"to": order.tenant, "type": "order.paid", "data": {"order": order.id}}), f"paid:{order.id}"))
        await conn.execute("select zirbana.send(%s, %s, %s)", (r.mail.name, Jsonb({"to": order.email, "subject": f"Order {order.number}", "text": receipt(order)}), f"receipt:{order.id}"))
        await conn.execute("select zirbana.complete(%s, %s)", (ctx.id, ctx.delivery))

await run(worker("paid", source=queue(r.payments, dict), handle=paid),
          worker("mail", source=queue(r.mail.events, dict), handle=on_mail),
          worker("users", source=queue(r.auth.events, dict), handle=on_user))
```

- `events` of an integration request lists which of its events the app receives as a queue at `<key>.events`, in its category's closed set, and `stripe.events([...])` is the same concept for a vendor module, by the vendor's own names
- No app holds a mail, APNs, or FCM credential: the relay holds each, and `r.mail`, `r.hooks`, and `r.push` are private queues homed in the app's own database, which the relay leases as their one worker
- An app stating `webhooks()` holds the webhook server's `URL` and `TOKEN` to manage its customers' endpoints, the one integration credential an app holds
- `push({ apple })` names the bundle id APNs takes as its topic; Web Push needs no line, since the engine makes its VAPID key pair
- `web` names `api.processes.web` and both hold `identity`, so `web` receives under `api` that app's `AUDIENCE` and a credential of its own for calls made with no user, and its own `auth` record holds `scopes` naming `api`'s audience, so a user's token passes `api`'s check (section 06 row [new-3])
- Lines added for the five integrations: 6 in `api`, 1 in `web`, and `resend.mail()` with the directory's route in `backend.ts`

### [02.2]-[RECORDS]

What app code, tests, and operators read, every name typed in the app's file:

| [INDEX] | [KEY]                     | [RECORD]                                                                                | [READ_BY]                                                                    |
| :-----: | :------------------------ | :-------------------------------------------------------------------------------------- | :--------------------------------------------------------------------------- |
|  [01]   | `identity()`              | `issuer`, `discoveryUrl`, `jwksUrl`, `audience`                                         | A JWT check: `jose` 6, Authlib 1.9, ASP.NET Core `Authority`                 |
|  [02]   | `identity({ callback })`  | Row [01], `clientId`, `callback`, `scopes`, and `clientSecret` on an app with a process | `openid-client` 6.9 `discovery`, Authlib `server_metadata_url`, ASP.NET Core |
|  [03]   | `identity({ native })`    | Row [01], `nativeClientId`                                                              | The native app's AppAuth, through the backend's own configuration route      |
|  [04]   | Another app's process     | `host`, `port`, and where both hold `identity`, `audience`, `clientId`, `clientSecret`  | A token request by client credentials at the issuer                          |
|  [05]   | `mail({ from })`          | `store`, `url`, `name` of the send link, `from` as `hello@mail.tally.example`           | `zirbana.send` in the app's transaction, or `send` of the worker library     |
|  [06]   | `<vendor>.events([...])`  | `store`, `url`, `name`, `senders` of the queue, `apiKey` of the vendor's credential     | `queue(link)` of the worker library, the vendor's SDK at its own version     |
|  [07]   | `webhooks()`              | Send link, and `url` and `token` of the webhook server                                  | `zirbana.send`, and Svix's SDK to add a customer's endpoint or read attempts |
|  [08]   | `push({ apple, google })` | Send link, `vapidPublicKey`                                                             | A browser's `pushManager.subscribe`, `zirbana.send`                          |
|  [09]   | Any of them with `events` | `events`, a queue link received by the app, its sender the relay's database             | `queue(r.<key>.events)`                                                      |

Messages a send link takes and events a queue holds, each plain JSON the category defines:

| [INDEX] | [OF]     | [SENT]                                                                               | [EVENTS]                                                                                                                                                                                                                             |
| :-----: | :------- | :----------------------------------------------------------------------------------- | :----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | Identity | None                                                                                 | `user.created`, `user.changed`, `user.deactivated`, `user.reactivated`, `user.removed`, `organization.created`, `organization.removed`, `grant.changed`, each `{ id, type, user, organization, at, claims }`                         |
|  [02]   | Mail     | `{ to, cc, bcc, replyTo, subject, text, html, headers, attachments }`                | `received` with sender, recipient, subject, text, HTML, headers, attachments to 1 MiB inline and larger ones as links valid seven days; `delivered`, `delayed`, `bounced`, `complained`, `failed`, each naming the send's id and key |
|  [03]   | Webhooks | `{ to, type, data }`, `to` the customer's tenant id; a key names one logical send    | `failing`, `exhausted`, `disabled`, `recovered`, each naming `to`, the endpoint, and the send's id                                                                                                                                   |
|  [04]   | Push     | `{ to, title, body, data, badge }`, `to` one of `{ web }`, `{ apple }`, `{ google }` | `gone`, naming `to`                                                                                                                                                                                                                  |

- `claims` of an identity event holds OIDC's standard claim names (`email`, `email_verified`, `name`, `given_name`, `family_name`), so a member change changes no handler
- Tests read `sent(fixture, query)` for what an app sent through a mail, webhooks, or push fixture, `deliver(fixture, event)` to put a signed vendor event, received mail, or directory event into the app's queue, and `token(fixture, user)` for a user's access token with no browser (section 06 row [new-14])
- Operators read `zirbana logs relay`, each integration's counts as metrics beside the queues' (accepted, refused by signature, submitted, outcomes by kind), and alerts on the relay's queue age, dead work, refused signatures, and bounce and complaint rates (`observation.md` [new-7])

### [02.3]-[GROWN]

Fifty people, staging before production, a cluster, PostgreSQL at Neon, and Svix's hosted form. Every app file stays byte for byte; `environments/production.ts` of `shape-whole.md` section 02.2 gains one form, and staging changes nothing of this topic:

```typescript
// environments/production.ts, the forms line alone
    forms: [neon.postgres(), grafana.cloud(), svix.cloud()],
```

- `svix.cloud()` moves outbound webhooks by a move the plan derives: each application and endpoint copied by Svix's API with its signing secret, so no customer changes a verifier, and each attempt log stays readable at the source until its retention ends
- `neon.postgres()` moves the `identity` and `relay` instances with `main` by logical replication, so every user, passkey, client, and accepted event stays where Zitadel and the relay read it (`shape-whole.md` [new-5])
- No `zitadel.cloud()` enters: a move into Zitadel Cloud loses every passkey and changes every client id (section 04.1), so the grown directory keeps its member and moves its store
- Staging, a `label`ed environment, has its own directory, relay, and Stripe sandbox under its own credential, and names a sending form in its own `forms` to send from `mail-<label>.tally.example`, since `mail.tally.example` belongs to production (decision [597])
- A second region serving the same users takes the same VAPID key pair and APNs key, which belong to the request and not to an environment; a cell on production's Stripe account stays refused until a send between environments has a form (`shape-whole.md` section 05.3 row [05])
- A cell is a `label`ed environment, so it names `resend.mail()` in its own `forms` to send, and its customers read `hello@mail-<label>.tally.example`, an environment row and no app edit

### [02.4]-[COST]

What the company with no money pays, signs up for, and holds in memory, from the trial and the vendors' pages of 2026-11-25:

| [INDEX] | [THING]           | [DOLLARS]                                       | [MEMORY_MIB]                                                               | [SIGN_UPS_AND_PASTES]                                        |
| :-----: | :---------------- | :---------------------------------------------- | :------------------------------------------------------------------------- | :----------------------------------------------------------- |
|  [01]   | Directory         | 0                                               | Zitadel 75.2 to 81.8, login UI 74.9 to 77.4, its PostgreSQL 76.9 to 90.2   | None; Google 2 values and Apple 4 per social login           |
|  [02]   | Relay             | 0                                               | Its PostgreSQL 30.7 fresh; its process unmeasured, since no build exists   | None                                                         |
|  [03]   | Mail, Resend      | 0 to 3,000 a month and 100 a UTC day, 3 domains | None on the machine                                                        | Resend account, one full-access key                          |
|  [04]   | Payment events    | Stripe's fees alone                             | Share of the relay                                                         | Stripe live key; a sandbox per other environment, Dashboard  |
|  [05]   | Outbound webhooks | 0                                               | Svix 13.6 to 21.8, its Valkey 4.5 to 5.8, its PostgreSQL 46.4 to 50.4      | None                                                         |
|  [06]   | Push              | 0; Apple's developer program for iOS            | Share of the relay                                                         | Apple `.p8` key, key id, team id; a Firebase service account |
|  [07]   | Mail capture      | 0                                               | Mailpit 10.0 to 10.7, on `local`, in tests, and in a `label`ed environment | None                                                         |

- Day one on the machine adds about 260 to 280 MiB for the directory and the relay's instance, and about 75 MiB more once an app states `webhooks()`, beside the relay's own process
- `shape-whole.md`'s trial of 2026-11-24 read the same Zitadel images at 179.3 and 140.6 MiB and their PostgreSQL at 100.9, so the directory spans about 230 to 420 MiB across two days' idle readings
- Keycloak 26.8.2 idled at 617 MiB alone on this guest, and enters as a member only with joins of its own drafted
- Grown: Resend Pro $20 a month for 50,000 messages, 5 webhook endpoints, and 10 domains; Svix Cloud's price was not read this round

## [03]-[ENGINE]

### [03.1]-[RELAY]

The relay is the engine's binary run as `zirbana relay`, a daemon on the environment's machine under `'machine'` and a two-replica workload under `'cluster'`, routed at `hooks.<zone>` with the environment's `label`:
- Each app's `mail`, `webhooks`, and `push` link is a private queue homed in the app's own database (`work-model.md` [new-1]), so a send and its completion commit beside the order that caused them, and a backlog waits on that app's own disk
- The relay is the one worker of those queues, leasing them from each app's database under a role granted `lease`, `renew`, `complete`, and `fail` on those queues alone; an app's worker over one of them is refused by name
- Its own database, on the `relay` PostgreSQL instance of its own, holds inbound acceptance, each send's vendor id and outcome, gone tokens, and kept points, and is a sending database of every event queue (vendor events, directory events, and each `events` queue)
- A vendor's request is verified, its event id checked against the relay's record, and the event committed with one outbox row per subscribing queue before the relay answers 2xx (`work-model.md` section 03.1 row [07]); each receiving app's core takes its own row
- An inbound row no app takes within its queue's `retention` goes to the relay's dead record with an alert, so an app that never runs its worker cannot fill the relay's disk
- Workers of one relay run with a concurrency of their own per integration, and inbound requests are served apart from them, so a mail backlog never delays an acceptance
- The relay's leases poll each app's database as any core does, so a scale-to-zero database stays awake, which the plan prices (`work-model.md` [new-9])

After a restore of the relay's instance, each integration recovers what the restore point lost:

| [INDEX] | [INTEGRATION]    | [RECOVERY]                                                                                                                      |
| :-----: | :--------------- | :------------------------------------------------------------------------------------------------------------------------------ |
|  [01]   | Outbound sends   | Nothing resends: each send's completion sits in its app's database; vendor ids lost read back by idempotency key or `eventId`   |
|  [02]   | Stripe events    | `GET /v2/core/events` from the restore point's time, up to 30 days back, each event id not in the relay's record accepted again |
|  [03]   | Directory events | The reader's kept point is restored with the instance, so it reads again from that point                                        |
|  [04]   | Mail outcomes    | Lost where the vendor's webhook already answered; Resend's `GET /emails/{id}` reads each sent message's state                   |
|  [05]   | Received mail    | Lost where the vendor's webhook already answered; Resend's receiving list is not filtered by time, so the plan states the gap   |

- A handler can see a recovered event twice, as every queue allows (`SHAPE.md:562`)
- A restore of an app's own database rolls back its sends' completions with the orders that caused them, so a send completed after the restore point goes again, past Resend's 24 hours and with no dedup at APNs or FCM, which that restore's plan states
- Under `local` the relay reads its sandbox's event list each few seconds, so a checkout on a laptop fills `payments` with no public host, by the same list call that row [02] uses; each person's `local` holds a sandbox of its own, since a shared one hands every laptop every other laptop's events, and past an account's five sandboxes the plan states that sharing

### [03.2]-[JOINS]

Each place two services must agree, the statement that makes them agree, and what the engine makes from it:

| [INDEX] | [JOIN]                            | [STATED_BY]                                       | [ENGINE_MAKES]                                                                                                      |
| :-----: | :-------------------------------- | :------------------------------------------------ | :------------------------------------------------------------------------------------------------------------------ |
|  [01]   | Directory and the app trusting it | `identity()` under `needs`                        | A Zitadel project per app by its v2 API, read back by name; `audience` its id                                       |
|  [02]   | Sign-in client and routes         | `callback` and each route reaching the app        | A client in that project, redirects `https://<host><callback>` per route, `http://localhost:<port>` under `local`   |
|  [03]   | Client and its secret             | The app's base                                    | Confidential with code and PKCE on a process, public with PKCE on `files`; every token a JWT                        |
|  [04]   | App and another app's tokens      | A process reference, both apps holding `identity` | A machine user's token holding the target's project in `aud`; the caller's `scopes` naming it for a user's token    |
|  [05]   | Directory and its host            | `route(identity, ...)`, or `auth` derived         | Route, certificate, record, and the issuer and passkey domain of that host                                          |
|  [06]   | Directory and its store           | No line                                           | PostgreSQL instance `identity`                                                                                      |
|  [07]   | Directory and mail                | No line                                           | An HTTP mail provider at the relay, its signing key kept, the relay's address left out of Zitadel's deny list       |
|  [08]   | Directory and social logins       | `logins` of `instance(identity, ...)`             | Each provider from its credential in the store; the callback each vendor's console takes, printed by `plan`         |
|  [09]   | Directory events and queues       | `events` of each `identity()`                     | A reader in the relay over `ListEvents` from a kept point, each event into every subscribing queue                  |
|  [10]   | Mail domain and zone              | `mail()` and the environment's `zone`             | `mail.<zone>` at the vendor, its DKIM and `send.` records, `_dmarc.mail` at `p=reject; adkim=s`, the apex untouched |
|  [11]   | Mail and the vendor               | `mail({ from })`                                  | A sending key scoped to that domain, held by the relay alone; submission by the member's own interface              |
|  [12]   | Received mail and its app         | `received` in one app's `events` for its `from`   | MX of `mail.<zone>`, the vendor's receiving, body and attachments fetched by the full-access key, the app's queue   |
|  [13]   | Mail outcomes and their send      | Any `events` but `received`                       | One vendor webhook per account at `hooks.<zone>/resend`, each outcome matched to its send by the vendor's id        |
|  [14]   | Vendor events and queues          | `<vendor>.events([...])`                          | One destination per account and mode at `hooks.<zone>/<vendor>`, its secret kept, each subscribing app's queue      |
|  [15]   | Customer endpoint and signer      | `webhooks()`                                      | Svix application `<to>` made by a message's `application` field, each send's id as `eventId`                        |
|  [16]   | Outbound outcomes and their send  | `events` of `webhooks()`                          | Svix's operational webhooks at the relay, each into the app's queue                                                 |
|  [17]   | Push and its services             | `push({ apple, google })`                         | A VAPID pair for the request's life, an APNs key per environment and FCM's from the store, each token's host        |
|  [18]   | Partner sender with a certificate | `webhook({ scheme, ca })`                         | A host of its own, `hooks-<key>.<zone>`, under `RequireAndVerifyClientCert` with that CA                            |
|  [19]   | Relay and every app               | Every row above with a queue                      | The relay as worker of each app's send queues and its database as source of each event queue (section 03.1)         |

- Rows [01] and [02] replace a console's application page, rows [10] and [11] a mail vendor's domain page and the records typed from it, row [14] a vendor's webhook page and each app's verification, and row [15] each app's retry loop
- Every row holds under both values of `scheduling`, and rows [05], [13], [14], and [18] are routes, which `growth.md` holds under both
- A preview copy registers its own redirects in its environment's directory by row [02]'s API calls, and shares that environment's relay (`shape-whole.md` [new-16])

### [03.3]-[DERIVED_FACTS]

| [INDEX] | [FACT]                                          | [OWNER]                                      | [WRITTEN]                     | [CHANGED_BY]                                                               |
| :-----: | :---------------------------------------------- | :------------------------------------------- | :---------------------------- | :------------------------------------------------------------------------- |
|  [01]   | Project, clients, machine users, redirects      | Zitadel, found again by name                 | Apply                         | An app, a route, a callback, a process reference; a preview copy's opening |
|  [02]   | Directory issuer and passkey domain             | Store's record                               | The directory's first apply   | Never by a release: a host change of a directory with passkeys is refused  |
|  [03]   | Relay's address in Zitadel's mail provider      | Zitadel, its signing key in the secret store | Apply                         | The relay's placement                                                      |
|  [04]   | Directory events' kept point                    | Relay's database                             | Each read                     | A restore of the relay's instance                                          |
|  [05]   | Mail domain, its region, records, scoped key    | OpenTofu state or the store's record         | The domain's first apply      | A zone change, shown by the plan                                           |
|  [06]   | Vendor destination and its signing secret       | OpenTofu state or the store's record         | First apply naming the vendor | A changed event list updates it in place; a changed account makes another  |
|  [07]   | Vendor event ids accepted                       | Relay's database                             | Each acceptance               | Kept 30 days, past every vendor's redelivery window read                   |
|  [08]   | Each send's vendor id and outcome               | Relay's database                             | Each submission and outcome   | The send queue's `retention`                                               |
|  [09]   | Svix application per `to`                       | Svix                                         | First send to that `to`       | Never by the engine: a customer's endpoints belong to the app              |
|  [10]   | VAPID pair, each token's APNs host, gone tokens | Secret store; relay's database               | First need; first send        | Never for the pair; a token's host on its first `BadDeviceToken`           |

### [03.4]-[SHARING]

Where two requests share a server, a limit, or a failure, against `queue-model.md` section 05:

| [INDEX] | [SHARING]                                   | [BOUND]                                                                                   | [HOLDS]                                              |
| :-----: | :------------------------------------------ | :---------------------------------------------------------------------------------------- | :--------------------------------------------------- |
|  [01]   | Every app's events in the relay's database  | Retention per event queue; disk and restore point none                                    | In part: sends sit in each app's own database        |
|  [02]   | Relay and Svix                              | An instance and a Valkey of Svix's own                                                    | Yes                                                  |
|  [03]   | Directory and every app                     | An instance of its own                                                                    | Yes                                                  |
|  [04]   | Every integration in one relay process      | Concurrency per integration, inbound requests served apart                                | In part: a crash stops all on that machine           |
|  [05]   | Every app's mail on one Resend account      | Resend's 10 requests a second per team and the free plan's 100 a day                      | No: one app's burst spends another's day             |
|  [06]   | Environments on one Resend account          | One sending environment per zone by default, the others capturing                         | Yes while capture holds; no once staging sends       |
|  [07]   | Environments on one Stripe account and mode | Refused at planning: one destination per account and mode                                 | Yes                                                  |
|  [08]   | Every sender on one Firebase project        | 600,000 messages a minute per project, which the relay keeps under from FCM's 429 answers | No: staging on production's project spends its quota |
|  [09]   | Customers' endpoints in Svix                | None per endpoint: Svix stores `rateLimit` and enforces none                              | No: one slow endpoint holds its worker's attempts    |

- Row [01]'s disk is the bound left open: one vendor's storm of events or a long outage of every receiving app fills the relay's volume, which the volume's alert names
- Row [09] is a fact of Svix's open server at `server-v1.105.0` (`src/v1/endpoints/endpoint/mod.rs:148-162`, read by no worker), which Svix Cloud's form changes

## [04]-[MEMBERS]

### [04.1]-[IDENTITY]

| [INDEX] | [MEMBER]      | [RELEASE]           | [LICENSE]  | [IDLE_HERE]                             | [ROLE]                                      |
| :-----: | :------------ | :------------------ | :--------- | :-------------------------------------- | :------------------------------------------ |
|  [01]   | Zitadel       | v4.20.5, 2026-11-18 | AGPL-3.0   | 75.2 to 81.8 MiB, login UI 74.9 to 77.4 | Default member                              |
|  [02]   | Keycloak      | 26.8.2, 2026-11-05  | Apache-2.0 | 617 MiB                                 | Measured and not designed                   |
|  [03]   | Zitadel Cloud | Service             | Service    | None                                    | Hosted form, only as an environment's first |

Facts that select and bound the form, each in `notes-identity.md` with its line:
- Zitadel's migration guide excludes global identity providers, second factors, machine keys, personal access tokens, application keys, and passkeys, and moves objects "without the event stream" (`apps/docs/content/guides/migrate/sources/zitadel.mdx:15-29` at `v4.20.5`)
- Its import gives every OIDC and API application a new client id and secret (`internal/command/project_application_oidc.go:223,227`), and no import carries a passkey (`guides/migrate/users.mdx:207`)
- A passkey's relying party is the requested domain (`internal/webauthn/webauthn.go:196-202`), so a new host breaks every passkey even on one instance
- Zitadel Cloud's free plan holds 100 daily active users and no custom domain, and Pro holds a custom domain at $100 a month (`zitadel.com/pricing`, 2026-11-25), so a free start binds passkeys to a vendor's host that a later custom domain breaks
- A machine user takes a token by client credentials with its username as client id, and the scope `urn:zitadel:iam:org:project:id:<id>:aud` puts that project in `aud` with no grant checked (`internal/domain/token.go:10-22`); an OIDC application cannot use client credentials (`proto/zitadel/application/v2/oidc.proto:25-29`)
- `ListEvents` at `POST /admin/v1/events/_search` is served and not deprecated, filtering by event and aggregate types, `from` or a range of creation dates, ascending or not, at most 1,000 a page; it holds no global cursor, since a sequence counts within one aggregate (`proto/zitadel/admin.proto:9484-9563`)
- Actions v2 targets on an event retry nothing and stop past a 5-minute age (`internal/execution/worker.go:38-58`), so an Actions target is no durable source
- The HTTP mail provider posts `contextInfo`, `templateData` with its subject, and `args`, never the rendered HTML, signed by `ZITADEL-Signature: t=<unix>,v1=<hex HMAC-SHA256>`, and retries a non-2xx up to ten times in its default mode (`internal/notification/types/user_email.go:48-71`, `cmd/defaults.yaml:568,594`)
- Its HTTP client refuses every private range by default, `ZITADEL_HTTPCLIENT_DENYLIST` (`cmd/defaults.yaml:1128-1143`)
- SCIM 2.0 is a preview at `/scim/v2/{orgId}`, users without groups, under a bearer token (`apis/scim2.mdx:2,15`)
- Zitadel's documents support PostgreSQL 14 to 18 (`self-hosting/manage/database/index.mdx:23`), and it migrated and served on 19.0 here

### [04.2]-[MAIL]

| [INDEX] | [MEMBER_OR_VENDOR] | [RELEASE]           | [LICENSE]               | [INTERFACE_THE_RELAY_SUBMITS_BY]                | [ROLE]                                   |
| :-----: | :----------------- | :------------------ | :---------------------- | :---------------------------------------------- | :--------------------------------------- |
|  [01]   | Mailpit            | v1.34.0, 2026-11-17 | MIT                     | `POST /api/v1/send` (`server/apiv1/send.go:51`) | Default member: capture                  |
|  [02]   | Resend             | Service             | Service                 | `POST /emails` with `Idempotency-Key`           | Hosted form                              |
|  [03]   | Stalwart           | v1.2.0, 2026-11-23  | AGPL-3.0 and enterprise | SMTP submission over the private network        | Self-hosted delivery where port 25 opens |

Resend, read 2026-11-25 (`notes-mail-push.md` items 1 to 7):
- An idempotency key holds 24 hours; a repeat answers the first email id, and a different body under one key answers 409
- A `sending_access` key can be scoped to one domain by `domain_id` and created by `POST /api-keys`; received mail and its attachments need `full_access`
- Receiving takes an MX on the domain's own name, catches every address there, and posts `email.received` with metadata alone; `GET /emails/receiving/{id}` gives body and headers, and attachment links last one hour
- Sending records sit on `send.<domain>` and receiving on `<domain>`, so one subdomain does both; DMARC is the owner's record, which the engine writes
- Webhooks are created by `POST /webhooks` and signed with Svix's headers; the free plan holds one endpoint, Pro five
- Every account's data stays in the United States whatever its sending region, and every plan holds 10 requests a second per team
- `GET /emails` filters by nothing but paging, so an uncertain send is settled by its idempotency key within 24 hours

Ports a mail form meets, from each vendor's page that day:
- DigitalOcean blocks 25, 465, and 587 on every Droplet with no unblock, so SMTP from an app is no contract the product can hold
- Google Compute Engine and Vultr block 25 alone, Linode 25, 465, and 587 on some new accounts, and Scaleway SMTP by default
- No page read blocks outbound 443, so the relay's HTTPS submission reaches every hosted sender from every machine vendor

### [04.3]-[WEBHOOKS]

| [INDEX] | [MEMBER]         | [RELEASE]                     | [LICENSE]  | [IDLE_HERE]                         | [ROLE]                               |
| :-----: | :--------------- | :---------------------------- | :--------- | :---------------------------------- | :----------------------------------- |
|  [01]   | Svix server      | `server-v1.105.0`, 2026-11-11 | MIT        | 13.6 to 21.8 MiB, Valkey 4.5 to 5.8 | Default member                       |
|  [02]   | Svix Cloud       | Service                       | Service    | None                                | Hosted form, one API with row [01]   |
|  [03]   | Hookdeck Outpost | v1.11.1, 2026-11-24           | Apache-2.0 | Not run this round                  | Candidate with an open tenant portal |

Svix's server at `server-v1.105.0`, under `server/svix-server/` (`notes-webhooks.md` items 1 to 7):
- A message commits to PostgreSQL before its enqueue (`src/v1/endpoints/message.rs:430-458`); a failed enqueue answers 500 and leaves the row, and no sweep or startup recovery schedules it
- An app with no matching endpoint, cached 30 seconds, skips the enqueue, so an endpoint added after a message never receives it
- `eventId` is unique per application with no window (`migrations/20220123205937_initial.up.sql:74`), and `GET .../msg/{msg_id}` takes an `eventId` (`message.rs:508`)
- Idempotency keys sit in the configured cache for 12 hours, caching 2xx answers alone (`src/core/idempotency.rs:32-34,321-350`)
- Queues are memory, Redis forms, or RabbitMQ, a Redis queue surviving a restart only with Redis persistence; a task is redelivered after 45 seconds and dead after three receives (`src/queue/redis.rs:255-262`)
- Operational webhooks emit `endpoint.disabled`, `message.attempt.failing`, `.exhausted`, and `.recovered` among seven (`src/core/operational_webhooks.rs:95-110`)
- Payloads expire at 90 days by default while message rows stay until `svix-server prune` (`config.default.toml:118-121`)
- Private addresses are refused unless `whitelist_subnets` names them, `endpoint_https_only` and `whitelabel_headers` are off by default, the retry schedule spans about 27.6 hours, and a 3xx is a failure
- The server sends no Standard Webhooks endpoint challenge

Standard Webhooks v1.3.0 (`spec/standard-webhooks.md:258-281`): its example retries span 75 hours 35 minutes, a 3xx is a failure, a 410 disables the endpoint, and the challenge is an optional extension.

### [04.4]-[PAYMENT_EVENTS_AND_PUSH]

Stripe, read 2026-11-25 (`notes-webhooks.md` items 8 to 12):
- Thin events for v1 resources are named `v1.checkout.session.completed` and `v1.invoice.paid`, each holding `related_object` and `context`, and the SDK's `fetchEvent` and `fetchRelatedObject` read each at the handler's own API version
- `GET /v2/core/events` lists 30 days back by `created`, `object_id`, and up to 20 `types`, with no delivery filter, so a replay lists a time range and drops event ids already accepted
- An account holds 16 event destinations per mode, one destination takes connected accounts by `events_from`, and its signing secret returns only on creation with `include`
- An account holds up to five sandboxes, made in the Dashboard alone
- Live mode retries for three days, a sandbox three times over a few hours, under `Stripe-Signature: t=...,v1=...`

Push (`notes-mail-push.md` items 9 to 11):
- Apple's team keys are restricted to the sandbox or production environment, two per environment, while keys made before keep both; a token of the other environment answers `400 BadDeviceToken`, a gone one `410 Unregistered`
- FCM holds 600,000 messages a minute per project, answers `429 RESOURCE_EXHAUSTED` with a `retry-after` it may omit, and a gone token `404 UNREGISTERED`
- RFC 8292 section 4.2 has a push service refuse a message signed by a key other than its subscription's, so a new VAPID pair orphans every subscription, and RFC 8030 section 7.3 answers 404 for an expired one
- `apns-h2` 0.11.0, `web-push-native` 0.5.0, and FCM's one `POST` beside a token from `gcp_auth` 0.13.0 are the round-two picks, not read again this round

### [04.5]-[TRIALS]

| [INDEX] | [TRIAL]                                | [RESULT]                                                                                                                                                                                                                                                  |
| :-----: | :------------------------------------- | :-------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | Idle members on PostgreSQL 19          | Zitadel, its login UI, Svix, its Valkey, Mailpit, and three PostgreSQL 19 instances served; readings of section 02.4 (`stats-idle.txt`, `stats-second.txt`)                                                                                               |
|  [02]   | Zitadel's events listed                | `POST /admin/v1/events/_search` answered 200 from `instance.added`, sequence 1, and a filter by type found `user.human.added` and `user.human.email.code.added` of a new user                                                                             |
|  [03]   | Zitadel's HTTP mail provider           | Refused at a private address under the default deny list; with the deny list narrowed, a new user's code mail reached the catcher as JSON of `templateData` and `args`, signed, and was posted again at about 2-second intervals while the catcher failed |
|  [04]   | A machine user's token for another app | `POST /v2/users/new`, `/secret`, then client credentials with `urn:zitadel:iam:org:project:id:<api>:aud` returned a JWT whose `aud` was the `api` project's id                                                                                            |
|  [05]   | Svix by `eventId`                      | A message with `eventId` `order-1` was read back by `GET /msg/order-1`, and a second message with that `eventId` under another idempotency key answered 409                                                                                               |
|  [06]   | Svix with its Valkey stopped           | A new message answered 500 and wrote no row, since the idempotency lock on the Redis cache failed before the insert; the insert-then-enqueue gap stays a fact of source                                                                                   |
|  [07]   | Mailpit's send API                     | `POST /api/v1/send` answered an id, and `GET /api/v1/search?query=subject:"Order 42"` returned the message                                                                                                                                                |
|  [08]   | Keycloak on PostgreSQL 19              | `start-dev` ready in 14.3 s, 617 MiB after three minutes                                                                                                                                                                                                  |

## [05]-[QUESTIONS]

### [05.1]-[ANSWERED]

| [INDEX] | [QUESTION]                                       | [ANSWER]                                                                                                                                                                         | [BY]                    |
| :-----: | :----------------------------------------------- | :------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :---------------------- |
|  [01]   | Which directory member                           | Zitadel: tenants, SAML and OIDC per organization, SCIM in, passkeys, at about 160 MiB against Keycloak's 617                                                                     | 04.1, trials [01], [08] |
|  [02]   | Can a directory move to a hosted form            | No: passkeys, keys, and history stay behind and every client id changes, so the store moves and the member stays                                                                 | 04.1                    |
|  [03]   | What decides a client's kind                     | Fields stated and the base: `callback` on a process is confidential, on `files` public; the IETF's browser-app guidance puts a SPA's client in its backend                       | 05.2 F6                 |
|  [04]   | How does one app call another with no user       | A machine user per caller, its token holding the target's project in `aud`                                                                                                       | Trial [04]              |
|  [05]   | How do directory events arrive once and in order | Read from `ListEvents` by creation date with a minute's overlap and dedup by aggregate id and sequence, at least once and in order per user                                      | Trial [02], 04.1        |
|  [06]   | How does the directory send mail                 | Through the relay: Zitadel's signed HTTP provider, the relay rendering `templateData` into one template of the engine's and sending it as any mail                               | Trial [03]              |
|  [07]   | What does an app hold to send mail               | A send link and its address; the relay holds the key and submits by the member's own interface                                                                                   | 04.2                    |
|  [08]   | Which mail form is the default                   | Mailpit, capturing: a bare `mail()` is valid everywhere and is refused at planning in an environment with machines until its `forms` names a form that delivers (decision [596]) | 05.2 F7                 |
|  [09]   | Who owns a received address                      | The one app whose `mail()` holds that `from` with `received`; two are refused at check, and mail to another address is counted and dropped                                       | 05.2 F8                 |
|  [10]   | Which environment sends from `mail.<zone>`       | The one with no `label`; a `label`ed one with machines names a sending form in its own `forms` and sends from `mail-<label>.<zone>` (decision [597])                             | 05.2 [SW9]              |
|  [11]   | Who owns a vendor's destination                  | The environment holding that account's credential in that mode; a second environment on it is refused by name                                                                    | 05.2 F2                 |
|  [12]   | What identifies an outbound webhook              | The send's own id, as `eventId` and idempotency key; a key merges per queue as `work-model.md` [new-3] states                                                                    | Trial [05], 05.2 F3     |
|  [13]   | Whether a Svix message is scheduled              | A 2xx proves the enqueue; a 5xx or a timeout is read back by `eventId` and resent only to endpoints whose filters match                                                          | 04.3, 05.2 F3           |
|  [14]   | What identifies a push sender                    | Its request: one VAPID pair and the backend's APNs and FCM credentials in every environment and region                                                                           | 05.2 F9                 |
|  [15]   | Where an mTLS partner lands                      | A host of its own under Traefik's `RequireAndVerifyClientCert`, since TLS options bind per host and `passTLSClientCert` keeps a forged header where no certificate came          | 05.2 [P14]              |
|  [16]   | How a test asserts a send or injects an event    | `sent`, `deliver`, and `token` of `zirbana/test` over Mailpit, the relay, and the directory                                                                                      | Trials [03], [04], [07] |

### [05.2]-[FAULTS_OF_THE_SECOND_ROUND]

Each fault of `behind/second-round-integrations.md` (F1 to F11), fault F9 of `behind/second-round-shape-whole.md` ([SW9]), and findings F11 and F14 of `behind/product.md` ([P11], [P14]), tested against its sources:

| [INDEX] | [FAULT]                                       | [TEST]                                                                                                                               | [OUTCOME]                                                                                                               |
| :-----: | :-------------------------------------------- | :----------------------------------------------------------------------------------------------------------------------------------- | :---------------------------------------------------------------------------------------------------------------------- |
|  [01]   | F1: a move to Zitadel Cloud keeps nothing     | Holds, and more: client ids change on import, and the free plan's host binds passkeys a custom domain later breaks                   | Landed: no identity move; Zitadel Cloud only as a first form at Pro; the store moves, [new-4]                           |
|  [02]   | F2: a region took a second Stripe account     | Holds: 16 destinations per mode, `events_from` for connected accounts                                                                | Landed: one owner per account and mode, a second environment refused until a cross-environment send has a form, [new-8] |
|  [03]   | F3: outbound identity and scheduling          | Holds for scheduling (insert, then enqueue, no sweep); refused for the window, since `eventId` holds with none                       | Landed: send id as `eventId`, merge per `to` and `key`, acceptance and scheduling observed apart, [new-10]              |
|  [04]   | F4: relay and Svix share one instance         | Holds (`queue-model.md` section 05 rows [05], [06])                                                                                  | Landed: sends homed in each app, Svix's own instance and Valkey, per-integration recovery, section 03.1, [new-9]        |
|  [05]   | F5: snapshot names on a thin event            | Holds: Stripe's catalog names `v1.` thin events                                                                                      | Landed in `shape-whole.md` and here; an event past 30 days goes dead, [new-8]                                           |
|  [06]   | F6: a client's kind from its base             | Holds for a native app with no route; refused for a SPA in a server app, which the IETF's browser-app guidance serves by its backend | Landed: roles by field, one request holding several, no secret on `files`, [new-2]                                      |
|  [07]   | F7: SMTP is no mail contract                  | Holds: DigitalOcean blocks 587 too, and an app's SMTP retry is a retry by hand                                                       | Landed: no SMTP for apps or the directory, submission by the member's interface, [new-6]                                |
|  [08]   | F8: received mail has no owner                | Holds: Resend catches every address, attachments need `full_access`                                                                  | Landed: one app per address, the relay fetching with the full key, [new-7]                                              |
|  [09]   | F9: push in a second region                   | Holds: a new VAPID pair orphans subscriptions, APNs keys are per environment, FCM's quota is per project                             | Landed: a sender per request, the token's host derived, the quota kept from 429 answers, [new-11]                       |
|  [10]   | F10: credential lifecycles and costs          | Holds for Zitadel's master key and Svix's main secret; Doppler's plan tier refused by the owner's ruling of 2026-11-24               | Landed: each credential by its issuer's lifecycle, [new-12]; Zitadel Pro's $100 read, section 04.1                      |
|  [11]   | F11: directory events are not durable         | Holds: Actions targets retry nothing                                                                                                 | Landed in a stronger form: the events list read from a kept point, [new-5]                                              |
|  [12]   | [SW9]: roles, received owners, Zitadel's mail | Holds for received owners and Zitadel's HTTP provider; refused for a SPA's role, as row [06]                                         | Landed: [new-2], [new-6], [new-7]; Resend's 24 hours bound only a resubmission, section 03.1                            |
|  [13]   | [P11]: request shapes across files            | Holds                                                                                                                                | Landed: this file states `shape-whole.md`'s and `work-model.md`'s forms                                                 |
|  [14]   | [P14]: a partner's mTLS through Traefik       | Holds in part: options bind per host, and a forged header passes `VerifyClientCertIfGiven`                                           | Landed: a host per such sender under `RequireAndVerifyClientCert`, [new-9]                                              |

### [05.3]-[OPEN]

| [INDEX] | [QUESTION]                                                                                                                 | [CLOSED_BY]                                                                                                                                                            |
| :-----: | :------------------------------------------------------------------------------------------------------------------------- | :--------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | Resend's domain, scoped key, webhook, and receiving flow end to end                                                        | One apply against a Resend account and a test zone                                                                                                                     |
|  [02]   | Stripe's provider making a thin event destination and returning its secret                                                 | One apply of `stripe_v2_core_event_destination` with a sandbox key                                                                                                     |
|  [03]   | Whether a push that began before a `ListEvents` read and took its advisory lock after it commits more than a minute behind | Concurrent pushes against one reader with the overlap set to zero, counting missed events                                                                              |
|  [04]   | Whether Svix's operational webhooks reach the relay through a management organization's application                        | One endpoint disabled on a self-hosted server with `operational_webhook_address` set                                                                                   |
|  [05]   | FCM through federation from a machine off Google Cloud                                                                     | One `messages:send` with `validate_only` under a federated token                                                                                                       |
|  [06]   | The relay's memory and its lease rate as the worker of every app's sends                                                   | Slice [I2]'s live case                                                                                                                                                 |
|  [07]   | Which preview copy receives an event of its environment's Stripe sandbox                                                   | `shape-whole.md` section 05.3 row [04]                                                                                                                                 |
|  [08]   | An environment on another environment's vendor account, for cells                                                          | `shape-whole.md` section 05.3 row [05]                                                                                                                                 |
|  [09]   | Svix Cloud's price and its idempotency against the open server's                                                           | Svix's pricing page and one message sent twice to a free Svix Cloud application                                                                                        |
|  [10]   | Whether the project audience scope enters a user's token in a code flow, as it entered a machine user's                    | One authorization request with that scope on a trial instance                                                                                                          |
|  [11]   | Whether an anonymous sandbox of `stripe sandbox create` serves one laptop past the account's five, for seven days          | Two such sandboxes made and each one's event list read                                                                                                                 |
|  [12]   | Owner: an environment with no `label` whose directory captures mail, so users can verify no address and reset nothing      | (a) `plan` states it and applies, at no cost to decision [37]; (b) `plan` refuses it, naming the forms that deliver, amending decision [37] for that environment alone |

### [05.4]-[COMPANIES]

The ten companies of `coverage.md` section 01 against these forms:

| [INDEX] | [COMPANY]          | [SERVED_WITH_NO_SECOND_FILE]                                                                       | [GAP]                                                         |
| :-----: | :----------------- | :------------------------------------------------------------------------------------------------- | :------------------------------------------------------------ |
|  [01]   | Marketplace        | `stripe.events` with `connect`, payouts sent in the payment's transaction, sellers' mail           | A cell on one Stripe account, row [08] of 05.3                |
|  [02]   | Tenant SaaS        | Organizations with SAML or OIDC each, SCIM in, `user.removed` replayable, `of` for a second region | SCIM is a preview, users without groups                       |
|  [03]   | AI product         | Identity, receipts, Stripe events, calls between apps by machine users                             | None read                                                     |
|  [04]   | Ledger             | A partner's HMAC by `webhook({ scheme })`, a partner's mTLS by `ca`                                | Outbound mTLS and a fixed egress address to a partner         |
|  [05]   | Device fleet       | Operators by the directory, push for the companion app                                             | Device certificates and MQTT, a topic of its own              |
|  [06]   | Media pipeline     | A transcoding vendor's events by shape [02] of 04.3's schemes, mail                                | None read                                                     |
|  [07]   | Analytics product  | Identity, alerts to customers by `webhooks()`                                                      | Payload residency at Resend, which keeps data in the US       |
|  [08]   | Mobile backend     | Sign in with Apple, a native client, push to APNs and FCM, gone tokens suppressed                  | A burst past 600,000 a minute needs Google to raise the quota |
|  [09]   | Shop               | Stripe events, receipts, replies by `received`, bounces                                            | None read                                                     |
|  [10]   | Developer platform | Customer webhooks with attempts, failing and disabled endpoints as events, Svix Cloud by one row   | A tenant portal on the open server, and limits per endpoint   |

Inbound schemes a vendor module states as data, round two's five shapes with Zitadel's added to shape [02]:

| [INDEX] | [SHAPE]                     | [VENDORS]                                                           |
| :-----: | :-------------------------- | :------------------------------------------------------------------ |
|  [01]   | `id.timestamp.body`, base64 | Standard Webhooks, Svix, Resend, Polar, Clerk                       |
|  [02]   | `timestamp.body`, hex       | Stripe, Zitadel, Paddle `:`, Slack `v0:ts:`, WorkOS in milliseconds |
|  [03]   | Body alone                  | GitHub hex, Lemon Squeezy hex, Shopify base64                       |
|  [04]   | URL and sorted parameters   | Twilio                                                              |
|  [05]   | Asymmetric or a JWT         | Telnyx ed25519, Vonage HS256 JWT, Standard Webhooks `v1a`           |

### [05.5]-[A_COMPANY_THAT_BREAKS_IT]

The central assumption is that one relay per environment, the one worker of every app's sends, keeps up with the company's integrations. A developer platform at volume breaks it: 10 million customer webhooks a day average 116 a second and peak at thousands. Traced through the form:
- `work-model.md` section 05.2 moved 1,150 to 1,280 rows a second from three sources on this Mac's guest, a rate of the same leases and commits the relay runs, so one relay holds the average and not a peak; the backlog waits in each sender's own database, delayed and never lost
- Svix's open server enforces no per-endpoint limit, so one customer's slow endpoint holds attempts others wait behind, which `svix.cloud()` changes by one row
- Growth that serves it is placement: relay replicas under `'cluster'`, and the `relay` instance at a hosted form by `forms`, each an environment row; what no row gives is a relay instance per app, which a request with that throughput would need as `serves` of `instance(postgres, 'relay', ...)`, the one word that splits an instance today

## [06]-[DRAFTED_ROWS]

Rows in the form of `DESIGN.md` section 16. They replace this file's round-two rows [new-1] to [new-14] whole, and amend `shape-whole.md` [new-7] to [new-9] where named; rows [new-6] and [new-7] are decisions [596] and [597], and decisions [625] and [626] amend rows [new-1] to [new-3] and [new-14]:

> | [new-1] | `events` of an integration request (`identity`, `mail`, `webhooks`, `push`) lists which of that integration's events its app receives, from the category's closed set, as a queue at `<key>.events` homed in the app's database, the relay's database its sender; `<vendor>.events([...])` is the same concept for a vendor module, named by the vendor's own types; mail's `receive` and push's `<key>.gone` queue leave, and an outbound webhook request lists no types it sends | One word for one concept (`SHAPE.md` rule [04]), and `receive` now names a queue's receiver (`work-model.md` [new-1]) (integrations, 2026-11-25) |

> | [new-2] | An identity request states the roles its app holds, each one field, and one request holds every role it states: `identity()` is a resource server, a Zitadel project of its own whose id is `AUDIENCE`, beside `ISSUER`, `DISCOVERY_URL`, and `JWKS_URL`; `callback` adds a sign-in client in that project, confidential with `CLIENT_ID`, `CLIENT_SECRET`, `CALLBACK`, and `SCOPES` on an app with a process, public with PKCE and no secret on a `files` app, `SCOPES` holding `openid`, `profile`, `email`, and `urn:zitadel:iam:org:project:id:<id>:aud` of each app whose process this app names and which holds `identity`; every client and machine user the engine makes issues JWT access tokens; `native` adds a native client for the redirects it lists, given as `NATIVE_CLIENT_ID`; amends `shape-whole.md` [new-7] and replaces decision [31]'s identity half | Zitadel lists every client of one project in `aud` and another project's only by that scope, a client made with no token type issues opaque tokens a JWT check refuses (`proto/zitadel/application/v2/oidc.proto:49-52`), a `files` app holds no secret, and a browser app's code exchange belongs in its backend (round two, `behind/second-round-integrations.md` F6) (integrations, 2026-11-25) |

> | [new-3] | An app naming another app's process under `needs`, where both apps hold `identity`, receives under that key the target's `AUDIENCE` and a credential of its own, `CLIENT_ID` and `CLIENT_SECRET` of a Zitadel machine user the engine makes per caller and target, which takes a token by client credentials with the scope `urn:zitadel:iam:org:project:id:<id>:aud`; amends `SHAPE.md:444` | A machine user's client-credentials token carried the `api` project in `aud`, and an OIDC application cannot use that grant (trial [04], `proto/zitadel/application/v2/oidc.proto:25-29` at v4.20.5) (integrations trials, 2026-11-25) |

> | [new-4] | An environment's directory is Zitadel with its login UI on a PostgreSQL instance `identity` of its own; its host is `route(identity, ...)` or `auth` with the environment's `label`, and that host is its issuer and its passkeys' domain, so a host change of a directory holding passkeys is refused by name; its mail goes through the relay (row [new-6]); its values sit on `instance(identity, 'main', { logins, organizations, of })`; Zitadel Cloud is a form only at an environment's first apply, on a plan with a custom domain, and a change between a directory's forms is refused by name, listing passkeys, keys, history, and client ids as what no import carries; amends `shape-whole.md` [new-6] and [new-7] and replaces this file's round-two [new-3] | No Zitadel import carries a passkey and each gives new client ids, a passkey binds to its requested domain, and Zitadel Cloud's free plan holds no custom domain (`notes-identity.md` items 1 and 7) (integrations, 2026-11-25) |

> | [new-5] | Directory events reach an app's queue through a reader in the relay over Zitadel's `ListEvents`, ascending by creation date from a point the relay keeps in its database, each read starting a minute before that point and dropping every event whose aggregate id and sequence it already took, each event mapped to the category's name and its OIDC claims; Actions targets carry no event an app receives | Actions targets on an event retry nothing and stop past five minutes, and `ListEvents` lists the event store, which only appends, with no global cursor, capped at `now()` and behind every open push, whose advisory lock it awaits, so the minute covers a push that began before a read and took its lock after it (`internal/execution/worker.go:38-58`, `proto/zitadel/admin.proto:9484-9563`, `internal/eventstore/v3/push.go:59` at v4.20.5; trial [02]) (integrations trials, 2026-11-25) |

> | [new-6] | `mail({ from, events })` is a private queue of its app (`work-model.md` [new-1]) whose one worker is the relay: `zirbana.send` writes in the sender's transaction, and the relay leases each message and submits each message through its member's own interface, Resend's `POST /emails` with the send's id as `Idempotency-Key`, Mailpit's `POST /api/v1/send`, or Stalwart's SMTP submission over the private network; no app and no directory holds a mail credential or an SMTP value; Mailpit is the category's default member and captures, so a bare `mail()` is valid in every environment and `plan` states that it delivers nothing; the directory's mail arrives at the relay through Zitadel's signed HTTP provider, the engine leaving the relay's one address out of `ZITADEL_HTTPCLIENT_DENYLIST`, and the relay renders its `templateData` into one template of the engine's; replaces decision [481], amends `shape-whole.md` [new-8], and leaves `BRIEF.md` decision [37] as it stands | DigitalOcean blocks 587 on every Droplet and no page read blocks 443, an app's SMTP retry is a retry decision [72] refuses, Zitadel's HTTP provider sends template data and retries a failure, and Mailpit's send API took a message (`notes-mail-push.md` items 1, 8, 12; trials [03], [07]) (integrations trials, 2026-11-25) |

> | [new-7] | A zone's mail domain is `mail.<zone>`, registered at the mail vendor by the environment of that zone with no `label`, its DKIM and `send.` records written into the zone, `_dmarc.mail` at `p=reject; adkim=s`, its MX written once an app lists `received`, and the apex left as found; a `label`ed environment captures mail in Mailpit on its machine unless its own `forms` names a sending form, and then sends from `mail-<label>.<zone>`; a received address `<from>@mail.<zone>` belongs to the one app whose `mail()` holds that `from` with `received`, two such apps refused at check, and mail to an address no app owns is counted and dropped; the relay fetches body and attachments with the account's full-access key, puts attachments to 1 MiB inline into the owner's queue, and puts larger ones into a bucket of its own at the backend's object storage form, the event holding a link signed for seven days, the longest an S3 signature holds; the sending key is scoped to its domain and held by the relay alone; amends `shape-whole.md` [new-8], and [new-1] where a backend's mail form would reach a `label`ed environment | Resend catches every address of a receiving domain, sends metadata alone, and needs `full_access` for bodies and attachments, whose links last an hour; RFC 9989 fits `p=reject` to a transactional domain (`notes-mail-push.md` item 3; round two) (integrations, 2026-11-25) |

> | [new-8] | A vendor's events are `<vendor>.events([...], { connect })`, by the vendor's own types: the engine makes one destination per vendor account and mode at `hooks.<zone>/<vendor>` with the environment's `label`, owned by the environment holding that credential, Stripe's a thin event destination with `events_from: ['@self', '@accounts']` under `connect`, and keeps its secret; the record hands the vendor's credential as `API_KEY`; an environment on an account and mode another environment owns is refused at planning, naming the owner, a gap of a form until a send between environments has one; each non-production environment and each person's `local` holds a sandbox of its own, which a person makes in Stripe's Dashboard, and past an account's five the plan states which share one and that each receives the other's events; after a restore of the relay and under `local`, the relay lists the vendor's events from a time and accepts each id it lacks; an event older than the vendor's retrieval window goes to the queue's dead place; amends `shape-whole.md` [new-9] and replaces this file's round-two [new-6] and [new-10] | An account holds 16 destinations per mode, each receiving every event of its types, one destination takes connected accounts, sandboxes are made in the Dashboard alone, and the events list goes back 30 days by creation time (`notes-webhooks.md` items 9 to 11; `behind/second-round-integrations.md` F2) (integrations, 2026-11-25) |

> | [new-9] | The relay is the engine's binary as `zirbana relay`, a daemon under `'machine'` and a two-replica workload under `'cluster'`, routed at `hooks.<zone>`; it is the one worker of every app's mail, webhooks, and push queues, each homed in its app's own database, leasing them under a role granted `lease`, `renew`, `complete`, and `fail` on those queues alone; its database, on the PostgreSQL instance `relay` of its own, holds acceptance records, vendor ids, gone tokens, and kept points, and is a sending database of every event queue, reached only through `work-model.md` [new-4]; it commits each verified event, keyed by its vendor id and kept 30 days, with one outbox row per subscribing queue before it answers 2xx, and moves an event row no app takes within its queue's `retention` to a dead record with an alert; its integrations run with a concurrency each and inbound requests apart; after a restore it recovers by each integration's list or kept point; a sender stating `ca` of `webhook({ scheme, ca })` takes a host of its own, `hooks-<key>.<zone>`, under Traefik's `RequireAndVerifyClientCert` with that CA; replaces this file's round-two [new-7], `SHAPE.md:550`, and `DESIGN.md:990`, and amends `work-model.md` [new-15], whose relay received sends into its own database | No open member verifies the vendors' schemes, a restore of a relay homing sends would offer again every send acknowledged after its restore point while Resend dedups 24 hours and APNs and FCM nothing (this file's second round, F1), an outbound backlog must not stop an acceptance, and Traefik binds TLS options per host while `passTLSClientCert` keeps a forged header where no certificate came (`behind/second-round-integrations.md` F4; `notes-mail-push.md` item 13) (integrations, 2026-11-25) |

> | [new-10] | `webhooks({ events })` is delivery to a backend's customers: a send `{ to, type, data }` is a private queue of its app whose one worker is the relay, which submits with `application` naming `<to>`, so Svix makes that application on its first message, and with the send's own id as `eventId` and as idempotency key; a 2xx proves the message stored and enqueued, and a submission answered 5xx or timed out is first read back by `GET .../msg/{eventId}` and, where found with no attempt, resent only to endpoints whose filter types, channels, enabled state, and creation before the message match, since Svix's resend checks none of them; acceptance, scheduling, and delivery are three observations; Svix's server is the default member on a PostgreSQL instance and a Valkey of its own under `noeviction` with append-only persistence, `whitelabel_headers` and `endpoint_https_only` on outside `local`, `retry_schedule` the Standard Webhooks example, and `svix-server prune` on a timer past the relay's longest retention; Svix's operational webhooks reach the relay and the app's `events`; Svix Cloud is the hosted form, and a move to it copies each application and endpoint with its secret by API; replaces this file's round-two [new-8] | Svix commits a message before its enqueue with no sweep and answers only after the enqueue, holds `eventId` per application with no window and reads a message by it, caches idempotency 12 hours, emits seven operational events, and resends to a named endpoint with no filter checked (`notes-webhooks.md` items 1 to 6; `src/v1/endpoints/attempt.rs:983-1023`, `message.rs:144,444-470` at `server-v1.105.0`; trials [05], [06]) (integrations trials, 2026-11-25) |

> | [new-11] | `push({ apple, google })` names APNs's topic and FCM's project, each requiring its credential in the store (`APNS_TEAM_ID` and an APNs key with its id for each environment its restriction names, one key made before 2025 serving both; `FCM_SERVICE_ACCOUNT`), and Web Push needs no field; the engine makes one VAPID pair per push request for the backend's life, the same in every environment and region, and gives `VAPID_PUBLIC_KEY`; the relay sends a token to APNs's production host first and records its host on a `BadDeviceToken` from the other, refuses by name a token of an environment whose key the store lacks, keeps each FCM project under its quota from 429 answers and their `retry-after`, sixty seconds where absent, records a token answered 404 or 410 as gone, refuses later sends to it, and puts `gone` into the app's `events`; replaces this file's round-two [new-9] | A new VAPID pair orphans every subscription, Apple's newer keys hold one environment, a key of the wrong one answers `403 BadEnvironmentKeyIdInToken` and a token of the other `BadDeviceToken`, and FCM's 600,000 a minute is per project (`notes-mail-push.md` items 9 to 11; `behind/second-round-integrations.md` F9) (integrations, 2026-11-25) |

> | [new-12] | A credential is pasted, made, or generated, and follows its issuer's lifecycle: a person pastes a vendor's root key, a social login's client, Apple's key, or a Firebase service account into the store once; the engine makes a scoped key, a destination's secret, a machine user's secret, or a mail provider's signing key through that root key or the member's API; it generates passwords, Zitadel's master key, Svix's main secret, and each VAPID pair; a made or generated credential rotates by a second, every reader rolled, the first retired after the release, where its issuer rotates it, and Zitadel's master key, Svix's main secret, and a VAPID pair are kept for their instance's life; replaces this file's round-two [new-11], and its [new-12] leaves for `shape-whole.md` [new-3] | Zitadel documents one unchanged master key and Svix's main secret is immutable (`behind/second-round-integrations.md` F10), and RFC 8292 refuses a message under a new VAPID key (integrations, 2026-11-25) |

> | [new-13] | A vendor's file in `crates/providers` holds its option types, the category or slot it serves, its credential's variable names, the Terraform resources it writes where the vendor's own or HashiCorp's provider holds them, an API procedure of observe, create, and retire where none does, the values it hands an app, and its event scheme as one of five shapes; community providers do not enter; restates this file's round-two [new-13] with Zitadel's scheme among shape [02] | Pulumi, Alchemy, SST, and OpenTofu keep the vendor mapping in product code and ask no consumer for it (round two) (integrations, 2026-11-25) |

> | [new-14] | `zirbana/test` gives `sent(fixture, query)`, the messages an app sent through a mail, webhooks, or push fixture, `deliver(fixture, event)`, an event signed as its source signs and put into the app's queue through the fixture's relay, and `token(fixture, user)`, a user's access token from a directory fixture through Zitadel's session API with no browser; a mail fixture is Mailpit, and `sent` reads its search | Mailpit's send and search APIs, and round two's headless token through Zitadel's sessions (trial [07], round two trial [07]) (integrations trials, 2026-11-25) |

## [07]-[CHANGES]

### [07.1]-[SPECS]

| [INDEX] | [LINE]                          | [CHANGE]                                                                                                                  |
| :-----: | :------------------------------ | :------------------------------------------------------------------------------------------------------------------------ |
|  [01]   | `DESIGN.md:238`                 | Identity: asked by app, default Zitadel, other Keycloak, a project and clients per app, server or vendor                  |
|  [02]   | `DESIGN.md` section 06.1 table  | Rows for mail (default Mailpit, Stalwart; Resend hosted) and webhooks (Svix; Svix Cloud), each asked by app               |
|  [03]   | `DESIGN.md:248`, `:253`         | Removed: mail is a category, and identity has members                                                                     |
|  [04]   | `DESIGN.md:990`, `SHAPE.md:550` | A vendor's events are a queue the relay fills, and no app route verifies one                                              |
|  [05]   | `DESIGN.md:1262` decision [31]  | Its identity half replaced by [new-2]                                                                                     |
|  [06]   | `DESIGN.md:1712` decision [481] | Replaced by [new-6]                                                                                                       |
|  [07]   | `SHAPE.md:3`, `:169`            | `resend`, `stripe`, `svix` among vendor modules; `identity`, `mail`, `webhooks`, `push` among the imports                 |
|  [08]   | `SHAPE.md:231`                  | An app names no machine, vendor of a part's form, port of a part, or credential, and names a vendor whose events it reads |
|  [09]   | `SHAPE.md:441-444`              | Property lists of section 02.2, and a process key's `AUDIENCE`, `CLIENT_ID`, `CLIENT_SECRET` of [new-3]                   |
|  [10]   | `SHAPE.md:519`                  | A send link of an integration is a queue link whose home is the relay's database                                          |
|  [11]   | `SHAPE.md` section 06           | `sent`, `deliver`, and `token` of `zirbana/test`                                                                          |
|  [12]   | `coverage.md:110`, `:226`       | "Svix v2.11.1" is an SDK tag; the server is `server-v1.105.0` of 2026-11-11                                               |
|  [13]   | `shape-whole.md:241`, `:304`    | `mail` takes `from` and `events`, and the directory's mail goes through the relay by Zitadel's HTTP provider, not SMTP    |
|  [14]   | `work-model.md` [new-15]        | The relay leases each app's send queues in the app's database, and the row it amends here is [new-9]                      |

`BRIEF.md` needs no change: decision [37] holds with Mailpit as mail's default, and decision [72] is what [new-6] to [new-11] carry out.

### [07.2]-[CODE]

Landed code at `BASE` each row reaches:

| [INDEX] | [FILE]                               | [CHANGE]                                                                                                             |
| :-----: | :----------------------------------- | :------------------------------------------------------------------------------------------------------------------- |
|  [01]   | `crates/catalog/src/lib.rs:28-47`    | `Category` gains `Identity`, `Mail`, `Webhooks`; `Member` gains `Zitadel`, `Keycloak`, `Mailpit`, `Stalwart`, `Svix` |
|  [02]   | `crates/document/src/app.rs:94`      | `Request` gains `Identity`, `Mail`, `Webhooks`, `Push`, and a vendor's `Events` tagged `<vendor>.events`             |
|  [03]   | `crates/document/src/account.rs:103` | `Form` gains `resend.mail`, `svix.cloud`, `zitadel.cloud`, wherever `shape-whole.md` [new-1] moves it                |
|  [04]   | `crates/providers/src`               | `resend`, `stripe`, `zitadel`, `svix` files; `github` gains its events                                               |
|  [05]   | `crates/cli`                         | Subcommand `relay`                                                                                                   |

## [08]-[PHASE]

A phase [I], Integrations, after phase [07] and beside phase [08], since it reads [07]'s routes and DNS and `work-model.md`'s transfer, and none of delivery. Its slices in build order, each test-first:

| [INDEX] | [SLICE]                                                                                                    | [WAITS_ON]                                                  |
| :-----: | :--------------------------------------------------------------------------------------------------------- | :---------------------------------------------------------- |
|  [01]   | Request types, `events`, record property lists, and golden documents in TypeScript, Python, and C#         | `shape-whole.md` phase [R] slices [01] to [03]              |
|  [02]   | Relay: its instance, worker of send queues and source of event queues, dead record, its live case's memory | `work-model.md` slices [01] and [03], phase [06] PostgreSQL |
|  [03]   | Inbound: the five schemes against each vendor's own test vectors, dedup by event id, `deliver`             | [I2]                                                        |
|  [04]   | Mail capture: Mailpit as default member, the relay's submission over its send API, `sent`                  | [I2], phase [06] fixtures                                   |
|  [05]   | Stripe: a destination per account and mode, thin events, replay by list, polling under `local`             | [I3], phase [07] S12, open row [02] of 05.3                 |
|  [06]   | Resend: domain, records, scoped key, webhook, outcomes, receiving                                          | [I3], [I4], phase [07] S12, open row [01] of 05.3           |
|  [07]   | Zitadel: instance, login UI, route, projects, clients, machine users, HTTP mail, events reader, `token`    | [I2], [I4], phase [06] PostgreSQL, phase [07] S12           |
|  [08]   | Svix: member, its Valkey, forward, read-back and resend, operational events                                | [I2], phase [06] Valkey, open row [04] of 05.3              |
|  [09]   | Push: VAPID, APNs host per token, FCM quota, gone tokens                                                   | [I2], open row [05] of 05.3 for federation                  |
|  [10]   | Partner senders with `ca` on hosts of their own                                                            | [I3], phase [07] routes                                     |
|  [11]   | Svix Cloud and its copy move; Zitadel Cloud as a first form                                                | [I7], [I8], phase [10]                                      |

`STANDARD.md` row [193] gains, for its integrations part: "`research/integrations.md` gives identity, mail both ways, vendor events, outbound webhooks, and push as one form over one relay working every app's send queues and sourcing every event queue through `research/work-model.md`'s transfer, in phase [I] of eleven slices after [07], with fourteen drafted decisions and twelve open rows, each closed by an account's run or a sibling file's open row".

## [09]-[SECOND_ROUND]

A fresh Opus reader took the draft and its purpose with none of this author's reasons, read each claim in source at its tag, and returned `fix` with twelve faults; each is landed but where a row says otherwise:

| [INDEX] | [FAULT]                                                                                                               | [OUTCOME]                                                                                                                                                                                              |
| :-----: | :-------------------------------------------------------------------------------------------------------------------- | :----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | Sends homed in the relay come back after the relay's restore, past Resend's 24 hours and with no dedup at APNs or FCM | Landed: each send queue homed in its app's database, the relay its one worker by lease; the intake bound and its restore row leave; [new-6], [new-9] to [new-11], and `work-model.md` [new-15] amended |
|  [02]   | A user's token from `web` holds no `api` audience, and a client with no token type issues opaque tokens               | Landed: `SCOPES` naming each target's audience, JWT tokens for every client and machine user, [new-2]; the code flow's scope is open row [10]                                                          |
|  [03]   | Svix's resend checks no endpoint filter, and a 2xx already proves the enqueue                                         | Landed: read-back only after a 5xx or a timeout, resend only to matching endpoints, `application` making `<to>`, [new-10]                                                                              |
|  [04]   | "No app holds a Svix credential" beside a record handing its token                                                    | Landed: an app stating `webhooks()` holds `URL` and `TOKEN`, section 02.1                                                                                                                              |
|  [05]   | `complete(ctx.id, ctx.attempt)` is the stale form `work-model.md` [new-5] replaced                                    | Landed: `ctx.delivery`                                                                                                                                                                                 |
|  [06]   | A key merged per `to` is a second key rule                                                                            | Landed: the key merges per queue, the send's id keeping tenants apart                                                                                                                                  |
|  [07]   | One APNs key reaches no sandbox token under Apple's newer keys                                                        | Landed: a key per environment its restriction names, a token of a keyless environment refused, [new-11]                                                                                                |
|  [08]   | Laptops sharing one sandbox under `local` take each other's events                                                    | Landed: a sandbox per person's `local`, sharing past five stated, [new-8]; anonymous sandboxes are open row [11]                                                                                       |
|  [09]   | A bare `mail()` in production captures the directory's verification and reset mail                                    | Returned to the owner as open row [12] with each option's cost, since it is a choice of what a bare definition does                                                                                    |
|  [10]   | `ListEvents` awaits open pushes and caps at `now()`                                                                   | Landed: open row [03] narrowed, [new-5]'s reason extended                                                                                                                                              |
|  [11]   | `shape-whole.md:241` and `:304` and `work-model.md` [new-15] stand stale                                              | Landed: section 07.1 rows [13], [14]                                                                                                                                                                   |
|  [12]   | Received attachments inline in every job row                                                                          | Landed: to 1 MiB inline, larger in a bucket of the relay's own under a seven-day link, [new-7]                                                                                                         |

The reader also found Keycloak listed as a member with no joins, and it is now measured and not designed. What stood: Zitadel over Keycloak, the directory's member kept and its store moved, mail by HTTPS submission, one owner per vendor account and mode, a host per mTLS sender, one VAPID pair per request, and the inbound recovery rows.

## [10]-[UNVERIFIED]

- Unverified: the relay's memory and transfer rate, since no build exists; slice [I2]'s live case settles them
- Unverified: Zitadel, Svix, and Keycloak past first migrations and idle on PostgreSQL 19, which neither documents; slices [I7] and [I8] run their live cases on 19
- Unverified: whether Zitadel's queue mode of notifications, three attempts within five minutes, replaces its legacy mode's ten in a later release; `cmd/defaults.yaml` of each release settles it
- Unverified: Hookdeck's hosted Outpost against Outpost's open API, which would weigh a tenant portal against Svix's one API across forms; Hookdeck's API reference settles it
- Unverified: Svix Cloud's `eventId` window, which Svix's comment states as one day for the hosted service (`message.rs:335-336`); open row [09] of 05.3 settles it
