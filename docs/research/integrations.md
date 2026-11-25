# [INTEGRATIONS]

Facts behind the integrations every new company wires by hand today, which `BRIEF.md` decisions [71] and [72] bring inside the product: a user identity provider, mail, webhooks arriving and leaving, push, payment events, and SMS, with secrets and machine identity under them. Specs and code were read at `HEAD` `18801d2` through `git show` on 2026-11-24. Releases, licenses, APIs, and prices were read that day from GitHub's release API, registries, source at the tag named, and vendor documents, by this file's author and four research agents whose notes sit under `<scratchpad>/agents/integrations/` as `notes-identity.md`, `notes-mail.md`, `notes-webhooks.md`, and `notes-secrets-vendors.md`, each fact there citing its address or `path:line` at a tag; a second reader's faults and runs sit beside them as `round-two.md` and `r2/`. Trials ran that day on this Mac's Docker (Colima, 4 processors, 5.77 GiB) in containers named `zirbana-trial-integrations-*` on one network, against one `postgres:19` container (19.0-2.pgdg13+1, arm64), each removed after; memory is `docker stats` after 60 seconds idle past the member's first ready answer, with no limit set. Every vendor is designed on its full plan, and a free tier stands as a number in section 02's costs. Section 06 drafts rows for `DESIGN.md` section 16 as `[new-N]`, and this file decides nothing.

Citations take these forms:
- `SHAPE:line`, `DESIGN:line`, `BRIEF:line`, `ARCH:line` cite the governing files at `HEAD`
- `[I]`, `[M]`, `[W]`, `[V]` cite the identity, mail, webhooks, and secrets-and-vendors notes by their section, as `[M 1.3]`, and `[2R n]` cites fault `n` of `round-two.md`
- `[R]` cites a trial of section 04.5 by its row

## [01]-[PURPOSE]

A company built from nothing signs its users in, sends and receives mail on its own domain, takes events from the vendors it pays (Stripe, GitHub, a mail vendor), sends events to its own customers, and pushes to phones and browsers, and every one of those today is a vendor console, a key copied into each app, DNS records typed by hand, and verification, retry, and dedup code in each app: `research/coverage.md` section 02 counts an identity provider in ten of ten first years, mail in nine, outbound webhooks in seven, payment events in seven, inbound webhooks in six, and push or SMS in four. Here each is one request under an app's `needs` or one row of an environment, and the engine holds every join between the two sides: the identity provider and each app that trusts it, a mail domain and its records in the zone, a vendor's endpoint and the queue it fills, a customer's endpoint and its signing secret, and each key behind them.

## [02]-[DEFINITION]

### [02.1]-[NO_MONEY]

Three people, one Hetzner machine, free tiers. What the topic adds to `SHAPE.md` section 03 is the requests `identity`, `mail`, `webhooks`, `push`, and a vendor's `events`, the instance values of `identity`, and the `resend` form:

```typescript
// backend.ts
import { backend, environment, identity, instance, machine } from 'zirbana';
import { backblaze } from 'zirbana/backblaze';
import { cloudflare } from 'zirbana/cloudflare';
import { doppler } from 'zirbana/doppler';
import { github } from 'zirbana/github';
import { hetzner } from 'zirbana/hetzner';
import { resend } from 'zirbana/resend';
import { shop } from './apps/shop/app.ts';

const web = machine('web', hetzner.server({ size: '<plan>' }));
const zone = cloudflare.zone('<domain>');
const users = instance(identity, 'users', { logins: ['passkey', 'password', 'google', 'apple'], subdomain: 'auth' });

export default backend('<name>', {
    account: { repository: github.repository(), zones: [zone], secrets: doppler.project('<name>'), store: backblaze.b2('<bucket>') },
    apps: [shop],
    environments: [environment('production', { machines: [web], forms: [resend.mail()], instances: [users] })],
});
```

```typescript
// apps/shop/app.ts
import { app, identity, mail, node, postgres, push, webhooks } from 'zirbana';
import { stripe } from 'zirbana/stripe';

export const shop = app('shop', node('./apps/shop'), {
    needs: {
        db: postgres(),
        auth: identity({ callback: '/auth/callback', events: ['user.created', 'user.removed'] }),
        mail: mail({ from: 'orders', receive: true }),
        payments: stripe.events(['checkout.session.completed', 'invoice.paid']),
        hooks: webhooks({ events: ['order.paid', 'order.shipped'] }),
        push: push({ web: true, apple: { bundle: '<bundle id>' } }),
    },
    processes: { web: { entry: 'dist/server.js', port: 3000 }, work: { entry: 'dist/work.js' } },
});
```

App code reads each as it reads a database, through the file the engine writes, and hands each value to its own framework or client:

```typescript
// apps/shop/src/work.ts
import { queue, run, send, worker } from '@zirbana/worker';
import Stripe from 'stripe';
import { resources } from './zirbana/resources.ts';

const r = resources();
const stripe = new Stripe(r.payments.apiKey);
const paid = worker('paid', { source: queue<Stripe.ThinEvent>(r.payments), handle: async (thin) => {
    const event = await stripe.v2.core.events.retrieve(thin.id);
    await markPaid(event);
    await send(r.hooks, { type: 'order.paid', data: { order: orderOf(event) } }, { to: tenantOf(event), key: thin.id });
} });
await run(paid);
```

- `r.auth` holds `issuer`, `discoveryUrl`, `jwksUrl`, `clientId`, `clientSecret`, `callback`, and `audience`, which `openid-client` 6.9.1's `discovery(issuer, clientId, clientSecret)`, ASP.NET Core 11's `Authority` and `CallbackPath`, and Authlib 1.9.10's `server_metadata_url` take, the app building each redirect from its request's host [I 8]
- `r.auth` is also a queue of the directory's events the request names, and an app that names another app's process under `needs` reads that app's `audience` beside its host and port
- `r.mail` holds `url` (`smtp://` with user and password on port 587), `host`, `port`, `user`, `password`, and `from`, which nodemailer, `smtplib`, and MailKit take as they are, and with `receive` it is also a queue of received messages
- `r.payments` is a queue of Stripe's thin events, with `apiKey` of the Stripe credential the secret store holds, so the app pastes no second Stripe key and fetches each object with its own SDK at its own API version
- `r.hooks` is a link `send` writes to inside the sender's own transaction, and holds `url` and `token` of the webhook server, which Svix's SDK of each language takes to add a customer's endpoint and read its attempts
- `r.push` holds `vapidPublicKey`, which a browser's `pushManager.subscribe` takes, and is a link `send` writes to with a device's subscription or token

What it costs that company, by a run here where a run could show it:

| [INDEX] | [THING]           | [DOLLARS]                                              | [MEMORY_ON_THE_MACHINE]                                                                                            | [SIGN_UPS_AND_PASTES]                                                               |
| :-----: | :---------------- | :----------------------------------------------------- | :----------------------------------------------------------------------------------------------------------------- | :---------------------------------------------------------------------------------- |
|  [01]   | Identity, Zitadel | 0                                                      | 150 MiB in two containers [R 01], PostgreSQL 32 MiB [R 06]                                                         | Google: one OAuth client, 2 values, and the callback `plan` prints; Apple: 4 values |
|  [02]   | Mail, Resend      | 0 to 3,000 a month and 100 a day, 3 domains, 3 inboxes | None on the machine                                                                                                | Resend account, one full-access key pasted                                          |
|  [03]   | Payment events    | 0 beyond Stripe's fees                                 | Share of the relay, row [05]                                                                                       | Stripe account, its secret key pasted; a sandbox key for each other environment     |
|  [04]   | Outbound webhooks | 0                                                      | Svix 14.0 MiB, its Valkey 9.5 MiB [R 04]                                                                           | None                                                                                |
|  [05]   | Relay             | 0                                                      | Unmeasured: no build exists; Svix's Rust server idled at 14.0 MiB; PostgreSQL 32 MiB beside Svix's database [R 06] | None                                                                                |
|  [06]   | Push              | 0 for Web Push, Apple's $99 a year for iOS             | Share of the relay                                                                                                 | Apple: one `.p8` key per key environment, its key id, and team id                   |
|  [07]   | Secrets, Doppler  | 0 for 3 users, 10 projects, 50 service tokens          | None                                                                                                               | Doppler account and one token pasted; CI stores no key                              |
|  [08]   | Local development | 0                                                      | Mailpit 12.3 MiB [R 03], Zitadel 150 MiB                                                                           | None                                                                                |

