# [GATEWAYS]

Programs and parts standing between callers and an environment's apps: the API gateway checking keys a company issues, metering their usage, and limiting every route, the inference gateway between apps and model providers, device ingress over MQTT, and over-the-air updates.

## [01]-[GATEWAY]

API and inference gateways are one program of the engine's, crate `gateway` of `integrations`, run by the engine binary as `zirbana gateway`:
- Under `scheduling: 'machine'` it is a daemon, from its engine copy, on every machine whose proxy serves a gated or limited route
- It runs too on each machine running a process of an app holding `inference()`
- It runs on every machine of an environment holding a signed bucket or one the S3 front serves
- Under `'cluster'` it is a DaemonSet on each node
- Under `local` it runs as a development part of the session at loopback, as the relay does
- Proxies call their own machine's gateway, so a gated request crosses no second machine
- Failure of one machine's gateway fails that machine's gated and limited requests alone, which every other machine's proxy still serves
- Its database is PostgreSQL instance `gateway-main` of its own, holding keys by hash, each budget's spend and reservations, and each key's usage per minute
- Key, model, and usage counters sit in `gateway-key-value`, a Valkey server of its own under `noeviction`, so every machine's gateway counts one limit and none is evicted
- Route counters, keyed by a client address an attacker chooses, sit in `gateway-routes`, a Valkey server of their own under `volatile-ttl`
- Floods of addresses so fill no server a key's limit or usage counts in
- Evictions there drop the counters nearest their end first and fire a derived rule
- Each counter expires after its period, and keys and models take separate key prefixes
- Counter writes refused or unreachable pass their request and fire a derived rule, so a full or absent counter server limits nothing in silence
- Budgets are rows of `gateway-main`, since a spend a crash forgets lets a day's calls past it
- `gateway` reads `document`, `worker` for usage sends, the `clients` packages of model vendors, and `governor` for each provider's stated rate
- Each machine's gateway serves at loopback for its proxy and on the tailnet for apps, never at a public host of its own

## [02]-[API_KEYS]

`keys({ limit, meter })` under `needs` makes an app the issuer of API keys for its own customers:
- Its record holds `URL` and `TOKEN` of the gateway's management API, which creates, lists, limits, and revokes keys per `owner`
- `owner` of a key is the app's customer, its tenant
- Created keys are answered once as `zk_` and 32 random bytes in base64, and the gateway keeps their SHA-256 alone
- `keys: true` on a process gates every route to it: its proxy asks its machine's gateway before forwarding, by Traefik's `forwardAuth`
- `forwardAuth` returns any answer but a 2xx to the caller whole, its status and headers kept
- Gated requests carry the key as `Authorization: Bearer`, and an absent, revoked, or unknown key is answered 401 with no call reaching the app
- Passed requests reach the app with `Zirbana-Key-Owner` and `Zirbana-Key-Id` set and the key removed, so app code reads its customer and never a key
- `limit` is `{ requests, per }`, each key's default, which a key's own limit replaces, counted by GCRA across every machine
- Requests past a key's limit are answered 429 with `Retry-After`, and the app is never called
- Usage counts per key and minute by Valkey's own clock, inside the function call checking the key's limit before forwarding
- Every machine so counts one minute under one clock, and a minute takes no count once it ends
- Each minute a schedule of the gateway, enqueued once at any replica count, writes the minute before into `gateway-main` as one row per key
- Each row's event enters the app's `<key>.events` queue in that transaction
- Metered billing so reads usage in its own transaction, and a minute's row, unique by key and minute, is written once
- Processes stating `keys: true` in an app holding no `keys()` request are refused at check

## [03]-[METERED_USAGE]

`meter: stripe.meter('<event name>')` of `keys` also records each key's usage on a Stripe meter, so a developer platform writes no usage export:

```typescript
api: keys({ limit: { requests: 100, per: '1s' }, meter: stripe.meter('api_requests') }),
```

- Each key's `owner` is then its Stripe customer's `cus_` id, since Stripe maps a meter event to a customer by that id alone
- Keys created under another `owner` are refused by the management API, naming the meter
- Usage still enters the app's `<key>.events`, and the meter event of each minute's row is sent in the same transaction as its app event
- Meters record usage and bill nobody: a price naming the meter, which the company makes in Stripe, and a subscription holding it invoice

