# [INTEGRATIONS]

Webhooks in and out, mail, SMS, push, payment events, models, and notifications are integrations of the product, each one value of the definition, and no app verifies, retries, or holds a credential for one by hand.

## [01]-[CATEGORIES]

Each integration is a category an app requests, or a vendor module whose values a field of another kind takes:

| [INDEX] | [INTEGRATION]     | [FORM]        | [REQUEST]                         | [SERVED_BY]                                    |
| :-----: | :---------------- | :------------ | :-------------------------------- | :--------------------------------------------- |
|  [01]   | Vendor events     | Vendor module | `<vendor>.events([...])`          | Vendor's destination, the relay accepting      |
|  [02]   | Outbound webhooks | Category      | `webhooks({ events })`            | Relay, signing by Standard Webhooks            |
|  [03]   | Mail              | Category      | `mail({ from, events })`          | Mailpit by default, Stalwart, Resend           |
|  [04]   | Push              | Category      | `push({ apple, google, events })` | APNs, FCM, and Web Push, the relay sending     |
|  [05]   | SMS               | Category      | `sms({ events })`                 | Capture by default, Telnyx, the relay sending  |
|  [06]   | Models            | Category      | `inference([...])`                | Inference gateway, providers as vendor modules |
|  [07]   | Notifications     | Vendor module | `oncall` of an environment        | Each destination's vendor, the relay paging    |

Models are a category, since an app requests them and reads one interface whatever serves them: the inference gateway's address and a key of its own, with each provider a vendor module whose credential the gateway alone holds. Notifications are no category: one to a company's users is a send of mail or push, a step of a durable run where a channel waits on another, and one to its operators is an `oncall` destination, each a vendor module's value. A category of its own would hold no interface those lack.

- `events` of an integration request lists which of its category's events the app receives, as a queue at `<key>.events`
- That queue's link is field `events` of the key's record, as `EVENTS_STORE`, `EVENTS_URL`, `EVENTS_NAME`, and `EVENTS_TLS`, so no `needs` key is made for it
- Each such queue is homed in the app's database, with the relay's database its sender
- `<vendor>.events([...])` is the same concept for a vendor module, by the vendor's own names
- Integration requests take no credential, and an app reads its send link and what its category names alone

Messages a send link takes and events a queue holds, each plain JSON its category defines:

| [INDEX] | [OF]     | [SENT]                                                     | [EVENTS]                                                   |
| :-----: | :------- | :--------------------------------------------------------- | :--------------------------------------------------------- |
|  [01]   | Mail     | `to`, `subject`, `text`, `html`, `headers`, `attachments`  | `received`, `delivered`, `bounced`, `complained`, `failed` |
|  [02]   | Webhooks | `{ to, type, data }`, `to` the customer's tenant           | `failing`, `exhausted`, `disabled`, `recovered`            |
|  [03]   | Push     | `{ to, title, body, data, badge }`, `to` a typed recipient | `gone`                                                     |
|  [04]   | SMS      | `{ to, text }`, `to` a number in E.164                     | `delivered`, `failed`, `received`                          |

- Mail events name the send's id and key, received mail holds sender, recipient, subject, text, HTML, headers, and attachments
- Webhook events name `to`, the endpoint, and the send's id, and push's `gone` names its recipient
- Push recipients are `{ apns: <token> }`, `{ fcm: <token> }`, or `{ web: { endpoint, p256dh, auth } }`, a Push API subscription whole

## [02]-[VENDOR_EVENTS]

Vendor events are `<vendor>.events([...], { connect })`, by each vendor's own types:
- Engine makes one destination per vendor account and mode at `hooks.<zone>/<vendor>`, owned by the environment holding that credential
- Stripe's destination is a thin event destination, `events_from: ['@self', '@accounts']` under `connect`, its signing secret sealed by its `Create`
- Its record hands the vendor's credential as `API_KEY`, since Stripe makes no scoped key by API
- App's own SDK reads each thin event's object at its pinned version
- Environments on an account and mode another environment owns are refused at planning, naming the owner
- Each environment but production, and each person's `local`, holds a Stripe sandbox, which a person makes in the Dashboard, since the API makes none
- Changed event lists update the destination in place, and a changed account makes another

