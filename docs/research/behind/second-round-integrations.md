BASE: `cfe6a82690fdf8c8b37cddc2ede99cd905f9861d`

# Second round — Integrations

**Verdict: `overturn`.** Keep the integration categories, generated resources, Zitadel, and Svix as candidates. Redesign the ownership, delivery, and migration contracts before landing the proposed decisions. The present design does not survive its own second-region example, and several of its delivery guarantees contradict vendor interfaces.

## 01. Findings ranked by harm

### F1 — `fault`, `wrong-fact` — Migration does not preserve identity state

`docs/research/integrations.md:114,190,327,348`

Zitadel's documented migration between self-hosted and Cloud excludes passkeys, global identity providers, application and machine keys, and the event history from which its audit trail derives. Its migration guide also distinguishes importing users from migrating client credentials.

The draft rejects WorkOS for losing passkeys and then recommends another migration that loses them.

Source: [Zitadel migration guide](https://zitadel.com/docs/guides/migrate/sources/zitadel).

**Replacement for the migration claim:**

> A change of identity form preserves the application's resource interface. A move preserves only the state the destination's import procedure can represent. The engine enumerates preserved and non-preserved state, including authenticators, clients, signing material, sessions, and audit records. A migration claiming full preservation requires a trial of those records before the form is admitted.

Keeping the original directory running while moving the application is a stronger alternative than an unproven identity-store migration. It satisfies code portability without pretending that every identity credential is portable.

### F2 — `structure`, `coupling` — Regional deployment duplicates business ownership

`docs/research/integrations.md:106–118,148,358`

Adding a region requires another Stripe account, which gives the new region a different payment ledger, rather than access to the same company's existing payment system.

Stripe allows several destinations with independently selected event types, up to sixteen per live or sandbox account. It does not require an account per deployment. [Event destination limits](https://docs.stripe.com/events/how-events-work).

A marketplace cannot move its connected sellers, payment relationships, and outstanding transactions to another account merely because it has deployed an EU region.

**Replace the ownership rule of `[new-6]`:**

> A vendor integration belongs to the account or instance it represents. Its endpoint reconciliation has one owner. Environments reference that integration and receive their assigned events through its declared routing relationship. Independent sandbox accounts remain independent integrations. Adding a region does not imply creating another live vendor account.

One regional endpoint per deployment is insufficient where both deploy the same consumers. A single ingress owner with explicit downstream ownership resolves that duplication. Partitioning by account or customer is distinct from broadcasting to every regional replica.

### F3 — `fault`, `missing-join` — Outbound delivery identity is incomplete

`docs/research/integrations.md:73,149,253,362`

Svix's `eventId` uniqueness lasts only one day. Its documented scope includes applications within an environment. The draft uses the sender's bare `key` for both the event ID and idempotency key, regardless of recipient.

The pinned Svix source also commits the message to PostgreSQL before requesting its enqueue into the delivery queue. A successful message insertion alone does not establish that delivery has been scheduled.

Source: [`server-v1.105.0`, message.rs:310–429](https://github.com/svix/svix-webhooks/blob/server-v1.105.0/server/svix-server/src/v1/endpoints/message.rs#L310).

**Replace the forwarding contract of `[new-8]`:**

> The durable identity of an outbound delivery comprises the sending request, recipient, and message key. The relay records submission and observed acceptance separately, retains that record through the declared replay horizon, and reconciles uncertain submissions before completing the queue lease. The webhook member owns endpoint delivery attempts. Acceptance, scheduling, and receipt are distinct observations.

The vendor's temporary deduplication cannot replace the engine's durable identity. Verify Svix's recovery procedure between database commit and queue submission before promising delivery across that boundary.

### F4 — `fault`, `self-contradiction` — The relay and Svix share an unbounded failure domain

`docs/research/integrations.md:152,360,362`; `docs/research/queue-model.md:176–206,252`

Separate databases on one PostgreSQL instance do not bound disk consumption, WAL retention, or the restore point. The queue model explicitly identifies all three.

An outbound webhook backlog must not prevent the relay from accepting payment events. Restoring Svix's delivery history must not simultaneously roll back the relay's acceptance records.

**Replacement:**

> The relay's acceptance and forwarding store is an instance of its own. The outbound webhook member owns its store and queue. Requests sharing a relay are assigned bounded intake, retention, and dispatch capacity. A restore identifies the affected delivery history and downstream reconciliation work.

An additional database on the same server does not resolve the fault. One additional instance does, for the database-level failure domains. Machine-level failures remain shared until deployment provides further isolation.

### F5 — `fault`, `wrong-fact` — The worked Stripe example uses snapshot event names

`docs/research/integrations.md:52,70–73,358`

At the current API, Stripe supports thin events for v1 resources. Its thin-event catalog names the worked example's events `v1.checkout.session.completed` and `v1.invoice.paid`.

The draft uses the corresponding snapshot names but consumes `Stripe.ThinEvent`. Its literal subscription and dispatch model therefore has an incomplete join.

Sources: [Stripe thin-event catalog](https://docs.stripe.com/api/v2/core/events/event-types), [event formats](https://docs.stripe.com/events/how-events-work).

**Replacement:**

```typescript
payments: stripe.events([
    'v1.checkout.session.completed',
    'v1.invoice.paid',
])
```

The vendor module validates event types against the selected payload contract. The application must still implement business idempotency and its actual payment-state transition; receiving a distinct event does not mean fulfilling another distinct order.

Stripe also limits event retrieval to thirty days. The engine must define how a retained, unresolved event is handled after that period. [Retrieve an Event](https://docs.stripe.com/api/v2/core/events/retrieve).

### F6 — `structure`, `missing-join` — Identity-client kind cannot be derived from build tooling

`docs/research/integrations.md:138,348–350`

A Node application might serve a browser-side SPA, a confidential server application, both, or a background service. A `files` application might call a separate API. A native application may have no route on the backend.

Neither an app's build base nor the existence of a route settles these protocol roles.

The fixed property list also promises `CLIENT_SECRET` for public clients, although those clients do not have a confidential client secret.

**Replacement for `[new-1]` and `[new-2]`:**

> An identity request represents the identity client or resource-server relationship the application actually holds. Its protocol role determines the valid client properties and redirect requirements, independently of its build base. The engine derives route-dependent redirects and provisions the necessary relationships between clients and resource servers.

Keep a common OIDC resource interface where the protocol supplies one. Do not create a product-specific OIDC client library. The unavoidable consumer choice is the application's role, not its infrastructure placement.

### F7 — `fault`, `naive-scope` — SMTP is not the mail delivery contract the product requires

`docs/research/integrations.md:80,230,354`

The draft mandates SMTP on port 587 while its own table documents machine vendors that block that port. DigitalOcean confirms the restriction for all Droplets by default. [DigitalOcean SMTP policy](https://docs.digitalocean.com/support/why-is-smtp-blocked/).

Direct SMTP also leaves submission retry and uncertain outcomes to application code, contradicting decision [72] where mail is supposed to be an integration.

**Replacement:**

> An application's mail request provides a durable send relationship and a derived sender identity. The engine selects the member's supported submission interface, including its HTTPS API where applicable. The member owns submission attempts and observes delivery, bounce, and rejection separately. SMTP connection properties are available where a component requires SMTP, including the identity provider.

The stronger alternative completes the queue-based contract already chosen for push and outbound webhooks rather than adding another app-owned delivery path.

### F8 — `fault`, `missing-join` — Incoming mail has no receiving-share identity

`docs/research/integrations.md:51,145–146,354–356`

Two apps receiving mail on the environment's domain need distinct recipient ownership or explicitly shared delivery. The draft only says `receive: true` and describes fetching the message body.

Resend provides recipient metadata and separate attachment retrieval. Its sending-only keys cannot perform that retrieval. Its free tier also holds only one webhook endpoint; the paid tiers have different endpoint and domain limits.

Sources: [Inbound Emails](https://resend.com/blog/inbound-emails), [API-key permissions](https://resend.com/changelog/new-api-key-permissions), [Resend pricing](https://resend.com/pricing).

**Replacement:**

> The received-mail relationship identifies its recipient address or receiving domain and the app that consumes it. The relay retrieves the message and its attachments through the member's receiving procedure, then forwards their durable representation to the assigned consumer. Sending credentials and receiving procedures follow the member's actual capabilities.

Derive the receiving address from `from` where the request represents that exact address. Require another value only when it states a genuinely different recipient.

### F9 — `fault`, `naive-scope` — Push does not survive regional growth

`docs/research/integrations.md:83,116,150,364`

An environment-specific VAPID key conflicts with serving the same existing browser subscriptions from another region. Likewise, deployment environment and APNs key environment are different concepts.

Apple recognizes production and sandbox keys, with limits on keys per environment. Firebase's default downstream quota is 600,000 messages per minute per project, shared by its senders.

Sources: [Apple APNs token connections](https://developer.apple.com/documentation/usernotifications/establishing-a-token-based-connection-to-apns), [FCM quotas](https://firebase.google.com/docs/cloud-messaging/throttling-and-quotas).

**Replacement:**

> A push sender is owned by the application and its delivery-provider identity. Regions using the same subscriptions use that sender's established identity. The engine bounds concurrent submission and accounts for shared project quotas, expiry, temporary rejection, and terminal recipient rejection.

The coverage example of four million notifications in six seconds targets approximately 667,000 messages per second. The default FCM quota averages 10,000 per second. Adding workers alone does not settle the difference.

### F10 — `fault`, `wrong-fact` — Credential lifecycle and costs

`docs/research/integrations.md:95,127,368,370`

- Doppler documents OIDC service-account identities as a Team or Enterprise feature. The zero-cost example's claim that CI needs no stored credential is not supported on its stated plan. [Doppler documentation](https://docs.doppler.com/docs/service-account-identities).
- Zitadel documents one unchanged instance master key; Svix's pinned configuration also declares its main secret immutable. A blanket credential-rotation rule is false. [Zitadel configuration](https://zitadel.com/docs/self-hosting/manage/configure/configure), [Svix configuration](https://github.com/svix/svix-webhooks/blob/server-v1.105.0/server/svix-server/config.default.toml#L11).
- Zitadel's published pricing currently states Pro starts at $100/month with a custom domain, rather than an unread paid price. [Pricing](https://zitadel.com/pricing).

**Replacement for `[new-11]` and `[new-12]`:**

> Each credential follows its issuer's supported lifecycle. Rotatable credentials have a reconciliation procedure; persistent encryption and subscription identities have a distinct preservation requirement. CI authentication is resolved from the account integration and its available authentication capabilities.

### F11 — `depth`, `omitted-caveat` — Identity events have not been established as durable events

`docs/research/integrations.md:147,266–274,457`

Zitadel Actions provides event-triggered targets and signed requests. Its `Async` target does not handle the response status. The draft establishes neither durable redelivery nor reconciliation after a missed event.

Sources: [Actions usage](https://zitadel.com/docs/guides/integrate/actions/usage), [`v4.20.5` signing implementation](https://github.com/zitadel/zitadel/blob/v4.20.5/pkg/actions/signing.go).

**Replacement:**

> Directory notifications become queue events only through an established delivery and recovery contract. Each integration defines whether events can be retried, replayed, or reconstructed from authoritative state. A notification without those properties is not represented as a durable source.

This matters particularly for tenant SaaS, where missed account removals or SCIM changes must be discovered through reconciliation.

## 02. The ten companies

| Company | Remaining integration gap |
|---|---|
| Marketplace | Account and connected-seller ownership across regions. |
| Tenant SaaS | Directory migration, organization onboarding, SCIM reconciliation. |
| AI product | Payment-state transitions and replay of metered usage events. |
| Ledger | Partner-specific transport, preserved event history, independent restoration. |
| Device fleet | Device identity and outbound delivery isolation. |
| Media pipeline | Transcoding callbacks, job correlation, large payload references. |
| Analytics | High-volume alert fan-out and residency of payloads. |
| Mobile | Stable subscription identity, native clients, provider quotas. |
| Shop | Payment-state transitions, recipient-specific mail, transactional sending. |
| Developer platform | Tenant-scoped delivery identity, portal portability, attempts and replay. |

The shop's declaration can remain small. The engine must join its payment account, receiving mail address, identity roles, and outbound delivery relationship. The marketplace is the decisive contrary company: creating another live payment account when adding a region changes its business state, not merely where its backend runs.

## 03. Independent trials

I ran a read-only Python contract model, not vendor integration tests.

| Case | Result |
|---|---|
| Three valid outbound sends using one local event key | Draft produces one distinct key; scoped identities produce three. |
| Worked Stripe event names against current thin-event names | Zero literal matches; two matches with the documented names. |
| Idle resource arithmetic | 237.6 MiB excluding the relay; 270 MiB assumes an unmeasured 32.4 MiB relay. The author's second Zitadel API reading raises the subtotal to 290.9 MiB. |
| FCM quota arithmetic | Four million messages require seven default quota buckets. |
| Standard Webhooks proposed retry intervals | 75.585 hours. |

`python3 -B -c …` exited **0**. The initial heredoc exited **1** because the filesystem sandbox prevented creation of its temporary file.

## 04. What stands

- Integrations belong in the definition. The app consumes generated connection values without owning vendor provisioning.
- Traditional OIDC, vendor SDKs, and existing delivery members are preferable to rebuilding each protocol.
- A durable intermediary remains justified for joining asynchronous external events to application queues. Direct app listeners discard that benefit; hosted ingestion adds another dependency without automatically settling the ownership contract.
- Zitadel remains a credible self-hosted candidate, and Svix remains a credible outbound member. Neither receives a proven portable hosted-form designation from its current evidence.

No files changed. No images pulled or removed. No mutation breaks apply to this draft review.

## 05. Decisions and open work

Retain BRIEF decisions [69]–[72]. Amend DESIGN [109] to incorporate the queue-model isolation rule; replace the relay half of [550] in SHAPE's webhook specification and DESIGN:990 with the revised integration contract. Replace DESIGN [481] using F7, not by weakening BRIEF [37] to accommodate an incomplete default.

Other spec conflicts occur at `SHAPE.md:52,231,336,441,519,523` and `DESIGN.md:274–277`. The growth example also omits the cluster registry required by `SHAPE.md:112`.

**STANDARD [193] — proposed additional text:**

> Integrations have a candidate member inventory and proposed slices in `research/integrations.md`. Their implementation waits on a unified account and regional ownership model, durable delivery and recovery contracts, protocol-correct resource types, and proved state movement between forms. The second-round findings amend the integration draft before its decisions land.

**Unverified:**

- Hosted migration preservation — run the vendor-supported export/import round trip and compare identity, endpoint, authenticator, audit, and delivery state.
- Svix recovery between database insertion and queue submission — run a fault-injected delivery trial at `server-v1.105.0`.
- Resend provisioning and receiving, Stripe destination provisioning, Zitadel event recovery, and FCM federation — complete the corresponding sandbox-account live cases.
- Remaining release comparisons and the original measurements — the draft's cited scratch notes and run transcripts are absent from the supplied scratch path and from `BASE`. They could not be independently reproduced in this read-only environment.

The final message serves as the report because the filesystem does not permit writing `SCRATCH/agents/second-draft-integrations/report.md`.