Meter of a request, a resource of its environment's unit:
- Engine makes it by `PostBillingMeters` under an `Idempotency-Key`: its `event_name`, aggregation `sum`, and a customer mapping by payload key
- Its `display_name` is the request's address, Stripe's meter holding no `metadata` for a mark, and `display_name` is the one field Stripe changes after create
- Stripe holds one meter per `event_name` in an account and mode, so 2 requests of one environment naming one `event_name` are refused at check, naming both
- `event_name` holds at most 100 characters and `display_name` 250, and a longer `event_name` is refused at check
- `event_name`, aggregation, mapping, and value settings are create-only, so a changed `event_name` makes another meter
- Stripe deletes no meter, so a removed request or a replaced meter is deactivated by `PostBillingMetersIdDeactivate` once its last minute is sent
- Deactivated meters refuse new events and attach to no new price, so `plan` prints each price still naming a meter it deactivates
- Requests naming a deactivated meter's `event_name` again reactivates it by `PostBillingMetersIdReactivate`, found by `GetBillingMeters`
- Environments on one Stripe account and mode are refused as for every Stripe resource, and each environment but production holds a sandbox

Meter events:
- Gateway sends each key's minute of usage into the relay's `meters` queue in `relay-main`, partitioned by customer
- In live mode the relay sends them on Stripe's meter event stream, a session of `PostV2BillingMeterEventSession` lasting 15 minutes, by `PostV2BillingMeterEventStream`, which serves live mode alone
- In a sandbox it sends each by `PostV2BillingMeterEvents`, which validates each event before it answers
- Each event's `identifier` is `<key id>/<minute>`, which Stripe keeps unique 24 hours, so a repeat inside them counts once
- Partitions hold one event in flight per customer, since Stripe takes one concurrent event per customer and meter
- Sends pace under 10,000 stream requests a second in live mode, each of up to 100 events, and under a sandbox's 25 requests a second
- Streamed events are validated after Stripe answers, so the environment's Stripe destination takes `v1.billing.meter.error_report_triggered` and `v1.billing.meter.no_meter_found` for the relay
- Each such event fires a derived rule naming its meter, error code, and count
- Stripe takes events from 35 days back to 5 minutes ahead, so usage the relay could not send within 35 days goes dead, naming its customer and minute
- Usage rows of `gateway-main` are the record a restore of `relay-main` recovers from: the gateway sends each row past the restore point again, under its identifier
- Rows past their identifier's 24 hours are compared by hour with `GetBillingMetersIdEventSummaries` per customer
- Its totals trail received events, so a difference counts once 2 reads agree
- Hours Stripe holds below their rows take one event of the difference under identifier `<customer>/<hour>`
- Hours Stripe holds above their rows stay unresolved with an alert, since Stripe cancels within 24 hours of receipt and corrects no finalized invoice
- Stripe points new usage billing at Metronome, a hosted product outside Connect and the Dashboard, and meters stay the one form it supports
- OpenMeter and Lago meter the same per-customer counts, and each needs a server or a vendor the gateway already holds the counts for

## [04]-[ROUTE_LIMITS]

`limit` of a route is counted by the same gateway, as Envoy's proxies ask its global rate limit service:
- Each limited route's proxy asks its machine's gateway before forwarding, by `forwardAuth`, keyed by route and client address
- Counts are GCRA across every machine in `gateway-routes`, and a request past the limit is answered 429 with `Retry-After`, which `forwardAuth` returns to the caller whole
- Traefik's own Redis limiter answers 500 to every limited request when its server fails, so the gateway counts in its place

## [05]-[INFERENCE]