On the machine the topic adds about 270 MiB at idle: Zitadel's two containers, Svix with its Valkey, two PostgreSQL instances of their own, and the relay, whose figure no build yet gives.

### [02.2]-[GROWN]

Fifty people, a cluster of three machines, a second region on one directory, and vendors' hosted forms for identity and outbound webhooks. The app file stays byte for byte; the root changes in environment rows:

```typescript
// backend.ts, the environments alone
const production = environment('production', { machines: [one, two, three], scheduling: 'cluster', servers: [one],
                                                forms: [resend.mail(), zitadel.cloud(), svix.cloud()], instances: [users] });
const eu = environment('eu', { machines: [four, five, six], scheduling: 'cluster', servers: [four],
                               forms: [resend.mail({ region: 'eu-west-1' }), svix.cloud()],
                               instances: [instance(identity, 'users', { of: production })] });
```

Difference, line by line:
- `forms` gains `zitadel.cloud()` and `svix.cloud()`, the same member's and the same API's hosted forms, so every user id, passkey, client, endpoint, and secret is the one an app already holds once the stated move of their stores is carried out
- `machines`, `scheduling`, and `servers` change as `SHAPE.md` section 03.5 draws, and the relay follows `scheduling` as section 03 row [13] states
- `eu` reaches the production directory by `of`, so one sign-in serves both regions as Linear's global auth does (`research/coverage.md` 01.2), and leaving `of` out gives `eu` a directory of its own
- `eu` sends from its own subdomain at Resend's EU region, where Resend keeps account data in the United States whatever the region, so residency of mail logs is unavailable at Resend [2R 31]
- `eu` holds its own Stripe account under its environment's credential, since one live account's events reach every endpoint of that account [2R 27]

What the grown company pays for this topic, by vendors' pages of 2026-11-24:

| [INDEX] | [THING]          | [MONTHLY]                                                   |
| :-----: | :--------------- | :---------------------------------------------------------- |
|  [01]   | Doppler Team     | $21 a user, about $1,050 for fifty                          |
|  [02]   | Svix Cloud Basic | $20, the first plan holding white-label `webhook-*` headers |
|  [03]   | Resend Pro       | $20 for 50,000 messages, $0.90 per 1,000 past it            |
|  [04]   | Zitadel Cloud    | Unread: its calculator renders in a browser                 |
|  [05]   | Machines         | Outside this topic                                          |

## [03]-[JOINS]

Each place two services must agree, what states it, and what the engine makes from it:

| [INDEX] | [JOIN]                       | [STATED_BY]                                 | [ENGINE_MAKES]                                                                                                                                 |
| :-----: | :--------------------------- | :------------------------------------------ | :--------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | Identity provider and app    | `identity()` under `needs`                  | One Zitadel project and client per app, by its v2 API, read back by name; its values in the app's variables                                    |
|  [02]   | Client and routes            | Each route reaching the app, and `callback` | Redirect list `https://<host><callback>` of each route, updated as routes change, `http://localhost:<port>` under `local`                      |
|  [03]   | Client and its kind          | The app's base and its routes               | Confidential client for a routed app of a base, public PKCE client for `files`, native redirects as stated, no client for an app with no route |
|  [04]   | App and another app's tokens | A process reference under `needs`           | That app's `AUDIENCE`, and the scope `urn:zitadel:iam:org:project:id:<id>:aud` its client may ask                                              |
|  [05]   | Directory and its address    | Account's zone                              | Route `auth.<environment>.<zone>` or the instance's `subdomain`, its certificate and record, the issuer of that host                           |
|  [06]   | Directory and its store      | Instance values                             | A PostgreSQL instance of its own, database `identity`, role with `CONNECT, CREATE`                                                             |
|  [07]   | Directory and mail           | Environment's mail form                     | Zitadel's SMTP settings from a `noreply` identity of row [09], so sign-up and reset mail send                                                  |
|  [08]   | Directory and social logins  | `logins` of the instance                    | Each login's provider in Zitadel from its credential in the secret store; the callback each vendor's console takes, printed by `plan`          |
|  [09]   | Mail domain and zone         | `mail()` and the account's zone             | Sending subdomain at the vendor, its DKIM and bounce records, `_dmarc` of that subdomain, polled verification; the apex untouched              |
|  [10]   | Mail and app                 | `from` of `mail()`                          | A key scoped to sending from that domain, made by the vendor's API, handed as SMTP values                                                      |
|  [11]   | Received mail and queue      | `receive` of `mail()`                       | MX of the sending subdomain to the vendor's receiving, its `email.received` event to the relay, the body fetched, the app's queue              |
|  [12]   | Directory events and queue   | `events` of `identity()`                    | A Zitadel Actions v2 target at the relay, each event forwarded into the app's queue                                                            |
|  [13]   | Vendor event and queue       | `<vendor>.events([...])` under `needs`      | One endpoint per vendor account and mode at `hooks.<environment>.<zone>`, its secret kept, the relay's check, each app's queue                 |
|  [14]   | Customer endpoint and signer | `webhooks()` under `needs`                  | The app's send forwarded to the relay, then to Svix with `key` as `eventId` and idempotency key, an application per `to`                       |
|  [15]   | Push and its senders         | `push()`                                    | A VAPID key pair fixed for the environment's life, APNs and FCM credentials from the secret store, the relay's delivery                        |
|  [16]   | CI and secret store          | `account.secrets` and `account.repository`  | A Doppler service account identity and a Tailscale federated identity trusting GitHub's issuer, so CI stores no key                            |
|  [17]   | Relay and each app           | Every row [11] to [15]                      | A database of the relay's own; events reach each app's queue, and sends leave each app, through `research/queue-model.md` [new-4]              |

- Rows [01] and [02] replace a console's application page, rows [09] and [10] a mail vendor's domain page and the records typed from it, row [13] a vendor's webhook page and each app's verification code, and row [14] each app's own retry loop
- Every row holds under both values of `scheduling`; rows [05] and [13] are routes, which `SHAPE.md` 03.5 holds under both, and the relay is a daemon under `'machine'` and a workload under `'cluster'`
- Derived hosts carry the environment's name, so a second environment on one zone renames nothing, and a declared route on a derived host is refused by name [2R 38]

## [04]-[MEMBERS]

### [04.1]-[IDENTITY]

Each self-hosted member at its newest release, with what a run here measured [I 1-6] [R 01] [R 02]:

| [INDEX] | [MEMBER]    | [RELEASE]                                  | [LICENSE]                 | [STORE]                   | [IDLE_HERE]                               | [ORGS_SSO_SCIM]                                    | [PROVIDER]                       |
| :-----: | :---------- | :----------------------------------------- | :------------------------ | :------------------------ | :---------------------------------------- | :------------------------------------------------- | :------------------------------- |
|  [01]   | Zitadel     | v4.20.5, 2026-11-18                        | AGPL-3.0                  | PostgreSQL alone          | 150 MiB in two containers                 | Orgs, SAML and OIDC per org, SCIM 2.0 in           | `zitadel/zitadel` 3.8.8          |
|  [02]   | Keycloak    | 26.8.2, 2026-11-05                         | Apache-2.0                | PostgreSQL and four more  | 570.2 MiB                                 | Organizations, brokering, SCIM 2.0 in              | `keycloak/keycloak` 5.11.0       |
|  [03]   | authentik   | 2026.11.0-rc2 of 2026-11-24; 2026.8.6 run  | MIT outside `enterprise/` | PostgreSQL alone          | 767.5 MiB: server 455.8, worker 311.7     | Brands, no customer orgs                           | `goauthentik/authentik` 2026.8.2 |
|  [04]   | Logto       | v1.46.0, 2026-11-05                        | MPL-2.0                   | PostgreSQL, role creation | 424.1 MiB                                 | Orgs, 3 SAML apps, no SCIM                         | Community alone                  |
|  [05]   | Casdoor     | v4.30.0, 2026-11-21                        | Apache-2.0                | PostgreSQL and others     | Not run                                   | Orgs, SAML, SCIM 2.0, WebAuthn by its README       | `casdoor/casdoor` v1.2.0         |
|  [06]   | SuperTokens | v12.5.0, 2026-11-06                        | Apache-2.0 outside `ee/`  | PostgreSQL alone          | 203.2 MiB, no login UI                    | Multitenancy and SSO paid                          | None                             |
|  [07]   | Ory Hydra   | v26.2.0, 2026-03-20                        | Apache-2.0                | PostgreSQL                | 14.4 MiB, no login UI                     | Organizations, SAML, SCIM paid; Polis bridges SAML | Ory Network alone                |
|  [08]   | Rauthy      | v0.37.2, 2026-10-19                        | Apache-2.0                | Embedded Hiqlite          | 39.6 MiB                                  | No SAML, no orgs                                   | Community alone                  |
|  [09]   | Pocket ID   | v2.19.3, 2026-11-15                        | BSD-2-Clause              | SQLite or PostgreSQL      | 69.5 MiB                                  | Passkeys alone                                     | `pocket-id/pocketid` 2.5.0       |
|  [10]   | Kanidm      | v1.12.1, 2026-11-13                        | MPL-2.0                   | Embedded SQLite alone     | Not run: TLS files and a recovery command | No SAML, no upstream login                         | Community alone                  |
|  [11]   | Better Auth | v1.8.0-beta.11 of 2026-11-20; v1.7.28 read | MIT                       | The app's own database    | In the app's own process                  | SSO and SCIM plugins                               | None                             |

- Zitadel and Keycloak each hold orgs, SAML and OIDC per tenant, inbound SCIM 2.0, and passkeys; Zitadel holds them at 150 MiB against Keycloak's 570 MiB and has an Apple login Keycloak lacks [2R 4]
- Zitadel, Keycloak, authentik, and Svix each ran their first migrations on PostgreSQL 19.0, where each states 14 to 18 or nothing [I 1] [R 01] [R 02] [R 04]
- Zitadel's v2 `ProjectService/CreateProject` and `ApplicationService/CreateApplication` returned a client id and secret, so a client needs no v1 call [2R 2]
- Zitadel lists every client of one project in `aud`, so one project per app keeps one app's token from passing at another [2R 1]
- Kratos and Hydra are headless, SuperTokens needs its SDK in each backend, and Better Auth ships no login screens, so each puts sign-in code in an app [I 2] [2R 11]
- authentik gives a client its own issuer by default and holds a global mode, and Kanidm gives one per client always [I 4] [2R 12]
- Rauthy's 39.6 MiB ran 12.5 percent of a processor at idle in its `LOCAL_TEST` form [R 02]

Hosted forms, each a standard OIDC issuer an app trusts by issuer and JWKS [I 7]:

| [INDEX] | [VENDOR]       | [FREE_TIER]                                  | [FIRST_PAID_STEP]                          | [MOVE_FROM_ZITADEL]                                                |
| :-----: | :------------- | :------------------------------------------- | :----------------------------------------- | :----------------------------------------------------------------- |
|  [01]   | Zitadel Cloud  | 100 daily active users, 3 identity providers | Unread                                     | Same member, API, and provider: ids, passkeys, and clients kept    |
|  [02]   | WorkOS AuthKit | 1M MAU                                       | SSO $125 per connection, custom domain $99 | New user ids, passkeys lost, each tenant's SSO set up again [2R 6] |
|  [03]   | Auth0          | 25,000 MAU, 1 enterprise connection          | From $35 a month                           | New user ids, an issuer of its own                                 |
|  [04]   | Clerk          | 50,000 retained users per app                | Pro $25 a month                            | New user ids, development instance capped at 100 users             |
|  [05]   | Stytch B2B     | 10,000 MAU, 5 SSO or SCIM connections        | $125 per added connection                  | Standard issuer only with a custom domain                          |
|  [06]   | Supabase Auth  | 50,000 MAU, no SAML                          | Pro $25 a month                            | Its provider holds no client resource                              |

### [04.2]-[MAIL]

Hosted senders [M 1]:

| [INDEX] | [VENDOR]                 | [FREE_TIER]                         | [DOMAIN_BY_API]                        | [SCOPED_KEY]                      | [SMTP_PORTS]             | [EVENT_SIGNING]              | [PROVIDER]                     |
| :-----: | :----------------------- | :---------------------------------- | :------------------------------------- | :-------------------------------- | :----------------------- | :--------------------------- | :----------------------------- |
|  [01]   | Resend                   | 3,000 a month, 100 a day, 3 domains | `POST /domains` returns records        | `sending_access` with `domain_id` | 25, 587, 2587, 465, 2465 | Svix, Standard Webhooks      | None official                  |
|  [02]   | Amazon SES v2            | None: $200 of new-account credits   | `aws_sesv2_email_identity` DKIM tokens | IAM key, `ses_smtp_password_v4`   | 25, 587, 2587, 465, 2465 | SNS signature                | `hashicorp/aws` 6.74.0         |
|  [03]   | Postmark                 | 100 a month                         | `POST /domains`                        | Server token per server           | 25, 2525, 587            | None: Basic Auth and IP list | Community alone                |
|  [04]   | Mailgun                  | 100 a day, 1 domain, 1 key          | `POST /v4/domains`                     | `POST /v1/keys` per domain        | 25, 587, 2525, 465       | HMAC of timestamp and token  | Community alone                |
|  [05]   | Cloudflare Email Sending | Verified recipients alone, beta     | `cloudflare_email_sending_subdomain`   | Account token, no domain scope    | 465 alone                | Events to a Cloudflare Queue | `cloudflare/cloudflare` 5.29.0 |

- Cloudflare's sending reaches any recipient only on Workers Paid, $5 a month with 3,000 included, and its one SMTP port, 465, is one Hetzner Cloud blocks [M 1.1] [M 4]
- Every vendor's bounce domain sits on a subdomain (`send.`, `pm-bounces.`, `cf-bounce.`, a custom MAIL FROM), so no vendor's SPF record merges with the apex's, Mailgun's default aside [M 2.2]
- RFC 9989 of May 2026 replaces RFC 7489: `pct`, `rf`, and `ri` are gone, `np`, `psd`, and `t` added, a tree walk of at most eight queries replaces the public suffix list, a general-purpose mail domain SHOULD NOT publish `p=reject`, and a transactional-only domain is the case it fits [M 2.1]
- Resend recommends sending from subdomains in place of the root domain (`resend.com/docs/dashboard/domains/introduction.md:31`), and keeps every account's data in the United States whatever its sending region [2R 30] [2R 31]
- Resend's receiving takes an MX record of the domain and posts `email.received` with metadata alone, the body read through its API [M 5]

