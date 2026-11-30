# [RELAY]

Relay is an environment's program for integrations at runtime: it accepts each vendor's events, delivers each send an app commits, signs every webhook Zirbana sends, and holds every runtime credential no app holds.

## [01]-[BOUNDARY]

One client per vendor serves each boundary, and the relay owns the runtime one:

| [INDEX] | [BOUNDARY]       | [HOLDS]                                                        | [RUNS_IN]                  |
| :-----: | :--------------- | :------------------------------------------------------------- | :------------------------- |
|  [01]   | Provisioned      | Event destinations, vendor webhooks, mail domains, scoped keys | Operation graph, `vendors` |
|  [02]   | Engine bootstrap | GitHub App, state bucket, account and token checks             | `deployment`               |
|  [03]   | Runtime delivery | Acceptance, replay, submission, signing, issues, tokens        | Relay                      |

- Relay creates, updates, and deletes no vendor object, so every object it calls holds an address, an ownership mark, and a journal in the engine
- Destinations and keys a vendor returns a secret for are `Create` operations, and each secret is sealed into its unit's credentials by that `Create`
- Relay reads each credential from its unit's credentials, handed to its process as a variable at deploy, and never one an app holds
- Runtime calls go through the client a vendor's kinds use: its generated client, `resend-rs`, or a typed decode where it publishes neither
- Runtime calls hold their vendor's idempotency key where one exists, drawn from the send or event they serve, so a repeat changes nothing

## [02]-[PROGRAM]

Relay is crate `relay` of `integrations`, run by the engine binary as `zirbana relay`:
- Under `scheduling: 'machine'` it is a daemon on the machine its placement records, run from the engine copy each machine holds
- Under `'cluster'` it is a workload of 2 replicas, each lease and acceptance fenced by the work schema, so no send goes twice
- Public listener answers at `hooks.<zone>`, `hooks-<label>.<zone>` under a `label`, for vendors' requests and `health` alone
- Private listener answers on the tailnet for its management API, Alertmanager's notifications, and the directory's mail
- Its database is PostgreSQL instance `relay-main`: acceptance records, vendor ids, gone tokens, attempts, endpoints, and kept points
- `relay` reads `document`, `worker`, the `clients` packages, `resend-rs`, `standardwebhooks`, `aws-lc-rs`, `web-push-native`, and `jsonwebtoken`
- `cli` alone reads `relay`, and `deployment` renders its daemon and workload from the resolved backend with no edge to it
- Under `local` it runs as a development part of the session, with no public listener, reading its vendors' event lists in place of their webhooks

Integrations of one environment share the relay's process, and that failure is stated: each backlog waits in its own queue, inbound requests are served apart from outbound workers, each integration runs at a concurrency of its own, and a derived rule fires on the relay's absence.

## [03]-[QUEUES]

Relay verifies each inbound vendor event and commits it, with one outbox row per subscribing queue, in its own database before it answers, and the mover takes those rows to each queue's home as it takes any source. In an app's database the relay's role leases and completes that app's integration queues alone.

- Each app's `mail`, `webhooks`, and `push` link is a private queue homed in that app's database, so a send commits with its cause
- Backlogs of an app's sends wait on that app's disk
- Relay is the one worker of those queues, under a role granted `lease`, `renew`, `complete`, and `fail` on them alone
- Workers of an app over one of those queues are refused by name
- Its database is a sending database of every event queue: vendor events, directory events, and each `events` queue of an integration request
- Internet-facing processes read only rows of queues they work, and the mover holds every transfer between databases
- No app's server verifies a vendor's webhook, and no source of a worker listens for HTTP
- Inbound rows no app takes within their queue's `retention` go to the relay's dead record with an alert, so an idle app fills no relay disk
- Relay's leases poll each app's database as any core does, so a database that scales to zero stays awake, which `plan` prices
- Relay takes Zitadel's mail and Alertmanager's alerts, and answers `hooks.<zone>/health` for the outside probe

## [04]-[INBOUND]

Each vendor module states its scheme as one of five shapes, and the relay verifies each request by it before any read of the body as JSON:

| [INDEX] | [SHAPE]                   | [SIGNED_CONTENT]                        | [VENDORS]                              | [VERIFIED_BY]      |
| :-----: | :------------------------ | :-------------------------------------- | :------------------------------------- | :----------------- |
|  [01]   | Standard Webhooks         | `id.timestamp.body`, base64 HMAC-SHA256 | Resend, Svix senders, Clerk, Polar     | `standardwebhooks` |
|  [02]   | Timestamp and body, hex   | `timestamp.body`, hex HMAC-SHA256       | Stripe, Zitadel, Paddle, Slack, WorkOS | `aws-lc-rs`        |
|  [03]   | Body alone                | Body, hex or base64 HMAC-SHA256         | GitHub, Shopify                        | `aws-lc-rs`        |
|  [04]   | URL and sorted parameters | URL and sorted form fields, HMAC-SHA1   | Twilio                                 | `aws-lc-rs`        |
|  [05]   | Asymmetric                | Ed25519 over the vendor's content       | Telnyx, Standard Webhooks `v2a`        | `aws-lc-rs`        |

