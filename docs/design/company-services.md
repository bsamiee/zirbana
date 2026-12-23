# [COMPANY_SERVICES]

Events, payments, communications, models, devices, media and flags use the same resource and operation model as stores. Apps declare the interfaces they use. Environments choose suppliers and account scopes.

Company integrations follow the target contract below. Current deployments offer release triggers, a job store and a relay. In the target contract, local sessions capture communications and payment effects or use a selected supplier's sandbox. Production effects involving outside parties require an explicit supplier. [Delivery triggers](releases.md) · [Jobs and relay](jobs-and-streams.md)

## [01]-[EVENTS_AND_WEBHOOKS]

`events(stripe.webhook([...]))` names events for one account and app subscription. The receiving gateway owns the route, subscription position and signing configuration. It verifies original request bytes under the supplier's signature and replay rules for that account and mode. Before acknowledgement, it records the scoped event identity and subscriber deliveries durably. A repeated ID with equivalent content returns the recorded acceptance. Conflicting content requires reconciliation. Apps use a business operation identity when distinct supplier events represent the same action.

- Deliver from the gateway's outbox to each subscribed app with independent backlog, retry and terminal states
- Backfill available event history under the original scoped identity and report any interval beyond supplier retention
- Self-host the gateway or use a selected hosted receiver, such as Hookdeck or EventBridge, when its native acceptance and replay semantics fit
- Give customers independent endpoints, filters, signing identities and retry policy through `webhooks()`
- Keep one event ID across delivery attempts and sign each attempt with its own timestamp
- Deliver over HTTPS under gateway egress policy, endpoint rate limits and eligible retry advice
- Retain delivery history and replay options for suspended or expired endpoints

Outgoing relays retain vendor receipts where available. Record recipient acknowledgement, relay observation and app commit separately. On a move to Svix or Hookdeck Outpost, preserve endpoints, delivery identities and compatible signing configuration. Rotate keys with overlapping signatures or list recipients that must change at cutover. [Standard Webhooks](https://github.com/standard-webhooks/standard-webhooks/blob/main/spec/standard-webhooks.md) · [Stripe webhooks](https://docs.stripe.com/webhooks)

## [02]-[MAIL_SMS_AND_PUSH]

| [INDEX] | [CHANNEL] | [SUPPLIERS]                          | [OWNED_STATE]                    |
| :-----: | :-------- | :----------------------------------- | :------------------------------- |
|  [01]   | Mail      | Stalwart, SES, Postmark, Resend      | Domain, suppressions, receipts   |
|  [02]   | SMS       | Company gateway, Telnyx, Twilio, AWS | Numbers, registrations, receipts |
|  [03]   | Push      | Company gateway or hosted relay      | Subscriptions, app IDs, receipts |

App sends can commit with app work through an outbox. Repeat sends within the supplier's idempotency scope and window where supported. A reply without a safe repeat or readback stays unresolved. Distinguish accepted, delivered, bounced, suppressed and expired recipients where supported. Company SMS gateways connect to carriers. AWS supplies End User Messaging. Company push gateways connect to APNs, FCM or Web Push services. [Outbox](jobs-and-streams.md)

Configure owned domain records and observe their effective verification before sending. Mail may receive inbound messages into an app queue and put attachments in a bucket. SMS ordering and registration are independent operations, with their own recovery and pending send state. Push records expired subscriptions by provider response. For subscriptions restricted to a Web Push application key, keep the previous key while its subscriptions remain or re-enroll them. [Web Push application-server identification](https://www.rfc-editor.org/rfc/rfc8292.html)

Supplier moves preserve domains and suppressions, reconcile active attempts and observe new outbound routes before switching. Remove the retired supplier's records and credentials once pending deliveries release them.

## [03]-[PAYMENTS_AND_METERING]

Stripe, Adyen, Paddle and Polar keep their own event names, APIs and merchant accounts. A product, price or usage meter has a provider identity and a change records the resulting billing behavior. A price replacement keeps the old price visible for contracts that still refer to it. Marketplace payouts and payment retries use the provider's own action and reconciliation APIs.

Companies retain authoritative usage rows by customer, meter, time window and event. Relays can submit them to Stripe, OpenMeter or Lago. Compare recorded usage and native receipts by billing period. Restore from the last outcome within the supplier's late-event and deduplication windows. Ambiguous reports or finalized invoices can require a separate correction. [Stripe usage reporting](https://docs.stripe.com/billing/subscriptions/usage-based/recording-usage-api)

## [04]-[MODELS]

`models({ allow, budget })` gives an app a gateway endpoint and its own access identity. A company-operated gateway can use vLLM or hosted models. OpenRouter, Cloudflare AI Gateway and Portkey are hosted alternatives. The selected supplier states its API compatibility, modality, context, tool, streaming and residency capabilities.

Choose among compatible models within the declared budget and limits. Charge or reserve capacity using the model's input, output and tool pricing, then reconcile provider usage. A hard spend ceiling requires a bounded charge per request, atomic reservations and retention of ambiguous charges until resolved. Model fallback ends once a response or external tool effect becomes visible. Cancellation records any usage the supplier still bills. Self-hosted placement accounts for model weights, context cache, device memory and declared concurrency.

## [05]-[DEVICES_AND_MEDIA]

`devices({ group })` gives the enrolling app its device group, certificate authority or supplier registry and an update policy. Each device uses its own credential and topic rights under the [broker contract](jobs-and-streams.md). Support company-operated authorities such as step-ca and OpenBao, or hosted services such as AWS IoT Core and Smallstep. Revocation reports both new connections and existing sessions according to broker capabilities.

Company-operated Mender or hawkBit and hosted Mender or AWS IoT Jobs supply update operations under their own device protocols. Stage signed artifacts by device group, track installed, failed and unknown versions and stop progression at the declared failure threshold. A return to the previous artifact requires a supported device and boot layout. Retain group and artifact identity through provider changes. [Mender device and deployment concepts](https://docs.mender.io/overview/introduction)

Media pipelines keep upload identity through jobs, GPU placement, stored renditions and signed playback. Repeated renditions keep their logical inputs and output identity. Record storage, compute usage and app metering before completing a rendition. [Signed playback](routes.md)

## [06]-[FLAGS]

`featureFlags` declares typed defaults and environment values. Apps evaluate through OpenFeature. Self-hosted flagd or Unleash and hosted LaunchDarkly or ConfigCat provide the selected evaluation backend. Apply changed values without a release. An unavailable provider yields the declared fallback under the client's evaluation policy and records the reason. A move transfers supported flag types and targeting rules, then switches consumers with a recorded effective revision. Removing a flag retires it after dependent releases stop reading it. [OpenFeature evaluation](https://openfeature.dev/specification/sections/flag-evaluation/)
