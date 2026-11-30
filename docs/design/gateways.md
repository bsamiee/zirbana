# [GATEWAYS]

Programs and parts standing between callers and an environment's apps: the API gateway checking keys a company issues, the inference gateway between apps and model providers, and device ingress over MQTT.

## [01]-[GATEWAY]

API and inference gateways are one program of the engine's, crate `gateway` of `integrations`, run by the engine binary as `zirbana gateway`:
- Under `scheduling: 'machine'` it is a daemon on every machine whose proxy serves a gated route or a `models()` request, from its engine copy
- Under `'cluster'` it is a DaemonSet beside the proxy on each node
- Proxies call their own machine's gateway, so a gated request crosses no second machine
- Failure of one machine's gateway fails that machine's gated requests alone, which every other machine's proxy still serves
- Its database is PostgreSQL instance `gateway-main` of its own, holding keys by hash, budgets, and usage not yet sent
- Counters of limits and budgets sit in the environment's cache server under a prefix of their own, so every machine's gateway counts one limit
- `gateway` reads `document`, `worker` for usage sends, the `clients` packages of model vendors, and `governor` for each provider's stated rate
- Each machine's gateway serves at loopback for its proxy and on the tailnet for apps, never at a public host of its own

## [02]-[API_KEYS]

`keys({ limit })` under `needs` makes an app the issuer of API keys for its own customers:
- Its record holds `URL` and `TOKEN` of the gateway's management API, which creates, lists, limits, and revokes keys per `owner`
- `owner` of a key is the app's customer, its tenant
- Created keys are answered once as `zk_` and 32 random bytes in base64, and the gateway keeps their SHA-256 alone
- `keys: true` on a process gates every route to it: its proxy asks its machine's gateway before forwarding, by Traefik's forward authentication
- Gated requests carry the key as `Authorization: Bearer`, and an absent, revoked, or unknown key is answered 401 with no call reaching the app
- Passed requests reach the app with `Zirbana-Key-Owner` and `Zirbana-Key-Id` set and the key removed, so app code reads its customer and never a key
- `limit` is `{ requests, per }`, each key's default, which a key's own limit replaces, counted by GCRA across every machine
- Requests past a key's limit are answered 429 with `Retry-After`, and the app is never called
- Usage is counted per key and minute and sent as events into the app's `<key>.events` queue, so metered billing reads usage in its own transaction
- Processes stating `keys: true` in an app holding no `keys()` request are refused at check

## [03]-[INFERENCE]

`models([...])` under `needs` lists models an app calls, each a vendor module's value (`anthropic.model('<id>')`) or a serving instance on a GPU machine:
- Its record holds `URL` and `KEY`, a key of this app's own at the inference gateway, and no provider's credential
- Gateway serves each provider's own API under `<URL>/<vendor>`, forwarding each request unchanged but for its provider's credential
- App code calls each provider through that provider's own SDK with its base URL set to the gateway
- No request is translated between providers' APIs, since Anthropic states its OpenAI-shaped layer is no production contract
- `fallback` lists models of one API, ordered by each provider's recent health, and a failed or throttled call goes to the next one
- Fallback lists mixing APIs are refused at check, naming each model's API
- `budget` is a spend per day, counted from each answer's reported usage at its provider's dated prices, and a call past it is answered 429
- Each call's model, tokens, cost, duration, and outcome are OTLP metrics and spans of the gateway, under its app's `service.name`
- Cost per key and time to first token are then instruments every condition reads
- Provider credentials are each vendor module's key, made or pasted as its matrix row states, and held by the gateway alone
- Self-hosted serving answers OpenAI's API (vLLM, SGLang), so a serving instance shares a fallback list with OpenAI-shaped providers

## [04]-[MQTT]

`mqtt()` under `needs` asks for its environment's broker, served by Eclipse Mosquitto, the category's default member:
- Its record holds `HOST`, `PORT`, `USER`, `PASSWORD`, and `TLS` of a backend client
- Backend clients read devices' topics through MQTT 5 shared subscriptions, so each replica of a consumer takes its share
- Devices reach the broker at route `mqtt.<zone>` on 8883, a `{ tcp }` route passed through by name to the broker, which ends TLS itself
- Broker holds the engine's certificate for its host and requires a client certificate from the environment's device authority
- Each certificate's common name is its device's username, through `use_identity_as_username`
- Each device publishes and subscribes under `devices/<name>/#` alone, an ACL the engine writes, and a backend client reads every device's topics
- Broker's persistence sits on a volume of its own, each stateful instance's way
- Under `'cluster'` the broker stays one server on one node, as each telemetry store does, since a clustered broker is a member choice of its own
- Telemetry streams of devices are app data, which a consumer writes into a stream or an analytical store it requests
- Observation keeps the broker's own health
