# [RELAY]

Relay is an environment's program for integrations at runtime: it accepts each vendor's events, delivers each send an app commits, signs every webhook Zirbana sends, runs the runtime acts other subjects give it, and holds every runtime credential no app holds.

## [01]-[BOUNDARY]

One client per vendor serves each boundary, and the relay owns the runtime one:

| [INDEX] | [BOUNDARY]       | [HOLDS]                                                        | [RUNS_IN]                  |
| :-----: | :--------------- | :------------------------------------------------------------- | :------------------------- |
|  [01]   | Provisioned      | Event destinations, vendor webhooks, mail domains, scoped keys | Operation graph, `vendors` |
|  [02]   | Engine bootstrap | GitHub App, state bucket, account and token checks             | `deployment`               |
|  [03]   | Runtime delivery | Acceptance, replay, submission, signing, issues, dispatches    | Relay                      |

- Relay creates, updates, and deletes no object the operation graph provisions, so each such object holds an address, an ownership mark, and a journal
- Relay owns runtime effects alone (sends, issues, dispatches, pages, audit objects, meter events), each recorded in its database around its call
- Deployments to a device that joined its group after the group's own are runtime effects of the relay too
- Destinations and keys a vendor returns a secret for are `Create` operations, and each secret is sealed into its unit's credentials by that `Create`
- Relay reads each credential from its unit's credentials, handed to its process as a variable at deploy, and never one an app holds
- Runtime calls go through the client a vendor's kinds use: its generated client, its Rust SDK (`resend-rs`, `workos`), or a typed decode of its answers
- Runtime calls hold their vendor's idempotency key where one exists, drawn from their send or event, so a repeat inside its lifetime changes nothing
- Leases fence the relay's record of a call, never the call's effect at its vendor, so delivery is at least once outside a key's lifetime

## [02]-[PROGRAM]

Relay is crate `relay` of `integrations`, run by the engine binary as `zirbana relay`:
- Under `scheduling: 'machine'` it is a daemon on the machine its placement records, run from the engine copy each machine holds
- Under `'cluster'` it is a workload of 2 replicas, each lease and acceptance fenced by the work schema, so no replica takes a send another holds
- Public listener answers at `hooks.<zone>`, `hooks-<label>.<zone>` under a `label`, for vendors' requests, a hosted Alertmanager's under a bearer token, and `health`
- Private listener answers on the tailnet for its management API, Alertmanager's notifications, and the directory's mail
- Its database is PostgreSQL instance `relay-main`: acceptance records, vendor ids, gone tokens, attempts, endpoints, bakes, issues, audit events, and kept points
- `relay` reads `document`, `worker`, the `clients` packages, `resend-rs`, `workos`, `aws-sdk-s3`, `mail-builder`, `mail-send`, `standardwebhooks`, `aws-lc-rs`, `web-push-native`, and `jsonwebtoken`
- `cli` alone reads `relay`, and `deployment` renders its daemon and workload from the resolved backend with no edge to it
- Under `local` it runs as a development part of the session with no public listener, taking events from each vendor's forwarder or Tailscale Funnel

Integrations of one environment share the relay's process, and that failure is stated: each backlog waits in its own queue, inbound requests are served apart from outbound workers, each integration runs at a concurrency of its own, and a derived rule fires on the relay's absence.

## [03]-[QUEUES]

Relay verifies each inbound vendor event and commits it, with one outbox row per subscribing queue, in its own database before it answers, and the mover takes those rows to each queue's home as it takes any source. In an app's database the relay's role leases and completes that app's integration queues alone.

- Each app's `mail`, `webhooks`, `push`, `sms`, and `audit` link is a private queue homed in that app's database, so a send commits with its cause
- Backlogs of an app's sends wait on that app's disk
- Relay is the one worker of those queues, under a role granted `lease`, `renew`, `complete`, and `settle` on them alone
- Workers of an app over one of those queues are refused by name
- Its database is a sending database of every event queue: vendor events, directory events, and each `events` queue of an integration request
- Internet-facing processes read only rows of queues they work, and the mover holds every transfer between databases
- No app's server verifies a vendor's webhook, and no source of a worker listens for HTTP
- Inbound rows no app takes within their queue's `retention` go to the relay's dead record with an alert, so an idle app fills no relay disk
- Relay's leases poll each app's database as any core does, so a database that scales to zero stays awake, which `plan` prices
- Relay takes Zitadel's mail and Alertmanager's alerts, and answers `hooks.<zone>/health` for the outside probe