Under `local`, each person's events reach the session's relay with no public host of its own:
- Vendors publishing a forwarder have it run by the session as a development part, each vendor module naming it (`stripe listen`)
- GitHub's `cli/gh-webhook` extension serves one person per repository at a time, so GitHub's events reach `local` through the tailnet path below
- `stripe listen` runs under the person's sandbox key, forwarding to the session's relay, which verifies by the secret `stripe listen --print-secret` answers
- Vendors publishing none send to the relay of the backend's first environment with machines, at `hooks.<zone>/<vendor>/local-<person>`
- That relay verifies each event as its own, then delivers it over the tailnet to the session's relay at this computer's tailnet address
- `<person>` is this computer's tailnet node, so each person's destination is its own, made at that person's first `up` and removed by `zirbana delete`
- Backends with no environment holding machines take no such vendor's events under `local`, which `up` prints per request

## [03]-[OUTBOUND_WEBHOOKS]

`webhooks({ events })` is delivery to a backend's customers:
- Its send link is a private queue of its app, whose one worker is the relay
- Its record holds the send link, and `ENDPOINT` and `TOKEN` of the relay's management API, since customers' endpoints belong to the app
- That token is the one integration credential an app holds
- Sends of one key merge per queue as every send does, and the send's own id is `webhook-id`, so a customer's receiver deduplicates by it
- Endpoints, secrets, attempts, and resends are calls of the relay's management API from app code, never rows of the definition
- No hosted form exists, since a move between a delivery vendor and the relay would change every customer's signing secret or copy it into a vendor

## [04]-[MAIL]

`mail({ from, events })` is a private queue of its app whose one worker is the relay. `zirbana.send` writes a message in the sender's own transaction, and the relay leases each message and submits it through its member's own interface:

| [INDEX] | [MEMBER] | [SUBMITS_THROUGH]                                  | [EFFECT]                     |
| :-----: | :------- | :------------------------------------------------- | :--------------------------- |
|  [01]   | Mailpit  | `POST /api/v1/send`                                | Captures, the default member |
|  [02]   | Resend   | `POST /emails`, the send's id as `Idempotency-Key` | Delivers                     |
|  [03]   | Stalwart | SMTP submission over the private network           | Delivers                     |

- Mail requests give `STORE`, `URL`, `NAME`, `FROM`, and `TLS`, each queue homed on the PostgreSQL member as every queue is
- No app and no directory holds a mail credential or an SMTP value
- Each message's From is `<name> <<from>@<domain>>`, `<domain>` being its environment's mail domain
- Its name is the message's `fromName`, else the backend's `displayName`, else the environment's zone, else under `local` the backend's name
- `replyTo` lists addresses, and a message with none takes replies at its From, which its app owns where it lists `received`
- `headers` naming `From`, `Sender`, `Reply-To`, `To`, `Cc`, `Bcc`, `Subject`, `Date`, `Content-Type`, or `MIME-Version` are refused
- Messages or the relay state each of those headers
- Message whose `fromName`, `replyTo`, or `headers` breaks its rule goes to its queue's dead place, naming the field
- Relay writes every header through `mail-builder`, which quotes a name holding an RFC 5322 special and encodes one outside ASCII as RFC 2047 words
- Submissions to Stalwart go through `mail-send` over SMTP, so no message text is assembled by hand
- Directory mail is sent from `noreply@<domain>` under the same name, with no Reply-To
- Bare `mail()` is valid everywhere, and `local` captures every message
- Environments with machines and no `each` whose apps hold a `mail()` are refused at planning, naming each form that delivers, until `forms` names one
- Captured verification and reset mail of a directory lets no user verify an address or reset a password, which that refusal prevents
- DigitalOcean blocks port 587 on every Droplet and no machine vendor read blocks 443: members are reached over HTTPS or the private network
- SMTP retries in an app are retries by hand, which integrations refuse
- Resend's idempotency key holds 24 hours on `POST /emails` alone, so a submission asked again inside them answers its first id
- Submissions with no answer past those 24 hours stay unresolved, and the relay counts them with an alert in place of a second send

Directory mail reaches the relay through Zitadel's signed HTTP provider, which sends template data and retries a failure. The engine leaves the relay's one address out of `ZITADEL_HTTPCLIENT_DENYLIST`, and the relay renders each message's `templateData` into one template of the engine's.

## [05]-[MAIL_DOMAIN]

Each zone's mail domain is `mail.<zone>`, registered at the mail vendor by that zone's environment with no `label`:
- DKIM and `send.` records are written into the zone, and `_dmarc.mail` at `p=reject; adkim=s`, which RFC 9989 fits to a transactional domain
- MX is written once an app lists `received`, and the zone's apex is left as found
- Backend's mail form serves the zone's one environment with no `label`
- Every `label`ed or `each` environment takes the mail form its own `forms` names, else Mailpit
- Mail is the one category whose form is a sending identity: a domain, its reputation, its vendor's suppression list, and its account's limits
- Its messages reach people outside the company and are never recalled, so no environment inherits another's identity or spends its limits
- `label`ed environments other than an `each` one with machines name a sending form in their own `forms`
- `label`ed environments send from `mail-<label>.<zone>`, since a capture on their machines meets the refusal of a capturing form
- Copies of an `each` environment send and receive as `<from>+pr-<number>@<domain>` under every form, an RFC 5233 subaddress
- Sending keys are scoped to their domain and held by the relay alone