Self-hosted members [M 3] [R 03]:

| [INDEX] | [MEMBER] | [RELEASE]           | [LICENSE]               | [IMAGE]                                | [IDLE_HERE]                           | [ROLE]                                                                           |
| :-----: | :------- | :------------------ | :---------------------- | :------------------------------------- | :------------------------------------ | :------------------------------------------------------------------------------- |
|  [01]   | Mailpit  | v1.34.0, 2026-11-17 | MIT                     | `ghcr.io/axllent/mailpit:v1.34.0`      | 12.3 MiB                              | Catcher of `local` and tests: SMTP 1025, `GET /api/v1/search`, a receive webhook |
|  [02]   | Stalwart | v1.2.0, 2026-11-23  | AGPL-3.0 and enterprise | `ghcr.io/stalwartlabs/stalwart:v1.2.0` | 17.8 MiB in bootstrap mode, no domain | Sending and receiving where port 25 opens; JMAP management, `dnsZoneFile`        |
|  [03]   | Postal   | 3.5.0, 2026-11-20   | MIT                     | `ghcr.io/postalserver/postal:3.5.0`    | Not run                               | Needs MariaDB, and its API manages no domain                                     |
|  [04]   | maddy    | v0.9.8, 2026-11-19  | GPL-3.0                 | `ghcr.io/foxcpp/maddy:0.9.8`           | Not run                               | One binary of SMTP and IMAP                                                      |

Outbound port 25 from each vendor's own page [M 4]:

| [INDEX] | [VENDOR]           | [PORT_25_FOR_A_NEW_ACCOUNT]                        | [UNBLOCK]                                              |
| :-----: | :----------------- | :------------------------------------------------- | :----------------------------------------------------- |
|  [01]   | Hetzner Cloud      | Blocked, 465 too                                   | A limit request after a month and a first paid invoice |
|  [02]   | Hetzner dedicated  | Blocked for the first month                        | Self-service after it                                  |
|  [03]   | DigitalOcean       | Blocked, 465 and 587 too                           | None                                                   |
|  [04]   | Vultr              | Blocked                                            | A ticket, case by case                                 |
|  [05]   | Linode             | Blocked for some accounts, 465 and 587 too         | A ticket                                               |
|  [06]   | OVHcloud           | Blocked on Public Cloud, open on VPS and dedicated | A ticket, never on Local Zones                         |
|  [07]   | Scaleway           | Blocked, 465 and 587 too                           | A security group setting after identity checks         |
|  [08]   | AWS EC2, Lightsail | Blocked                                            | A form per region                                      |
|  [09]   | Google Cloud       | Blocked                                            | Removed once a project is judged low risk              |
|  [10]   | Azure              | Blocked outside EA and MCA-E                       | None for most subscriptions                            |
|  [11]   | Oracle Cloud       | Blocked                                            | A limits request                                       |
|  [12]   | Fly.io             | Open                                               | Not needed, but no reverse DNS of a customer's own     |

### [04.3]-[WEBHOOKS]

Outbound members [W 4] [R 04]:

| [INDEX] | [MEMBER]         | [RELEASE]                     | [LICENSE]   | [NEEDS]                                         | [IDLE_HERE]                           | [PORTAL]               | [SIGNING]                                 |
| :-----: | :--------------- | :---------------------------- | :---------- | :---------------------------------------------- | :------------------------------------ | :--------------------- | :---------------------------------------- |
|  [01]   | Svix server      | `server-v1.105.0`, 2026-11-11 | MIT         | PostgreSQL, and Redis for queue and idempotency | 23.5 MiB with Valkey                  | Enterprise image alone | Standard Webhooks by `whitelabel_headers` |
|  [02]   | Hookdeck Outpost | v1.11.1, 2026-11-24           | Apache-2.0  | Redis, PostgreSQL or ClickHouse, and a broker   | 30.0 MiB with Valkey and NATS         | Built in               | Standard Webhooks in `standard` mode      |
|  [03]   | Convoy           | v26.10.0, 2026-11-19          | Elastic 2.0 | PostgreSQL and Redis                            | Not run: license fails the entry rule | Built in               | Own header                                |
|  [04]   | Hook0            | v2.0.8                        | SSPL-1.0    | PostgreSQL                                      | Not run: license fails the entry rule | Built in               | Unread                                    |

- `DESIGN.md` 06.2 admits a member with "an open license", which Elastic 2.0 and SSPL are not
- Svix's in-memory queue loses pending deliveries on a restart, and its in-memory cache lost an idempotency key across one, so a resent key made a second message; a repeated `eventId` answered 409 after a restart, checked in PostgreSQL for one day (`src/v1/endpoints/message.rs:335` at `server-v1.105.0`) [W 4] [2R 16] [2R 17]
- Svix's server refuses delivery to a private address unless `whitelist_subnets` names it (`config.default.toml:126-129`), accepts `http://` endpoints unless `endpoint_https_only` is on (`:103`), retries on `[5,300,1800,7200,18000,36000,36000]` seconds, about 27.6 hours (`:63`), and keeps message rows until `svix-server prune` runs (`:118-121`) [R 04] [2R 19] [2R 15]
- Svix's server sends no Standard Webhooks endpoint challenge, which only Svix Cloud's SDK models name [2R 18]
- Svix Cloud's free plan sends `svix-*` headers, and white-label `webhook-*` headers start at Basic, $20 a month [2R 20]
- Outpost's open source holds a tenant portal, where Svix's portal is an enterprise image or Svix Cloud's; Hookdeck's hosted Outpost was not read against Outpost's API [2R 21]

Standard Webhooks v1.3.0 of 2026-11-17, the form an outbound endpoint receives [W 1]:
- Headers `webhook-id`, `webhook-timestamp`, `webhook-signature`, the signature `v1,<base64>` of HMAC-SHA256 over `id.timestamp.body` under a `whsec_` key of 24 to 64 bytes, signatures space-separated for rotation
- Endpoint verification: a `POST` with `webhook-challenge` answered by `webhook-challenge-response: v1,<sig>` under a key derived as HMAC of `wev-v1`
- A 410 disables an endpoint, 429, 502, and 504 slow it, `retry-after` is honored, and redirects are failures
- Retries back off over days, the example schedule 0, 5 s, 5 min, 30 min, 2 h, 5 h, 10 h, 14 h, 20 h, 24 h, about 75 hours
- `standardwebhooks` 1.3.0 on crates.io, npm, PyPI, and NuGet signs, verifies, and answers challenges, with no `v1a` ed25519

Inbound schemes reduce to five shapes, each a vendor module's data [W 2]:

| [INDEX] | [SHAPE]                     | [VENDORS]                                                          | [ENDPOINT_BY_API]                                 | [SECRET_PICKED_BY]       |
| :-----: | :-------------------------- | :----------------------------------------------------------------- | :------------------------------------------------ | :----------------------- |
|  [01]   | `id.timestamp.body`, base64 | Standard Webhooks, Svix, Polar, Resend, Clerk                      | Polar, Resend; Clerk unverified                   | Vendor                   |
|  [02]   | `timestamp<sep>body`, hex   | Stripe `.`, Paddle `:`, Slack `v0:ts:`, WorkOS `.` in milliseconds | Stripe, Paddle, WorkOS; Slack by a console token  | Vendor                   |
|  [03]   | Body alone                  | GitHub hex, Lemon Squeezy hex, Shopify base64                      | GitHub, Lemon Squeezy; Shopify's key is its app's | Caller; Shopify's vendor |
|  [04]   | URL and sorted parameters   | Twilio, HMAC-SHA1 or SHA-256 by SharedKeys                         | Twilio                                            | Vendor                   |
|  [05]   | Asymmetric or a JWT         | Telnyx ed25519, Vonage HS256 JWT, SW `v1a`                         | Unread                                            | Vendor key pair          |