- Timestamps outside 300 seconds of the relay's clock are refused, the window Stripe's libraries hold
- Comparisons run in constant time, and a header holding more than one signature passes when one matches, as a rotation sends both
- Verified events are keyed by their vendor's event id and kept 30 days, past every redelivery window read
- Repeats of a kept event answer 2xx and commit nothing
- Refused signatures answer 400 and count by vendor, and a derived rule fires on a rise
- Vendor events are `<vendor>.events([...], { connect })`, named by the vendor's own event types (`v1.invoice.paid`)
- Events older than their vendor's retrieval window (Stripe's 30 days) go to their queue's dead place
- Partner senders are `webhook({ scheme, ca })` under an app's `needs`, verified by the shape `scheme` names
- Each partner's secret is generated by the engine, and its app hands it to its partner
- Senders stating `ca` take a host of their own, `hooks-<key>.<zone>`, under Traefik's `RequireAndVerifyClientCert` with that CA
- TLS options bind per host, and `passTLSClientCert` keeps a forged header where no certificate came

## [05]-[OUTBOUND]

Relay signs every webhook Zirbana sends by Standard Webhooks, with no second signer and no delivery server beside it:
- Each send `{ to, type, data }` is a row of its app's private `webhooks` queue, and the relay delivers it to each endpoint of `to` whose types match
- Headers are `webhook-id` (the send's id), `webhook-timestamp` in Unix seconds, and `webhook-signature` as `v1,<base64>` over `id.timestamp.body`
- Each endpoint's secret is 32 random bytes as `whsec_` and base64, drawn by the relay and answered once at the endpoint's creation
- Rotation keeps both secrets 24 hours, each attempt signed by both, then retires the old one
- Retries follow Standard Webhooks' example, 5 s, 5 m, 35 m, 2 h 35 m, 7 h 35 m, 17 h 35 m, 31 h 35 m, 51 h 35 m, and 75 h 35 m after the first
- Any 2xx is delivered, a 3xx and every other answer a failure, and a 410 disables its endpoint
- Answers 429, 502, and 504 hold their endpoint until its `retry-after`
- Each endpoint takes its own rate and can be paused and resumed, so one slow customer holds no other's attempts
- Each attempt's status, duration, and time sit in the relay's database for the queue's `retention`, and the app reads them by its management API
- `failing` marks an endpoint's first failed attempt after a delivery, and `recovered` its next delivery
- `exhausted` marks a send's last attempt, and `disabled` a 410
- Endpoints refuse private addresses, every URL is HTTPS outside `local`, and redirects are never followed

Management API, on the private listener under the app's `TOKEN`:
- Endpoints per `to`: create with URL, types, rate, and enabled state, answering the secret once; read, update, pause, resume, rotate, and delete
- Attempts per send or endpoint, and a resend of one send to one endpoint whose types match it

Svix's server is no member: its retry schedule and its failing, exhausted, disabled, and recovered events are the relay's own, and it would add a PostgreSQL instance and a Valkey server beside the relay's database.

## [06]-[RECOVERY]

After a restore of the relay's instance, each integration recovers what the restore point lost:

| [INDEX] | [INTEGRATION]    | [RECOVERY]                                                                                                       |
| :-----: | :--------------- | :--------------------------------------------------------------------------------------------------------------- |
|  [01]   | Outbound sends   | Nothing resends: each completion sits in its app's database, lost vendor ids read back by idempotency key        |
|  [02]   | Stripe events    | `GET /v2/core/events` from the restore point's time, up to 30 days back, each id absent from the record accepted |
|  [03]   | Directory events | Reader's kept point is restored with the instance, so it reads again from that point                             |
|  [04]   | Mail outcomes    | Resend's `GET /emails/{id}` reads each sent message's state                                                      |
|  [05]   | Received mail    | Lost where the vendor's webhook already answered, which the restore's plan states                                |
|  [06]   | Webhook attempts | Lost attempt rows only, each pending send leased again from its app's queue and delivered once more              |

- Handlers can see a recovered event twice, as every queue allows
- Stripe states that more than one Event object can describe one change, so acceptance keys on `related_object.id` and `type` beside the event id
- Restores of an app's own database roll back its sends' completions with their causes, so a send completed after the restore point goes again
- Each such restore's plan states those sends
- Under `local` the relay reads its sandbox's event list every few seconds, so a checkout on a laptop fills its queue with no public host
- Each person's `local` holds a Stripe sandbox of its own, and past an account's five sandboxes the plan states which share one

## [07]-[SHARING]

Where integrations share a server, a limit, or a failure:

| [INDEX] | [SHARING]                                  | [BOUND]                                     | [HOLDS]                         |
| :-----: | :----------------------------------------- | :------------------------------------------ | :------------------------------ |
|  [01]   | Every app's events in the relay's database | Retention per queue, a rule on days left    | In part: sends sit in each app  |
|  [02]   | Every integration in one relay process     | Concurrency per integration                 | In part: a crash stops all      |
|  [03]   | Every app's mail on one Resend account     | Resend's 10 requests a second per team      | No: one app's burst spends it   |
|  [04]   | Environments on one Stripe account, mode   | Refused at planning                         | Yes                             |
|  [05]   | Every sender on one Firebase project       | Kept under FCM's quota from its 429 answers | No: staging spends production's |
|  [06]   | Customers' endpoints of one app            | Rate and pause per endpoint                 | Yes                             |