`inference([...])` under `needs` lists models an app calls, each a vendor module's value (`anthropic.model('<id>')`) or a serving instance on a GPU machine:
- Its record holds `URL` and `KEY`, a key of this app's own at the inference gateway, and no provider's credential
- Gateway serves each provider's own API under `<URL>/<vendor>`, forwarding each request unchanged but for its provider's credential
- It sets `stream_options.include_usage` on an OpenAI chat stream, and the model on a fallback
- OpenAI streams a chat answer's usage only under `include_usage`, as one last chunk of empty `choices` its SDK reads past
- App code calls each provider through that provider's own SDK with its base URL set to the gateway
- No request is translated between providers' APIs, since Anthropic states its OpenAI-shaped layer is no production contract
- `fallback` lists models of one API, ordered by each provider's recent health, and a failed or throttled call goes to the next one
- Fallbacks replace the model where its API holds it, in the body or at Gemini in the path
- They skip a model whose data lacks a modality or tool the call names
- Calls naming a provider's stored state (`previous_response_id`, a file id, a cached content name) take no fallback, since that state sits at one provider
- Fallbacks happen before the first byte of an answer reaches the app, and the answer names the model that served it, as each provider states it
- Fallback lists mixing APIs are refused at check, naming each model's API
- `budget` is a spend per day, and a call whose reservation passes what is left is answered 429 with no call reaching a provider
- Each call reserves its most cost before dispatch, at its model's dated prices, for every attempt it sends
- Input reserves the lesser of its body's bytes and the model's context window, since a text token holds at least one byte
- Input named by URL or file id, which its provider reads and bills as tokens, reserves the context window
- Input reserves at the highest price its request can bill, an Anthropic cache write's 2x where it marks one
- Output reserves the call's own cap (`max_tokens`, `max_completion_tokens`, `max_output_tokens`, `generationConfig.maxOutputTokens`), else the model's output limit
- Separately billed tools reserve their price per use up to the call's own cap (`max_tool_calls`, `max_uses`)
- Calls naming such a tool with no cap are answered 400, naming that field
- Its answer's reported usage at those prices then replaces the reservation, so concurrent calls never pass a budget together
- Streams ending with no usage keep their whole reservation as spent, since their provider bills what it produced
- Each call's model, tokens, cost, duration, and outcome are OTLP metrics and spans of the gateway, under its app's `service.name`
- Cost per key and time to first token are then instruments every condition reads
- Provider credentials sit with the gateway alone, made where a vendor's API makes a scoped key (OpenAI, OpenRouter, Gemini), else pasted
- Self-hosted serving answers OpenAI's API (vLLM, SGLang), so a serving instance shares a fallback list with OpenAI-shaped providers

## [06]-[MQTT]

`mqtt()` under `needs` asks for its environment's broker, served by Eclipse Mosquitto, the category's default member:
- Its record holds `HOST`, `PORT`, `USER`, `PASSWORD`, and `TLS` of a backend client
- Backend clients read devices' topics through MQTT 5 shared subscriptions, so each replica of a consumer takes its share
- Devices reach the broker at its derived host on 8883, `mqtt.<zone>` or `mqtt-<label>.<zone>`, a `{ tcp }` route passed through by name to the broker, which ends TLS itself
- That device listener holds the engine's certificate for its host and requires a client certificate from the environment's device authority
- Each certificate's common name is its device's username, through `use_identity_as_username`, which turns the password file off for that listener alone
- Backend clients reach a second listener on the private network, which the record's `PORT` and `TLS` name, checked against the broker's password file
- Broker reads step-ca's CRL as its `crlfile`, which step-ca writes again at each revocation under the `crl.enabled` and `crl.generateOnRevoke` the engine sets, both off by default
- `SIGHUP` each minute reloads it, so a revoked device's next connection is refused
- Each device publishes and subscribes under `devices/<name>/#` alone, an ACL the engine writes, and a backend client reads every device's topics
- Broker's persistence sits on a volume of its own, each stateful instance's way
- Under `'cluster'` the broker stays one server on one node, as each telemetry store does, since a clustered broker is a member choice of its own
- `plan` prints that a drain of its node stops it
- Telemetry streams of devices are app data, which a consumer writes into a stream or an analytical store it requests
- Observation keeps the broker's own health

## [07]-[OVER_THE_AIR_UPDATES]

`updates({ deployments })` under `needs` makes an app its environment's update service, served by Mender, the category's default member:

```typescript
fleet: updates({ deployments: [deployment(file('./firmware/gateway-2.4.mender'), { group: 'field' })] }),
```

| [INDEX] | [FORM]             | [RUNS]                                                                    |
| :-----: | :----------------- | :------------------------------------------------------------------------ |
|  [01]   | Self-hosted Mender | Mender server's services by digest, MongoDB 8.0, NATS JetStream, a bucket |
|  [02]   | `mender.hosted()`  | Hosted Mender at the region the environment's `residency` allows          |

- Its record holds `URL` and `TOKEN` of Mender's management API, `DEVICE_URL`, `TENANT_TOKEN`, and `ARTIFACT_KEY`, the key devices verify artifacts by
- `TENANT_TOKEN` is empty text on the self-hosted form, since tenants are an Enterprise feature its open-source server lacks
- Devices reach the self-hosted form at its derived host over HTTPS, `updates.<zone>` or `updates-<label>.<zone>`, and hosted Mender at its region's own host, `hosted.mender.io` or `eu.hosted.mender.io`, which `DEVICE_URL` names
- Mender's server is Apache-2.0 and hosted Mender serves its paths, so one client and one interface serve both forms