- Every vendor read delivers at least once and none promises order: Stripe retries 3 days, Paddle 60 times over 2 days, Shopify deletes an API subscription after 8 failures, and GitHub never retries, redelivering only on `POST /repos/{owner}/{repo}/hooks/{hook_id}/deliveries/{delivery_id}/attempts` within 3 days [2R 24]
- Stripe can send two Event objects for one change, telling them apart by `data.object` and `type` (`docs.stripe.com/webhooks.md:611`), and recommends thin events for a new integration (`:39`, `:168`) [2R 25] [2R 26]
- `stripe/stripe` 0.3.1 of 2026-11-13, generated from Stripe's OpenAPI, holds `stripe_v2_core_event_destination` with `event_payload` and `events_from`, whose signing secret is includable on creation alone and sits in state; an account holds at most 16 event destinations (`webhooks.md:15`) [V B2] [2R 26] [2R 27] [2R 40]
- Traefik v3.8.0 holds no open webhook verifier: its `hmac` middleware is Traefik Hub's and signs another scheme, and catalog plugins verify GitHub or Svix alone, unmaintained [W 7]

### [04.4]-[PUSH_SMS_PAYMENTS]

Which of these is a category, and which a case of section 03 rows [13] to [15] [W 5] [W 6]:

| [INDEX] | [THING]                              | [CONSOLE_STEP]                                                   | [SENT_BY]                                                   | [STANDING]                                                        |
| :-----: | :----------------------------------- | :--------------------------------------------------------------- | :---------------------------------------------------------- | :---------------------------------------------------------------- |
|  [01]   | Web Push                             | None: RFC 8292 VAPID keys are made by the engine                 | HTTP to the browser's push service, RFC 8291                | Case of row [15]                                                  |
|  [02]   | APNs                                 | A `.p8` key per key environment from developer.apple.com, no API | HTTP/2 to `api.push.apple.com` with the bundle id as topic  | Case of row [15], key pasted                                      |
|  [03]   | FCM HTTP v1                          | A service account key, or federation unverified                  | One `POST` naming the project, a `firebase.messaging` token | Case of row [15], key pasted                                      |
|  [04]   | Stripe, Paddle, Polar, Lemon Squeezy | None: endpoints by API, Stripe's by OpenTofu                     | The vendor, to the relay                                    | Case of row [13], a vendor module each                            |
|  [05]   | Twilio SMS                           | US A2P 10DLC brand and campaign vetted by carriers               | The app through Twilio's SDK; status callbacks to the relay | Vendor module, callbacks a case of row [13]                       |
|  [06]   | Gorush, Expo push, ntfy, Novu        | Each needs the same APNs and FCM keys; Novu MongoDB 8 and Redis  | Their own servers and queues                                | Outside: a second queue and process, and Gorush sends no Web Push |

- Mail and identity hold a standard interface (SMTP, OIDC), self-hosted members, and hosted forms, so each is a category, and outbound webhooks hold Svix's API across its two forms; push, payments, and SMS hold none, so each is a vendor module over the relay
- RFC 8292 has a push service reject a message whose VAPID key differs from its subscription's (section 4.2), so a new key pair orphans every subscription [2R 35]
- `apns-h2` 0.11.0 is the maintained APNs client, `web-push-native` 0.5.0 holds RFC 8291 and 8292 without a transport, and FCM is one `POST` beside a token from `gcp_auth` 0.13.0, where the `fcm` crate is dead [W 5]

### [04.5]-[TRIALS]

| [INDEX] | [TRIAL]                                    | [RESULT]                                                                                                                                                                                                                                                                                                   |
| :-----: | :----------------------------------------- | :--------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | Zitadel v4.20.5 on PostgreSQL 19.0         | `start-from-init` migrated and served discovery in 18 s; API 76.3 MiB and login UI 73.6 MiB after 60 s idle; a second run read the API at 129.6 MiB                                                                                                                                                        |
|  [02]   | Every other identity member, one at a time | Keycloak ready in 75 s at 570.2 MiB (`runs-keycloak.txt`); authentik in 108 s at 455.8 and 311.7 MiB; Logto 424.1; Hydra 14.4; Rauthy 39.6; SuperTokens 203.2; Pocket ID 69.5 once `APP_URL` named `localhost`, since its passkey party id refused a host with no dot                                      |
|  [03]   | Mailpit catches a sent message             | A message sent over SMTP to port 1025 came back from `GET /api/v1/search?query=subject:"Order 42"` with subject, sender, and recipient                                                                                                                                                                     |
|  [04]   | Svix and Outpost on PostgreSQL 19          | Svix migrated beside Valkey 9.2.0, made an app, an endpoint, and a message, and refused delivery to a private address; Outpost migrated beside Valkey and NATS 2.15.3; across a Svix restart a repeated `eventId` answered 409 and a repeated idempotency key without a Valkey cache made a second message |
|  [05]   | An OIDC client per app from values alone   | Through Zitadel's API: registered redirect 302 to the login UI, unregistered 400, an added address 400 until the redirect list was updated and 302 after, the client found again by name, no registration endpoint in discovery; v2 services alone did the same                                            |
|  [06]   | One more PostgreSQL 19.0 instance          | A fresh `postgres:19` with default settings idled at 32.1 MiB                                                                                                                                                                                                                                              |
|  [07]   | A test user's token with no browser        | `POST /v2/users/human`, `/v2/sessions` with a password check, `/v2/oidc/auth_requests/<id>` under the login client's token, then the token endpoint returned a code and a token; the engine's own owner token was refused finishing it                                                                     |

## [05]-[QUESTIONS]

Each question the topic held, answered by a source or a run, or left open with what closes it:

| [INDEX] | [QUESTION]                                             | [ANSWER]                                                                                                                                                                                                                                                              | [BY]                                                |
| :-----: | :----------------------------------------------------- | :-------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :-------------------------------------------------- |
|  [01]   | Which identity member serves the company with no money | Zitadel, at 150 MiB against Keycloak's 570 MiB for the same tenant features, with Apple login and a hosted form of itself                                                                                                                                             | 04.1, [R 01], [R 02]                                |
|  [02]   | Is a directory per app or per environment              | One per environment, which a second environment reaches by `of`; every app is a client of it                                                                                                                                                                          | [I 7], [2R 7]                                       |
|  [03]   | Where do directory values sit                          | `instance(identity, '<name>', { logins, organizations, subdomain, of })`, since every app shares them and a form change keeps them                                                                                                                                    | `SHAPE:139`                                         |
|  [04]   | How is a client registered with no console             | A share procedure over Zitadel's v2 services, a project and a client per app, read back by name                                                                                                                                                                       | `DESIGN:254-262`, [R 05]                            |
|  [05]   | Where do redirect addresses come from                  | Each route reaching the app joined with `callback`, which an app states since frameworks fix different paths; the app builds the redirect from its host                                                                                                               | [I 3], [2R 9]                                       |
|  [06]   | What does an app trust a token by                      | `issuer` and `jwksUrl`, and `audience` its own project's id                                                                                                                                                                                                           | [I 8], [2R 1]                                       |
|  [07]   | Does identity share the app's PostgreSQL instance      | No: Zitadel's event store only appends and commits with no app, so it takes an instance of its own at 32 MiB                                                                                                                                                          | `research/queue-model.md` [new-8], [R 06]           |
|  [08]   | Which mail form serves a machine environment           | A hosted sender, since every cloud vendor read but Fly.io blocks port 25 for a new account; Stalwart where `members` names it on a machine with 25 open                                                                                                               | [M 4], [2R 34]                                      |
|  [09]   | Which sender serves the company with no money          | Resend: 3,000 a month free, a domain-scoped sending key by API, SMTP on 587, Svix-signed events, inbound mail                                                                                                                                                         | [M 1]                                               |
|  [10]   | Which domain does mail send from                       | A subdomain the engine owns, `mail.<environment>.<zone>` or the instance's `domain`, with `_dmarc` of `p=reject` there and the apex left as found                                                                                                                     | [M 2.1], [2R 30]                                    |
|  [11]   | How does a test assert a sent message                  | A `mail` fixture is Mailpit, and `messages(fixture, query)` of `zirbana/test` reads `GET /api/v1/search`                                                                                                                                                              | [R 03]                                              |
|  [12]   | How do users or endpoints move to a hosted form        | A stated move of stored data, whose shape `research/coverage.md` 05 found absent; Zitadel Cloud and Svix Cloud keep every id, so the move is a copy                                                                                                                   | Open: that shape                                    |
|  [13]   | Where does a webhook's check run                       | In the relay, the engine's own binary as `zirbana relay`, since Traefik holds no verifier and Svix verifies no inbound scheme                                                                                                                                         | [W 7]                                               |
|  [14]   | How is an event made to happen once                    | The relay commits it to its own database keyed by the vendor's event id, forwards it, and the handler completes in its own transaction; Stripe's rare twin Events of one change reach the handler, since a key of object and type drops a second change of one object | `research/queue-model.md` [new-4], [new-5], [2R 25] |
|  [15]   | Who creates a vendor's endpoint and secret             | The engine, one per vendor account and mode, by OpenTofu where an official provider holds it (Stripe, GitHub) and by the vendor's API elsewhere                                                                                                                       | [W 2], [2R 27]                                      |
|  [16]   | What does a test send for an inbound event             | `deliver(fixtures.payments, event)` of `zirbana/test` signs as the vendor does and posts to the fixture's relay                                                                                                                                                       | Section 07 S3                                       |
|  [17]   | Which outbound member serves the company with no money | Svix's server at 23.5 MiB with its own Valkey, fed through the relay so a send commits with the order; Svix Cloud shares its API                                                                                                                                      | [W 4], [R 04]                                       |
|  [18]   | Push, payments, SMS: category or case                  | Cases of rows [13] to [15] with vendor modules, so the categories gain identity, mail, and webhooks alone                                                                                                                                                             | 04.4                                                |
|  [19]   | Where does a key the engine made sit                   | In OpenTofu state where a provider made it and in the store's record of generated credentials elsewhere, both under the root key                                                                                                                                      | [V B2], `ARCH:132-138`                              |
|  [20]   | Can CI hold no key                                     | Yes: Doppler's service account identity and Tailscale's federated identity each trust GitHub Actions' token                                                                                                                                                           | [V A2], [V A6]                                      |
|  [21]   | Is SPIFFE needed                                       | No on a machine: processes reach parts with their own credentials, and machines name each other through the tailnet                                                                                                                                                   | [V A7]                                              |
|  [22]   | Can a vendor-returned secret stay out of state         | No: write-only attributes carry input and ephemeral resources only read, so OpenTofu 1.7's state encryption protects it                                                                                                                                               | [V B2]                                              |
|  [23]   | Resend's domain flow end to end                        | Open: one apply against a Resend account and a test zone                                                                                                                                                                                                              | A run with an account                               |
|  [24]   | Stripe's provider creates a thin event destination     | Open: one apply of `stripe_v2_core_event_destination` 0.3.1 with a sandbox key                                                                                                                                                                                        | A run with an account                               |
|  [25]   | A test user's token without a browser                  | Zitadel's session API under the login client's token                                                                                                                                                                                                                  | [R 07]                                              |
|  [26]   | FCM through federation off Google Cloud                | Open: one `messages:send` with `validate_only` under a federated token                                                                                                                                                                                                | A run with an account                               |
|  [27]   | Svix's server or Outpost                               | Svix, while Hookdeck's hosted Outpost is unread against Outpost's API: Svix's self-hosted and hosted forms are one API, so growth is one row                                                                                                                          | Open: that read                                     |

## [06]-[DRAFTED_ROWS]

Rows in the form of `DESIGN.md` section 16:

> | [new-1] | Identity is a category an app requests: `identity({ callback, native, events })` under `needs` is one Zitadel project and client of its environment's one directory, a confidential client with code and PKCE for a routed app of a base, a public PKCE client for `files`, a native client for the redirects `native` lists, and no client for an app with no route; its redirect list is each route reaching the app joined with `callback` (`/auth/callback` by default) and `http://localhost:<port><callback>` under `local`; Zitadel is the default member, Keycloak the other, and Zitadel Cloud the hosted form; replaces the identity half of decision [31] | Ten of ten companies need a provider in year one (`research/coverage.md` 02); Zitadel holds Keycloak's tenant features at 150 MiB against 570 on PostgreSQL 19, and its cloud keeps every id where WorkOS keeps none (section 04.1, trials [01], [02], [05], 2026-11-24) |

> | [new-2] | An identity request gives `ISSUER`, `DISCOVERY_URL`, `JWKS_URL`, `CLIENT_ID`, `CLIENT_SECRET`, `CALLBACK`, and `AUDIENCE`, its own project's id; an app naming another app's process under `needs` also receives that app's `AUDIENCE` under its key | Zitadel lists every client of one project in `aud`, and a redirect built from one host loses the state cookie of another (`round-two.md` 1, 9) |

> | [new-3] | A directory's values sit on `instance(identity, <name>, { logins, organizations, subdomain, of })`: `logins` from `passkey`, `password`, `google`, `github`, `apple`, `microsoft`, each reading its own credential's names from the secret store (Apple's four, Google's and GitHub's two, Microsoft's application made through Graph), with each vendor's callback printed by `plan`; its address is `auth.<environment>.<zone>` or `subdomain` under the account's zone; its store is a PostgreSQL instance of its own; its mail is a `noreply` identity of the environment's mail form; `of` names another environment whose directory this one reaches | Zitadel's Apple provider takes four values, Google and GitHub issue clients only in their consoles, and Zitadel's event store appends with no bound (`round-two.md` 8, 15) |

> | [new-4] | Mail is a category an app requests: `mail({ from, receive })` is `<from>@` the environment's sending subdomain and a key scoped to it, with `URL`, `HOST`, `PORT`, `USER`, `PASSWORD`, and `FROM`, SMTP on 587, and with `receive` a queue of received messages; on machines it takes the backend's one mail vendor under either `hosting` value, `local` and fixtures take Mailpit, and Stalwart serves where `members` names it; a bare `mail()` in a machine environment with no mail vendor is refused at planning by name, a gap of a form that amends decision [37]; replaces decision [481] | Every cloud vendor read but Fly.io blocks port 25 for a new account, Hetzner 465 too, and Resend, SES, Postmark, and Mailgun submit on 587 (`notes-mail.md` 1.3, 4) |

> | [new-5] | The engine creates the sending subdomain `mail.<environment>.<zone>`, or an instance's `domain`, at its vendor, writes each record the vendor answers into the zone, writes `_dmarc` of that subdomain as `v=DMARC1; p=reject; adkim=s`, writes its MX where `receive` is stated, polls verification within apply, and leaves the apex's records as it found them | RFC 9989 fits `p=reject` to a transactional-only domain and refuses it for a general one, one SPF record per name, and Resend's advice to send from subdomains (`notes-mail.md` 2.1, `round-two.md` 30) |