Received mail belongs to one app:
- Each address `<from>@mail.<zone>` belongs to the one app whose `mail()` holds that `from` and lists `received`
- Apps that claim one received address together are refused at check
- Mail to an address no app owns is counted and dropped
- Resend catches every address of a receiving domain and sends metadata alone, so the relay fetches body and attachments with a full-access key
- Attachments of up to 1 MiB enter the owner's queue inline
- Larger attachments go into a bucket of the relay's own at the backend's object storage form, copied at receipt, since Resend's links last an hour
- Each event holds the attachment's size and a link at the relay's private listener, its path signed by the relay's key with no expiry
- Relay answers each such link from the bucket while the object stays, so a link outlives no object and expires before none
- Objects stay while their event's job is held in its queue, which the relay's role reads, and leave with it

## [06]-[PUSH]

`push({ apple, google, events })` names APNs's topic and FCM's project, and Web Push needs no field:
- Its send link is a private queue of its app, whose one worker is the relay
- Engine makes one VAPID pair per push request for the backend's life, the same in every environment and region, given as `VAPID_PUBLIC_KEY`
- RFC 8292 has a push service refuse a message under a new pair, so the pair never rotates
- APNs takes a key per environment its restriction names, `APNS_TEAM_ID` beside each key and its id in the secret store, and FCM `FCM_SERVICE_ACCOUNT`
- Relay sends a token to APNs's production host first and records its host on a `BadDeviceToken` from the other
- Recipients of an environment whose key the store lacks are refused by name
- Each FCM project is kept under its quota from 429 answers and their `retry-after`, 60 seconds where absent
- Recipients answered 404 or 410 are recorded gone, later sends to them refused, and `gone` enters the app's `events`
- Web Push messages are encrypted by RFC 8291 to the subscription's `p256dh` and `auth` and signed by VAPID through `web-push-native`, which sends none
- Relay sends each such request through `reqwest`

## [07]-[SMS]

`sms({ events })` is a private queue of its app whose one worker is the relay, so a text commits with its cause, as Twilio's and Telnyx's own queues hold a message before a carrier takes it:

| [INDEX] | [FORM]         | [SENDS_THROUGH]                                           | [EFFECT]          |
| :-----: | :------------- | :-------------------------------------------------------- | :---------------- |
|  [01]   | Capture        | Relay's log records `zirbana.sms`, read by `zirbana logs` | Captures, default |
|  [02]   | `telnyx.sms()` | `SendMessage`, the send's id as `Idempotency-Key`         | Delivers          |

- SMS has no self-hosted form, since carriers alone deliver, so capture is its default as Mailpit is mail's
- Environments with machines and no `each` whose apps hold an `sms()` are refused at planning until `forms` names `telnyx.sms()`, as mail's are
- Copies of an `each` environment capture unless that environment's own `forms` names a delivering form, as mail's do
- Telnyx serves SMS since its send alone takes an idempotency key, where Twilio, AWS End User Messaging, Vonage, and Plivo take none
- Its record holds the send link and `FROM`, the environment's number in E.164

Sender of an environment, each a resource of its unit:
- Engine buys one number per environment by `CreateNumberOrder`, its `customer_reference` the environment's address, and `plan` prints its monthly price
- Orders are paid at create and hold no delete, so a lost answer is found by `customer_reference` and adopted, never ordered twice
- Each environment takes one messaging profile, named for it, whose `webhook_url` is the relay's `hooks.<zone>/telnyx`
- US numbers send off Telnyx's network only under a 10DLC campaign or a verified toll-free number, which `telnyx.sms({ registration })` states
- `registration` holds the brand and campaign fields `CreateBrandPost` and `PostCampaign` take, typed from Telnyx's spec, or a toll-free verification's
- Reviews take 5 business days to 2 weeks, so the plan prints a registration's state and sends wait in their queue until it passes
- People make Telnyx's API key, since Telnyx makes none by API, pasted into the secret store as `TELNYX_API_KEY`