## [04]-[INBOUND]

Each vendor module states its documented verification, and the relay verifies each request by it before any read of the body as JSON, through `standardwebhooks` for row [01], the `workos` SDK's verifier for row [04], and `aws-lc-rs` for every other:

| [INDEX] | [SCHEME]                | [SIGNED_CONTENT]                                                 | [HEADER]                     |
| :-----: | :---------------------- | :--------------------------------------------------------------- | :--------------------------- |
|  [01]   | Standard Webhooks `v1`  | `id.timestamp.body`, base64 HMAC-SHA256                          | `webhook-signature`, `svix-` |
|  [02]   | Standard Webhooks `v2a` | Ed25519 over SHA-256 of `endpoint_id.id.timestamp.body`          | `webhook-signature`          |
|  [03]   | Stripe                  | `timestamp.body`, hex HMAC-SHA256                                | `Stripe-Signature`           |
|  [04]   | WorkOS                  | `timestamp.body`, the timestamp in milliseconds, hex HMAC-SHA256 | `WorkOS-Signature`           |
|  [05]   | Zitadel                 | `timestamp.body`, hex HMAC-SHA256                                | `ZITADEL-Signature`          |
|  [06]   | Paddle                  | `timestamp:body`, hex HMAC-SHA256                                | `Paddle-Signature`           |
|  [07]   | Slack                   | `v0:timestamp:body`, hex HMAC-SHA256                             | `X-Slack-Signature`          |
|  [08]   | GitHub                  | Body, hex HMAC-SHA256                                            | `X-Hub-Signature-256`        |
|  [09]   | Shopify                 | Body, base64 HMAC-SHA256                                         | `X-Shopify-Hmac-SHA256`      |
|  [10]   | Twilio                  | URL and sorted form fields, or URL with `bodySHA256`, HMAC-SHA1  | `X-Twilio-Signature`         |
|  [11]   | Telnyx                  | `timestamp\|body`, Ed25519                                       | `telnyx-signature-ed25519`   |

- Resend and Clerk sign row [01] under Svix's header names, and Polar under Standard Webhooks' own
- `standardwebhooks` reads the `webhook-` names alone, so the relay hands it Svix's `svix-id`, `svix-timestamp`, and `svix-signature` under them
- Twilio's JSON bodies pass where the raw body's SHA-256 equals the URL's `bodySHA256` and the signature over that whole URL matches
- Proxies so keep the URL and body unchanged
- Each vendor's test vectors and its SDK's refusals are the cases of its module, accepting each signed sample and refusing each altered one
- Timestamps outside their vendor's tolerance are refused, each its SDK's default
- Tolerances are 300 seconds for Standard Webhooks, Stripe, Slack, Zitadel, and Telnyx, 180 for WorkOS, and 5 for Paddle
- Comparisons run in constant time, and a header holding more than one signature passes when one matches, as a rotation sends both
- Verified events are keyed by vendor, account, mode, destination, and the vendor's delivery id, kept 30 days, past every redelivery window read
- Delivery ids are the vendor's own where it sends one apart from its event id, as Shopify's `X-Shopify-Webhook-Id` beside `X-Shopify-Event-Id`, else its event id
- Distinct delivery ids stay distinct events, and repeats of a kept one answer 2xx and commit nothing
- Refused signatures answer 400 and count by vendor, and a derived rule fires on a rise
- Vendor events are `<vendor>.events([...], { connect })`, named by the vendor's own event types (`v1.invoice.paid`)
- Events older than their vendor's retrieval window (Stripe's 30 days) go to their queue's dead place
- Partner senders are `webhook({ scheme, ca })` under an app's `needs`, verified by the scheme `scheme` names
- Each partner's `v1` secret is generated by the engine, and its app hands it to its partner
- `v2a` partners choose this receiver's endpoint id, which they sign over and never send, and publish their `whpk_` key
- Both are pasted into the secret store under the request's key
- Their keys are a list the relay tries each of, so a partner's rotation holds its old key beside its new
- Senders stating `ca` take a host of their own, `hooks-<key>.<zone>`, requiring a client certificate from that CA at the proxy
- Traefik requires it by `RequireAndVerifyClientCert`, a TLS option bound to that host alone
- Traefik answers 421 to a request whose host differs from its connection's SNI where their TLS options differ
- Connections made to `hooks` so reach no `hooks-<key>` route
- Its entry points trust no forwarded header from a peer, so each `X-Forwarded-Tls-Client-Cert` a client sends is deleted, and `passTLSClientCert` sets one from the verified certificate alone

