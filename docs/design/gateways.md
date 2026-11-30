# [GATEWAYS]

Programs and parts standing between callers and an environment's apps: the API gateway checking keys a company issues, metering their usage, and limiting every route, the inference gateway between apps and model providers, device ingress over MQTT, and over-the-air updates.

## [01]-[GATEWAY]

API and inference gateways are one program of the engine's, crate `gateway` of `integrations`, run by the engine binary as `zirbana gateway`:
- Under `scheduling: 'machine'` it is a daemon on every machine whose proxy serves a gated or limited route or an `inference()` request, from its engine copy
- Under `'cluster'` it is a DaemonSet beside the proxy on each node
- Proxies call their own machine's gateway, so a gated request crosses no second machine
- Failure of one machine's gateway fails that machine's gated and limited requests alone, which every other machine's proxy still serves
- Its database is PostgreSQL instance `gateway-main` of its own, holding keys by hash, each budget's spend and reservations, and usage not yet sent
- Rate counters sit in `gateway-key-value`, a Valkey server of its own under `noeviction`, so every machine's gateway counts one limit and none is evicted
- Keys, routes, and models take separate key prefixes there, each counter expiring after its period
- Counter writes refused or unreachable pass their request and fire a derived rule, so a full or absent counter server limits nothing in silence
- Budgets are rows of `gateway-main`, since a spend a crash forgets lets a day's calls past it
- `gateway` reads `document`, `worker` for usage sends, the `clients` packages of model vendors, and `governor` for each provider's stated rate
- Each machine's gateway serves at loopback for its proxy and on the tailnet for apps, never at a public host of its own

## [02]-[API_KEYS]

`keys({ limit, meter })` under `needs` makes an app the issuer of API keys for its own customers:
- Its record holds `URL` and `TOKEN` of the gateway's management API, which creates, lists, limits, and revokes keys per `owner`
- `owner` of a key is the app's customer, its tenant
- Created keys are answered once as `zk_` and 32 random bytes in base64, and the gateway keeps their SHA-256 alone
- `keys: true` on a process gates every route to it: its proxy asks its machine's gateway before forwarding, by Traefik's `forwardAuth` or nginx's `auth_request`
- Gated requests carry the key as `Authorization: Bearer`, and an absent, revoked, or unknown key is answered 401 with no call reaching the app
- Passed requests reach the app with `Zirbana-Key-Owner` and `Zirbana-Key-Id` set and the key removed, so app code reads its customer and never a key
- `limit` is `{ requests, per }`, each key's default, which a key's own limit replaces, counted by GCRA across every machine
- Requests past a key's limit are answered 429 with `Retry-After`, and the app is never called
- Usage is counted per key and minute and sent as events into the app's `<key>.events` queue, so metered billing reads usage in its own transaction
- Processes stating `keys: true` in an app holding no `keys()` request are refused at check

## [03]-[METERED_USAGE]

`meter: stripe.meter('<event name>')` of `keys` also bills each key's usage through a Stripe meter, so a developer platform writes no usage export:

```typescript
api: keys({ limit: { requests: 100, per: '1s' }, meter: stripe.meter('api_requests') }),
```

- Each key's `owner` is then its Stripe customer's `cus_` id, since Stripe maps a meter event to a customer by that id alone
- Keys created under another `owner` are refused by the management API, naming the meter
- Usage still enters the app's `<key>.events`, and the meter is a second reader of the same per-key, per-minute counts

Meter of a request, a resource of its environment's unit:
- Engine makes it by `PostBillingMeters` under an `Idempotency-Key`: its `event_name`, aggregation `sum`, and a customer mapping by payload key
- Its `display_name` is the request's address, Stripe's meter holding no `metadata` for a mark
- `event_name`, aggregation, mapping, and value settings are create-only, so a changed `event_name` makes another meter
- Stripe deletes no meter, so a removed request or a replaced meter is deactivated by `PostBillingMetersIdDeactivate`
- Requests naming a deactivated meter's `event_name` again reactivates it by `PostBillingMetersIdReactivate`, found by `GetBillingMeters`
- Environments on one Stripe account and mode are refused as for every Stripe resource, and each environment but production holds a sandbox

Meter events:
- Gateway sends each key's minute of usage into the relay's `meters` queue in `relay-main`, partitioned by customer
- Relay sends them on Stripe's meter event stream, a session of `PostV2BillingMeterEventSession` lasting 15 minutes, by `PostV2BillingMeterEventStream`
- Each event's `identifier` is `<key id>/<minute>`, which Stripe keeps unique 24 hours, so a repeat inside them counts once
- Partitions hold one event in flight per customer, since Stripe takes one concurrent event per customer and meter
- Sends pace under Stripe's 1,000 events a second per account and 10,000 stream requests a second in live mode
- Stripe takes events from 35 days back to 5 minutes ahead, so usage the relay could not send within 35 days goes dead, naming its customer and minute
- After a restore, events past their identifier's 24 hours are checked by `GetBillingMetersIdEventSummaries` against the queue's totals per customer
- Missing minutes go again under their identifiers, and a repeat counted twice is cancelled by `PostV2BillingMeterEventAdjustments`
- Stripe points new usage billing at Metronome, a hosted product outside Connect and the Dashboard, and meters stay the one form it supports
- OpenMeter and Lago meter the same per-customer counts, and each needs a server or a vendor the gateway already holds the counts for

## [04]-[ROUTE_LIMITS]

`limit` of a route is counted by the same gateway, as Envoy's proxies ask its global rate limit service:
- Each limited route's proxy asks its machine's gateway before forwarding, by `forwardAuth` or `auth_request`, keyed by route and client address
- Counts are GCRA across every machine in `gateway-key-value`, and a request past the limit is answered 429 with `Retry-After`
- One form serves both proxy members, where Traefik's own Redis limiter answers 500 to every limited request when its server fails