Sends and outcomes:
- Relay leases each text and calls `SendMessage` with its send's id as `Idempotency-Key`, which Telnyx keeps 24 hours per organization, method, and path
- Lost answers are asked again under that key inside its 24 hours, then read by `GetMessage` within the 10 days Telnyx keeps a message
- Sends with no answer past both stay unresolved, counted with an alert, and never sent a second time
- Each message's `webhook_url` holds its send's id in its query, so each status event names its send
- Status events are Ed25519 over `timestamp|body`, verified as every inbound event, and `delivered` and `delivery_failed`, as `failed`, enter the app's `events`
- Texts to the number enter the `received` events of the one app of its environment whose `sms()` lists `received`, and more than one such app is refused at check
- Telnyx answers 429 past a number's throughput, which holds that number's sends until its `retry-after`

Tests:
- Telnyx holds no test destination, so `sms`'s case sends between a pair of numbers its plan buys, billed per message
- Vendor plans count as full plans, so that billed case is the accepted test of the category

## [08]-[NOTIFICATIONS]

`oncall` of an environment lists destinations, each a vendor module's value (`pagerduty.service`), which receive alerts of severity `page` beside their issue:
- Engine makes each destination's integration at its vendor, PagerDuty's service integration among them, and seals its routing key
- Relay sends each alert group as one event of its vendor's events API, PagerDuty's `createV2Event` keyed by the group as `dedup_key`
- Repeats and resolves of one group change one incident once
- Mail is no destination, since GitHub already mails each issue's assignees

## [09]-[CREDENTIALS]

Each credential is pasted, made, or generated, and follows its issuer's lifecycle:
- People paste a vendor's root key, a social login's client, Apple's, Anthropic's, or Telnyx's key, or a Firebase service account into the store once
- Engine makes a scoped key, a destination's secret, a machine user's secret, or a mail provider's signing key through a root key or member API
- Engine generates passwords, Zitadel's master key, each endpoint secret of the relay, and each VAPID pair
- Made and generated credentials rotate by a second one, every reader rolled, the first retired after the release, where their issuer rotates them
- Zitadel's master key and a VAPID pair are kept for their instance's or request's life

Vendors return these secrets in a create's answer alone, so each `Create` seals its secret into its unit's credentials, and a lost answer is recovered as each row states:

| [INDEX] | [SECRET]                   | [RETURNED]                                | [LOST_ANSWER]                                                   |
| :-----: | :------------------------- | :---------------------------------------- | :-------------------------------------------------------------- |
|  [01]   | Stripe signing secret      | Destination create with its `include`     | Replay under its journaled key within 30 days, else replacement |
|  [02]   | Doppler service token      | `service_tokens-create`                   | Replacement: the token found by name deleted, a new one made    |
|  [03]   | Resend API key             | `api-keys/create`                         | Replacement: the key found by name deleted, a new one made      |
|  [04]   | GitHub App key             | Manifest conversion, its `code` used once | App found by slug, a new key generated by a person              |
|  [05]   | OpenAI service account key | Project service account create            | Replacement: the account found by name deleted, a new one made  |
|  [06]   | OpenRouter key             | `createKeys` under a management key       | Replacement: the key found by name deleted, a new one made      |

- Replacement of a resource whose creation-only output was lost runs only through a plan a person approves
- Runs losing such an answer stop `Unresolved`, naming the address and its evidence
- Stripe's v2 replay under one key within 30 days skips new changes and answers again, so a create answered once keeps its secret recoverable
- Gemini API keys answer `keyString` on each `getKeyString`, so a lost create of one loses nothing

Vendors publishing no spec and no SDK take a typed decode at the boundary, each over its documented protocol:

| [INDEX] | [VENDOR]             | [PATH]                                                                                                        |
| :-----: | :------------------- | :------------------------------------------------------------------------------------------------------------ |
|  [01]   | APNs                 | HTTP/2 `POST /3/device/<token>` through `reqwest`, an ES256 provider token from `jsonwebtoken` per key        |
|  [02]   | Anthropic's key API  | Key made by a person, read from the store, its name and status set by `POST /v1/organizations/api_keys/{id}`  |
|  [03]   | GHCR's classic token | Token with `read:packages` issued by a person, read from the store, as GHCR takes no other outside a workflow |

- APNs provider tokens are refreshed between 20 and 60 minutes, as Apple refuses one older than an hour and throttles faster renewal
- Anthropic's Admin API lists, reads, and updates keys and creates none, so its key is pasted, then archived by status when its request leaves
- GHCR's token has no create call, so a person issues a new one at its expiry and a plan naming a pull it signs refuses a missing one by its variable