## [05]-[OUTBOUND]

Relay signs every webhook Zirbana sends by Standard Webhooks, with no second signer and no delivery server beside it:
- Each send `{ to, type, data }` is a row of its app's private `webhooks` queue, delivered to each endpoint of `to` whose types match
- Relay takes a send by committing its receipt, its matching endpoints, and one delivery per endpoint in `relay-main` in one transaction, then completes it
- Receipts stay unique by send id for the queue's `retention`, so a send taken again after a crash commits nothing, whatever its deliveries' state
- Endpoints made after a send's receipt take none of its deliveries, and a resend through the management API is a delivery of its own id
- Deliveries are partitioned by endpoint, so an endpoint's `rate` is its partition's rate and one endpoint's backlog delays no other's
- Headers are `webhook-id` (the send's id), `webhook-timestamp` in Unix seconds, and `webhook-signature` as `v1,<base64>` over `id.timestamp.body`
- Each endpoint's secret is 32 random bytes as `whsec_` and base64, drawn by the relay and answered once at the endpoint's creation
- Rotation keeps both secrets 24 hours, each attempt signed by both, then retires the old one
- Retries follow Standard Webhooks' example delays between attempts: 5 s, 5 m, 30 m, 2 h, 5 h, 10 h, 14 h, 20 h, and 24 h
- Any 2xx is delivered, a 3xx and every other answer a failure, and a 410 disables its endpoint
- Answers 429, 502, 503, and 504 hold their endpoint until its `retry-after`
- Paused endpoints pause their partition, and their deliveries wait until resumed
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

| [INDEX] | [INTEGRATION]     | [RECOVERY]                                                                                                         |
| :-----: | :---------------- | :----------------------------------------------------------------------------------------------------------------- |
|  [01]   | Outbound sends    | Completions sit in each app's database, and a lost vendor id is asked again under its key within its lifetime      |
|  [02]   | Stripe events     | `GET /v2/core/events` per account from the restore point's time, up to 30 days back, each id absent accepted       |
|  [03]   | Other vendors     | Each vendor's own delivery list (Resend's `webhooks/list-events`, GitHub's hook deliveries) read from that point   |
|  [04]   | Directory events  | Reader's kept point is restored with the instance, so it reads again from that point                               |
|  [05]   | Mail outcomes     | Resend's `GET /emails/{id}` reads each sent message's state                                                        |
|  [06]   | Received mail     | Resend's `GET /emails/receiving` lists mail its plan keeps 30 days, each id absent from the record accepted        |
|  [07]   | SMS outcomes      | `GetPaginatedMdrs` of the environment's number from that point, matched to sends by recipient and time             |
|  [08]   | Received texts    | Lost where Telnyx's webhook already answered, which the restore's plan states                                      |
|  [09]   | Gone tokens       | Learned again at the next send to each, which its push service answers 404 or 410 again                            |
|  [10]   | Webhook attempts  | Sends each app finished after the restore point, kept for its `retention`, taken again, receipts merging kept ones |
|  [11]   | Metered usage     | Gateway sends each usage row of `gateway-main` past the restore point again under its identifier                   |
|  [12]   | Alert issues      | Open issues listed by their label, each holding its group's key in a body marker, rebuild the map                  |
|  [13]   | Bakes and windows | Each apply and `maintain-<environment>` run sends every bake and window its state records waiting, keys merging    |
|  [14]   | Audit events      | Audit jobs each app finished after that point taken again, and the restore act sends each engine record past it    |

- Handlers can see a recovered event twice, as every queue allows
- Stripe events list the calling account's own alone, so under `connect` the relay lists connected accounts by `GetAccounts` and reads each under `Stripe-Context`, with at most 20 `types` a call
- Stripe can make more than one Event object of one change, sharing `related_object` id and `type`, and handlers see each, as every queue allows repeats
- SMS sends whose recipient took 2 texts in one span match no record alone, and stay unresolved
- Audit events taken again can sit in 2 segments, each holding its send id, by which a reader drops the repeat
- Sends whose vendor id was lost past their key's lifetime stay unresolved, and the restore's plan names each
- Restores of an app's own database roll back its sends' completions with their causes, so a send completed after the restore point goes again
- Each such restore's plan states those sends

## [07]-[SHARING]

Where integrations share a server, a limit, or a failure:

| [INDEX] | [SHARING]                                       | [BOUND]                                         | [HOLDS]                         |
| :-----: | :---------------------------------------------- | :---------------------------------------------- | :------------------------------ |
|  [01]   | Every app's events in the relay's database      | Retention per queue, a rule on days left        | In part: sends sit in each app  |
|  [02]   | Every integration in one relay process          | Concurrency per integration                     | In part: a crash stops all      |
|  [03]   | Every app's mail on one Resend account          | Resend's 10 requests a second per team          | No: one app's burst spends it   |
|  [04]   | Environments on one Stripe account, mode        | Refused at planning                             | Yes                             |
|  [05]   | Every sender on one Firebase project            | Kept under FCM's quota from its 429 answers     | No: staging spends production's |
|  [06]   | Customers' endpoints of one app                 | Rate and pause per endpoint                     | Yes                             |
|  [07]   | Every environment's texts on one Telnyx account | Account's 50 texts a second, a queue per number | No: one burst queues another's  |
|  [08]   | Every duty on one GitHub App installation       | Installation's rate limit, `retry-after`        | In part: dispatches lease first |

## [08]-[DUTIES]

Runtime acts other subjects give the relay, each a durable run of its own queue in `relay-main`, so a restart of the relay loses none:

| [INDEX] | [DUTY]              | [TRIGGER]                                    | [CALL]                                                           |
| :-----: | :------------------ | :------------------------------------------- | :--------------------------------------------------------------- |
|  [01]   | Release at bake end | Bake's timeout, its alert history clean      | `repository_dispatch` of `release-<environment>`                 |
|  [02]   | Rollback in a bake  | Alert of its process, a new instance or none | `workflow_dispatch` of the workflow, `environment` and `release` |
|  [03]   | Release at a window | Window hour of a waiting step                | `repository_dispatch` of `release-<environment>`                 |
|  [04]   | Workflow enabled    | Daily, in a public repository                | `PUT .../actions/workflows/{id}/enable`                          |
|  [05]   | Alert issues        | Alertmanager notification                    | Issue opened, commented, closed, or reopened                     |
|  [06]   | Audit segments      | Each hour                                    | Segment sealed, then `PutObject` of each one not yet written     |
|  [07]   | Directory events    | Each second                                  | Zitadel's `ListEvents`                                           |
|  [08]   | Meter events        | Each usage row the gateway sends             | Live meter event stream, `PostV2BillingMeterEvents` in a sandbox |
|  [09]   | Deployment status   | Each minute, per open deployment and group   | Status statistics, a late device's `Create Deployment`           |

### [08.1]-[GITHUB]

- Relay holds the backend's GitHub App id and key in its credentials, and makes an installation token through GitHub's generated client
- Its call to `POST /app/installations/{id}/access_tokens` is signed by a JWT of `jsonwebtoken` under the App's key, and answers a token and its `expires_at`, an hour on
- Relay makes the next token 10 minutes before that `expires_at`, so no call meets an expired one
- Release dispatches take the App's `contents: write`, rollback dispatches and workflow enables its `actions: write`, and issues its `issues: write`
- Every GitHub call is a job of the relay's `github` queue, retried with backoff and GitHub's `retry-after`, so an outage of GitHub delays every call and loses none
- Dispatches send at priority 1 and issue calls at 2, so an alert storm delays no release
- Event types stay under GitHub's 100 characters, since an environment's name holds 63 at most, and `client_payload` holds `{ release }` alone
- Issues hold their group's key in a body marker and the `zirbana-alert` label, since GitHub takes no idempotency key on a create
- Creates whose answer was lost list open issues by that label before they open one, so a group holds one issue

### [08.2]-[RELEASES]

Bakes and windows reach the relay as sends, so the relay reads no state:
- Applies ending before a bake send `{ environment, release, instances, until }` into the relay's `releases` queue, keyed `<environment>/<release>`
- Applies ending before a window step send the same message at the window's hour, with no instance
- Engine sends through `zirbana.send` on its connection to `relay-main`, as any sender does
- Each apply and each `maintain-<environment>` run sends again every bake and window step its state records waiting
- Sends lost after the state write, or to a restore, are so made again
- Second runs of one bake dispatch what the first did, which the release job's own check makes change nothing
- Relay's run records the bake by `ctx.step`, then waits on `<environment>/<release>` with a timeout reaching `until`, and a run whose `until` has passed dispatches at once
- Alerts reaching the relay whose `service.instance.id` names an instance of a recorded bake, or that name its process and no instance, emit that event
- At the timeout the relay reads the evaluator's `ALERTS` series over the bake's whole interval, written by vmalert and a hosted ruler
- Rules of the process that fired in that interval naming a new instance or none dispatch `rollback`, as an evaluator not answering does
- Notifications only end a wait early, since Alertmanager groups, inhibits, and drops an alert resolved inside its `group_wait`
- Events dispatch `rollback` with the bake's environment and release, and the timeout dispatches `release-<environment>`, which resumes the waiting operations
- Dispatches of a release a later one replaced change nothing, since the release job's superseded check refuses it, and the rollback job's the same
- Argo Rollouts holds the same form: analysis during a pause, a failing metric aborting the rollout, and its end promoting it

### [08.3]-[WORKFLOWS]

- GitHub disables a public repository's scheduled workflows after 60 days with no activity, and a private repository's never
- In a public repository a daily relay schedule reads each workflow of the definition's file, and enables each in state `disabled_inactivity`
- GitHub delays and drops scheduled runs under load, and an outage stops the relay's pass, so no bound holds on runs missed before a pass
- Each pass enables every workflow found disabled

### [08.4]-[AUDIT]

- Relay is the one worker of each app's `audit` queue
- Engine keeps each act's record in state, and sends each record not yet marked sent into the relay's own `audit` queue once `relay-main` answers
- Acts before the relay's creation or during its outage so enter at a later act, each record marked sent at its queue's commit
- Each event a run takes enters the relay's `audit` table keyed by its send id with its acceptance time, then its job completes, so a repeat inserts nothing
- Directory events of sign-ins, grants, and changes enter the same table from the directory reader
- Each hour a schedule seals every unsealed row its transaction sees into one segment, recording its id, its ordered rows, and their SHA-256
- Rows order by acceptance time, then send id
- Rows committing after that transaction enter the next segment, so a row committing late is never skipped
- It writes each sealed segment not yet written as `audit/<yyyy>/<mm>/<dd>/<hh>-<segment>.jsonl`, the hour its sealing's
- Segments an outage held are so written at its end
- Objects are written under `If-None-Match: *` into the environment's audit bucket through `aws-sdk-s3`, by a key holding `PutObject` and `GetObject` on that bucket and no delete
- Reruns after a crash build the same bytes from the segment's rows, and a refused write whose object reads back with that SHA-256 counts as written
- Rows leave the table once their segment's checksum reads back by `HeadObject`, which needs `GetObject`, and their OTLP log record reached the Collector
- CloudTrail holds the same form: log files delivered at intervals and digest files to verify them, where the bucket's own lock keeps each object

### [08.5]-[DIRECTORY_EVENTS]

- Relay's directory reader reads Zitadel's `ListEvents` each second, ascending, from one microsecond before the creation date it keeps
- `ListEvents` takes events strictly after its `from`, so that microsecond holds the kept date's own events
- It drops each event at that date whose aggregate id and sequence it already took, since `ListEvents` exposes no global position
- Zitadel drains its writers in progress before it answers, so no event commits behind a date the reader kept
- Each event enters every subscribing `<key>.events` queue through the outbox, and the audit table, in the transaction that raises the kept point