> | [new-6] | A vendor's events are a queue request of its module, `<vendor>.events([...], { connect })`, which the app receives: the engine creates one endpoint per vendor account and mode at `https://hooks.<environment>.<zone>/<vendor>`, Stripe's a thin event destination with no pinned version and `events_from: ['@accounts']` under `connect`, keeps its secret, and the relay checks each request by that vendor's scheme, refuses one past five minutes where the scheme holds a time, commits it to its own database keyed by the vendor's event id before answering 2xx, and forwards it to each app whose request names its type; a sender with no module is `webhook({ scheme })`, its secret made by the engine and printed once by `plan`; two environments on one live vendor account are refused at planning by name; replaces `SHAPE:550` and `DESIGN:990` | An account's endpoints each receive its every event and Stripe holds 16, thin events let the app fetch at its own API version, and six of ten companies take inbound webhooks by hand today (`round-two.md` 26, 27, `research/coverage.md` 06 row [08]) |

> | [new-7] | The relay is the engine's binary run as `zirbana relay`, a daemon on the environment's `on` machine under `'machine'` as `tend` is, and a two-replica workload from a release image under `'cluster'`, routed at `hooks.<environment>.<zone>`; it holds a database of its own on the instance it shares with Svix, receives each queue it drains there, and reaches each app's queue and each app's sends only through `research/queue-model.md` [new-4]; it redelivers a failed GitHub delivery through GitHub's attempts API within 3 days and answers Standard Webhooks challenges | No open member verifies the five shapes, Traefik holds none, an internet-facing process holds no role in an app's database, and GitHub never retries (`round-two.md` 23, 24, 29) |

> | [new-8] | `webhooks({ events })` is delivery to a backend's customers: `send(hooks, event, { to, key })` writes in the sender's transaction, the relay forwards each message to the webhook server as `POST /api/v1/app/<to>/msg` with `key` as `eventId` and as idempotency key, creating application `<to>` first, and the request gives the link with `URL` and `TOKEN`; Svix's server is the default member, with its database beside the relay's, queue and cache on a Valkey of its own under `noeviction` with append-only persistence, `whitelabel_headers` and `endpoint_https_only` on outside `local`, `retry_schedule` the Standard Webhooks example, and `svix-server prune` on a timer; Svix Cloud is the hosted form | Svix supplies signing, retries, endpoint secrets and rotation, attempt logs, and a private-address refusal; a repeated `eventId` held across a restart and an idempotency key held only on Valkey (trial [04], `round-two.md` 15 to 19, 2026-11-24) |

> | [new-9] | `push({ web, apple, google })` takes `apple: { bundle }` and `google: { project }`: the engine makes one VAPID key pair per environment, fixed for its life and never rotated, and gives `VAPID_PUBLIC_KEY`; it reads `APNS_KEY`, `APNS_KEY_ID`, `APNS_TEAM_ID`, and `FCM_SERVICE_ACCOUNT` from each environment's secret store, an environment other than the one serving the store's production key taking Apple's sandbox host; the relay delivers each `send` with the worker's retry and sends a token its service rejects as gone into the app's queue `<key>.gone` | APNs keys come from Apple's console per key environment, VAPID keys from no console and with no rotation, and FCM is one `POST` (`notes-webhooks.md` 5, `round-two.md` 35, 36) |

> | [new-10] | A vendor module's request hands the vendor's credential from the secret store as `API_KEY` beside its own values, so no app states a `secret()` for a vendor the backend already holds | `SHAPE:108` holds a credential once, under its provider's names (decision [74]) |

> | [new-11] | A credential is pasted, made, or generated: a person pastes a vendor's root key, a social login's client, or Apple's key into the secret store once; the engine makes a scoped key or an endpoint secret through that root key and keeps it in OpenTofu state or the store's record; it generates every password, VAPID pair, endpoint secret, and Zitadel master key into the store; each made or generated credential but a VAPID pair rotates by making a second, rolling every process that reads it, and retiring the first after the release | Cloudflare, Resend, Postmark, B2, Doppler, and Tailscale make scoped keys by API, Stripe and Hetzner do not, and a vendor-returned secret sits in state under encryption alone (`notes-secrets-vendors.md` A8, B2) |

> | [new-12] | The bootstrap unit makes a Doppler service account identity and a Tailscale federated identity, each trusting GitHub Actions' issuer and the repository's subject, so CI reads every vendor credential through the secret store and stores none | Doppler exchanges a GitHub token at `POST /v3/auth/oidc` through `doppler_service_account_identity`, and Tailscale's federation is generally available (`notes-secrets-vendors.md` A2, A6) |

> | [new-13] | A vendor's file in `providers` holds its option types, the category or slot each serves, its credential's variable names, the Terraform resources it writes where the vendor's own or HashiCorp's provider holds them, an API procedure of observe, create, and retire where none does, the values it hands an app, and its event scheme as one of five shapes; community providers do not enter | Pulumi, Alchemy, SST, and OpenTofu each keep the vendor mapping in product code and none asks a consumer for it; Resend, Polar, Paddle, and WorkOS have no official provider (`notes-secrets-vendors.md` B6, `notes-mail.md` 1.4) |

> | [new-14] | Hosts the engine derives for an environment carry its name as a label (`auth.<environment>.<zone>`, `hooks.<environment>.<zone>`, `mail.<environment>.<zone>`), an instance's `subdomain` or `domain` names another, and a declared route on a derived host is refused by name | A second environment on one zone then renames nothing that users, vendors' consoles, or sessions hold (`round-two.md` 38) |

Each line of a governing file or of landed code these rows change:

| [INDEX] | [LINE]                                  | [CHANGE]                                                                                                                  |
| :-----: | :-------------------------------------- | :------------------------------------------------------------------------------------------------------------------------ |
|  [01]   | `DESIGN:238`                            | Identity row: asked by app, default Zitadel, other Keycloak, share a project and client, server or vendor                 |
|  [02]   | `DESIGN:233` onward                     | Rows for mail (vendor, Mailpit under `local`, Stalwart) and webhooks (Svix, Svix Cloud)                                   |
|  [03]   | `DESIGN:248`, `DESIGN:253`              | Removed: email is a category and identity has members                                                                     |
|  [04]   | `DESIGN:990`, `SHAPE:550`               | A vendor's events are a queue request the relay fills, and an app's own route serves senders it controls                  |
|  [05]   | `DESIGN:1262` decision [31]             | Its identity half replaced by [new-1]                                                                                     |
|  [06]   | `DESIGN:1712` decision [481]            | Replaced by [new-4]                                                                                                       |
|  [07]   | `BRIEF:271` decision [37]               | Amended by [new-4]: a bare `mail()` needs a mail vendor in a machine environment                                          |
|  [08]   | `SHAPE:231`                             | An app names no machine, vendor of a part's form, port of a part, or credential, and names a vendor whose events it reads |
|  [09]   | `SHAPE:442-444`                         | Property lists of identity, mail, a vendor's events, webhooks, and push                                                   |
|  [10]   | `SHAPE:3`, `SHAPE:169`                  | `resend`, `stripe`, `zitadel`, `svix` among vendor modules, and the four requests among imports                           |
|  [11]   | `crates/catalog/src/lib.rs:28-44`       | `Category` gains `Identity`, `Mail`, `Webhooks`; `Member` gains `Zitadel`, `Keycloak`, `Mailpit`, `Stalwart`, `Svix`      |
|  [12]   | `crates/document/src/app.rs` `Request`  | Variants `Identity`, `Mail`, `Webhooks`, `Push`, and a vendor's `Events` tagged `<vendor>.events`                         |
|  [13]   | `crates/document/src/account.rs` `Form` | `resend.mail`, `zitadel.cloud`, `svix.cloud`                                                                              |
|  [14]   | `crates/providers/src/`                 | `resend.rs`, `stripe.rs`, `zitadel.rs`, `svix.rs`; `github.rs` gains its events                                           |
|  [15]   | `crates/worker`                         | A `to` on a webhooks link's `send`, written as a message header                                                           |
|  [16]   | `crates/zirbana` binary                 | Subcommand `relay`                                                                                                        |
|  [17]   | `research/coverage.md:110, 226, 334`    | "Svix v2.11.1" is the SDK tag; the server is `server-v1.105.0` of 2026-11-11                                              |