## [05]-[INFERENCE]

`inference([...])` under `needs` lists models an app calls, each a vendor module's value (`anthropic.model('<id>')`) or a serving instance on a GPU machine:
- Its record holds `URL` and `KEY`, a key of this app's own at the inference gateway, and no provider's credential
- Gateway serves each provider's own API under `<URL>/<vendor>`, forwarding each request unchanged but for its provider's credential and, on a fallback, its `model`
- App code calls each provider through that provider's own SDK with its base URL set to the gateway
- No request is translated between providers' APIs, since Anthropic states its OpenAI-shaped layer is no production contract
- `fallback` lists models of one API, ordered by each provider's recent health, and a failed or throttled call goes to the next one
- Fallbacks happen before the first byte of an answer reaches the app, and the answer names the model that served it, as each provider states it
- Fallback lists mixing APIs are refused at check, naming each model's API
- `budget` is a spend per day, and a call whose reservation passes what is left is answered 429 with no call reaching a provider
- Each call reserves its most cost before dispatch: its body's bytes as input tokens, since a token holds at least one byte, and its `max_tokens` as output
- Its answer's reported usage at its provider's dated prices then replaces the reservation, so concurrent calls never pass a budget together
- Each call's model, tokens, cost, duration, and outcome are OTLP metrics and spans of the gateway, under its app's `service.name`
- Cost per key and time to first token are then instruments every condition reads
- Provider credentials sit with the gateway alone, made where a vendor's API makes a scoped key (OpenAI, OpenRouter), else pasted (Anthropic)
- Self-hosted serving answers OpenAI's API (vLLM, SGLang), so a serving instance shares a fallback list with OpenAI-shaped providers

## [06]-[MQTT]

`mqtt()` under `needs` asks for its environment's broker, served by Eclipse Mosquitto, the category's default member:
- Its record holds `HOST`, `PORT`, `USER`, `PASSWORD`, and `TLS` of a backend client
- Backend clients read devices' topics through MQTT 5 shared subscriptions, so each replica of a consumer takes its share
- Devices reach the broker at route `mqtt.<zone>` on 8883, a `{ tcp }` route passed through by name to the broker, which ends TLS itself
- Broker holds the engine's certificate for its host and requires a client certificate from the environment's device authority
- Each certificate's common name is its device's username, through `use_identity_as_username`
- Broker reads step-ca's CRL as its `crlfile`, reloaded by `SIGHUP` each minute, so a revoked device's next connection is refused
- Each device publishes and subscribes under `devices/<name>/#` alone, an ACL the engine writes, and a backend client reads every device's topics
- Broker's persistence sits on a volume of its own, each stateful instance's way
- Under `'cluster'` the broker stays one server on one node, as each telemetry store does, since a clustered broker is a member choice of its own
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
- `TENANT_TOKEN` is empty text on the self-hosted form, which serves one tenant
- Devices reach Mender at route `updates.<zone>` over HTTPS, the self-hosted server's artifacts at a bucket of its own at the backend's object storage form
- Mender's server is Apache-2.0 and hosted Mender serves its paths, so one client and one interface serve both forms

Devices:
- App code preauthorizes each device it enrolls by `DeviceAuth Management Preauthorize`, its identity and public key, accepted at its first request
- It places each device in one static group by `Add Devices to Group`, a device holding one static group at a time
- Dynamic groups, multi-phase rollouts, and acceptance by client certificate are Enterprise features on both forms, so no field states one

Deployments, each a resource of its environment's unit:
- `deployment(file(path), { group })` names a Mender artifact a consumer's build writes, read from the folder of the definition file that states it
- Engine signs it by `mender-artifact` under the environment's artifact key, generated once and never rotated, since every device holds its public half
- Artifacts upload by `Upload Artifact`, at most 10 GiB, a larger file refused at planning, and a repeat answering 409 is found by name and device type
- Each deployment is made by `Create Deployment for a Group of Devices`, every field create-only, so a changed artifact or group makes another
- Unfinished deployments of the same group are aborted first by `Abort Deployment`, so one group holds one rollout
- Mender deletes no deployment, so a removed row leaves its record, and the plan prints each finished one once
- Mender's client installs into the inactive partition and rolls back a boot or commit that fails, so a device keeps a running image under any failure
- Relay reads each unfinished deployment's `Deployment Status Statistics` each minute as metrics, and a derived rule fires on a failed device

Forms:
- Self-hosted Mender is the default: its open-source server, one tenant, its services behind its own Traefik as Mender's compose runs them
- Its MongoDB and NATS JetStream server are instances of its own, each one server on one node under `'cluster'`, backed up as stateful ones are
- Artifacts sit in a bucket of its own at the backend's object storage form, since Mender requires S3-compatible storage
- Mender's Redis serves Enterprise alone, so the self-hosted form runs none
- Hosted Mender's sign-up is a person's, since it asks a reCAPTCHA and a region chosen once, and that person pastes a first token into the store
- Engine makes each app's token by `Create Personal Access Token`, at most a year, made again before its end, and a plan change revokes every token
- Hosted plans cap accepted devices, which `plan` prints against the count each environment holds
- Moves between forms deploy one configuration artifact on the old form, setting each device's `ServerURL` and tenant token, after preauthorizing it on the new
- Each device moves at its next poll, and the old form stays until its last device moved, which the plan derives and shows
- Eclipse hawkBit takes no form, since it holds no device client, where Mender's installs, verifies, and rolls back