Devices:
- App code preauthorizes each device it enrolls by `DeviceAuth Management Preauthorize`, accepted at its first request
- Its identity is its device certificate's common name and its public key that certificate's, so one key pair serves the broker and Mender
- Revoking a device decommissions it at Mender by `DeviceAuth Management Decommission device` in the same act of app code, so a revoked device reaches neither
- It places each device in one static group by `Add Devices to Group`, a device holding one static group at a time, and a static group exists while it holds a device
- Dynamic groups, multi-phase rollouts, and acceptance by client certificate are Enterprise features on both forms, so no field states one

Deployments, each a resource of its environment's unit:
- `deployment(file(path), { group })` names a Mender artifact a consumer's build writes, read from the folder of the definition file that states it
- Each row is its group's wanted release, kept in state apart from Mender's records, so a group with no device holds its release and no deployment
- Engine signs each artifact by `mender-artifact` under the environment's artifact key, and records its SHA-256
- Devices skip an artifact whose name they already run, so a changed file under a name its group already took is refused at planning, naming the name
- Artifacts upload by `Upload Artifact`, at most 10 GiB, a larger file refused at planning
- Repeats answering 409 are adopted only where the stored artifact's file checksums match
- Each deployment is made by `Create Deployment for a Group of Devices`, named by its address and artifact digest, every field create-only, so a changed artifact or group makes another
- Mender fixes a static group's devices at a deployment's creation, so each minute the relay reads each group's devices
- Each device running another artifact and holding no unfinished deployment takes its group's wanted one by `Create Deployment`
- Unfinished deployments of the same group are aborted first by `Abort Deployment`, and the next starts once those report
- Devices mid-install at an abort finish, then roll back
- Mender deletes no deployment, so a removed row leaves its record, and the plan prints each finished one once
- Mender's client rolls back a failed boot or commit under a module supporting it (`rootfs-image`, `directory`, `single-file`), keeping a running image
- `plan` names each artifact of a module holding no rollback
- Relay reads each unfinished deployment's `Deployment Status Statistics` each minute as metrics, and a derived rule fires on a failed device
- Devices answering `noartifact`, which the group endpoint counts finished, count as failed, since the group's release reached none of them
- Hosted Mender's micro-tier devices take no signed artifact and 5 MiB at most, so Zirbana's signed artifacts serve its standard tier
- Mender refuses devices of 2 tiers in one group

Forms:
- Self-hosted Mender is the default: its open-source server, one tenant, its services behind its own Traefik as Mender's compose runs them
- Engine generates its device-auth and user-admin RSA keys, sealed into the unit's credentials, and makes its one user by `useradm create-user`
- Its MongoDB and NATS JetStream server are instances of its own, each one server on one node under `'cluster'`
- Its backup is a `mongodump` of its MongoDB beside the bucket's objects and its keys, restored together and tried as every stateful instance's
- NATS JetStream holds workflow jobs in flight alone, which a restore loses and its plan states
- Artifacts sit in a bucket of its own at the backend's object storage form, reached through the S3 API, and Azure Blob natively
- Its storage proxy serves each download at the server's own host, so devices reach no bucket and no bucket takes a public host
- Mender's Redis serves Enterprise alone, so the self-hosted form runs none
- Hosted Mender's sign-up is a person's, since it asks a reCAPTCHA and a region chosen once, and that person pastes a first token into the store
- Engine makes each app's token by `Create Personal Access Token`, at most a year, made again before its end
- Plan or add-on changes revoke every token, the pasted one among them, so the next apply refuses by name until a person pastes a new one
- Each app's token is then made again
- Hosted plans cap accepted devices per tier, which `plan` prints against the count each environment holds

Artifact keys and form moves change each device's `mender.conf` by a `single-file` artifact, whose update module every Mender client holds:
- Artifact keys rotate by `rotate`: one artifact adds the successor's public half to `ArtifactVerifyKeys`, which tries each key in order
- Signing moves to the successor once every device reports it, and a second artifact then drops the predecessor
- Moves between forms preauthorize each device on the new form, then deploy `Servers` listing the old form first and the new second
- Each server holds its tenant token there, which Mender's client from 6.1.0 reads
- Each device is then decommissioned on the old form, so its next request answers 4xx and its client tries the new, which accepts it
- Once a device reports to the new form, the new form deploys `Servers` listing itself alone
- Devices move at their next polls, and the old form stays until its last device moved, which the plan derives and shows
- Tenant tokens are hosted Mender's alone, read by `Get My TenantToken`
- Eclipse hawkBit takes no form, since it holds no device client, where Mender's installs, verifies, and rolls back