## [07]-[PHASE]

A new phase, Integrations, after phase [07] and beside phase [08], since it reads routes and DNS of [07] S12 and none of delivery. Its slices in the order they can be built:

| [INDEX] | [SLICE]                                                                                                            | [WAITS_ON]                                               |
| :-----: | :----------------------------------------------------------------------------------------------------------------- | :------------------------------------------------------- |
|  [01]   | Option types and golden documents of the requests, `instance(identity)`, derived hosts, the vendor files           | Phase [04]'s form choice                                 |
|  [02]   | Mailpit under `local`, its fixture, and `messages` of `zirbana/test`                                               | Phase [06] fixtures                                      |
|  [03]   | Relay inbound: its database, five schemes with each vendor's test vectors, forwarding, `deliver` of `zirbana/test` | [W2] PostgreSQL store, `research/queue-model.md` [new-4] |
|  [04]   | Stripe and GitHub events: one endpoint per account and mode, route `hooks.<environment>.<zone>`, GitHub redelivery | S3, phase [07] S12, open row [Q24]                       |
|  [05]   | Mail by Resend: sending subdomain, records, key, verify, receiving                                                 | S3, phase [07] S12, open row [Q23]                       |
|  [06]   | Zitadel: its instance, login UI, route, projects and clients from routes, events, its fixture                      | Phase [06] PostgreSQL, phase [07] S12, S3                |
|  [07]   | Outbound webhooks: Svix member, its Valkey, the relay's forward                                                    | S3, phase [06] Valkey                                    |
|  [08]   | Push: VAPID, APNs, FCM delivery                                                                                    | S7, open row [Q26] for FCM                               |
|  [09]   | CI's Doppler and Tailscale federated identities                                                                    | Phase [08]'s bootstrap unit                              |
|  [10]   | Hosted forms Zitadel Cloud and Svix Cloud, Polar and Paddle events                                                 | S6, S7, phase [10]                                       |

The ten companies of `research/coverage.md` section 01 against these forms:

| [INDEX] | [COMPANY]          | [SERVED_BY]                                                                | [NOT_SERVED]                                         |
| :-----: | :----------------- | :------------------------------------------------------------------------- | :--------------------------------------------------- |
|  [01]   | Marketplace        | Identity, mail, `stripe.events` with `connect`                             | None read                                            |
|  [02]   | Tenant SaaS        | Orgs with SAML or OIDC each, SCIM in, user events, a second region by `of` | A customer's self-service SSO page under Zitadel     |
|  [03]   | AI product         | Identity, mail, payment events                                             | None read                                            |
|  [04]   | Ledger             | Identity, a partner's HMAC by `webhook({ scheme })`                        | A partner bank that sends with mutual TLS            |
|  [05]   | Device fleet       | Identity for operators, push                                               | Device certificates, a machine identity topic        |
|  [06]   | Media pipeline     | A transcoding vendor's events by shape [02], mail                          | None read                                            |
|  [07]   | Analytics product  | Identity, mail, outbound webhooks for alerts                               | None read                                            |
|  [08]   | Mobile backend     | Sign in with Apple, a native client, push to APNs and FCM, mail            | None read                                            |
|  [09]   | Shop               | Stripe events, order mail, received replies, identity                      | None read                                            |
|  [10]   | Developer platform | Outbound webhooks with Svix's attempt log; Svix Cloud's portal by one row  | API keys for its own customers, an API gateway topic |

## [08]-[SECOND_ROUND]

A second reader took the draft with the purpose alone, found 41 faults, and ran Zitadel's v2 flow to a headless token and Svix's dedup across a restart. What each changed:
- Identity: one project per app, since a shared project put every client in `aud` [2R 1]; v2 services alone [2R 2]; the headless test token settled [Q25] [2R 3]; Zitadel's ground against Keycloak restated as memory and Apple login [2R 4]; WorkOS left the hosted forms for Zitadel Cloud, since a move to WorkOS changes every user id and loses passkeys [2R 6]; `of` lets a second environment reach one directory [2R 7]; Apple's four values, Google's callback, and Microsoft through Graph [2R 8]; `CALLBACK` replaced `REDIRECT_URL` [2R 9]; client kinds by base and route [2R 10]; Casdoor and Polis listed, Better Auth's reason corrected, authentik's global issuer and both prereleases named [2R 11-13]; directory events joined [2R 14]
- Sharing: Zitadel took a PostgreSQL instance of its own, and Svix and the relay one between them, each bounded by its own retention, where the draft put both on the app's instance [2R 15]
- Outbound: Svix's cache moved onto its Valkey, `eventId` carries the key, retries follow the specification's 75 hours, `endpoint_https_only` is on, `prune` runs, no challenge on the self-hosted form, and Svix Cloud's cost is Basic's [2R 16-20, 22]
- Inbound: the relay holds a database of its own and no role in an app's [2R 23]; it redelivers GitHub's failures and answers challenges [2R 24]; Stripe moved to one thin event destination per account and mode [2R 26] [2R 27] with `connect` [2R 40]; the relay is a daemon under `'machine'` [2R 29]
- Mail: a sending subdomain with its own `p=reject` and the apex untouched [2R 30], Resend's residency named [2R 31], receiving joined [2R 32], decision [37]'s amendment named [2R 33], the port 25 claim held to cloud instances [2R 34]
- Push: VAPID refused from rotation [2R 35]; bundle id, project, and key environment added [2R 36]
- Growth: a grown cost table [2R 37], and derived hosts that carry the environment [2R 38]

Refused, each with its fact:
- [2R_5]: Keycloak's run printed its line to the task's output, now kept as `runs-keycloak.txt`
- [2R_21]: Outpost's open portal stands against Svix, and [Q27] holds the read that would turn it; Svix stays while its two forms are one API
- [2R_25]: a dedup key of object and type drops a second change of one object, so the key stays the event id and Stripe's rare twins reach a handler that already completes in its own transaction
- [2R_28]: a hosted ingest repeats what the relay does by committing before it answers, and adds a vendor between the sender and the queue
- [2R_39]: CI stores no key under [new-12], so no Actions secret needs sealing
- [2R_41]: a fact of `research/coverage.md`, carried to section 06 row [17]

## [09]-[UNVERIFIED]

- Unverified: the relay's memory, since no build exists; its first slice's live case settles it
- Unverified: Zitadel, Keycloak, and authentik past first migrations and one login on PostgreSQL 19; slice S6's live case settles Zitadel
- Unverified: Casdoor's memory and its features at v4.30.0; one `measure.sh` run of its image on PostgreSQL 19 settles them
- Unverified: whether Clerk creates webhook endpoints by API; its Backend API under `/webhooks` settles it
- Unverified: Stalwart 1.x on PostgreSQL 19, and a Stalwart action that posts each inbound message to an address; a boot on 19 and its hooks pages settle them
- Unverified: Zitadel Cloud's paid price, which its calculator renders in a browser
- Unverified: Zitadel Actions v2 targets as the carrier of user events, and their signing; `apps/docs` at v4.20.5 under actions settles it
- Unverified: Hookdeck's hosted Outpost against Outpost's open API; Hookdeck's API reference settles it
