# [COMPANY_SERVICES]

Services between a company and its vendors or customers: events, webhooks, mail, SMS, push, payments, models, devices and flags.

## [01]-[DEFINITION]

```ts
const billing = events(stripe.webhook(['v1.invoice.paid', 'v1.invoice.payment_failed']));
const api = app('api', node('./api'), {
    resources: {
        billing,
        hooks: webhooks({ events: ['order.paid'] }),
        mail: mail({ from: 'receipts', events: ['bounced', 'complained'] }),
        texts: sms(),
        alerts: push({ apple: 'dev.studio.app', google: 'studio-mobile', web: true }),
        models: models({ allow: ['anthropic/<model>', 'openai/<model>'], budget: { usd: 50, per: '1d' } }),
        fleet: devices({ group: 'field', update: './gateway.mender' }),
        flags: featureFlags({ newCheckout: false }),
    },
});

environment('production', {
    services: { mail: aws.ses(), sms: telnyx(), models: selfHosted.modelGateway(), flags: launchDarkly() },
});
```

`up` captures mail, SMS, push and outgoing webhooks for reading. Named environments without a supplier for one are refused by name.

## [02]-[EVENT_GATEWAY]

One role of the engine binary receives, delivers and sends, with its own database. Its parts run apart where load asks for it.

| [INDEX] | [SCHEME]          | [SIGNED_CONTENT]                     | [HEADER]                | [TOLERANCE] |
| :-----: | :---------------- | :----------------------------------- | :---------------------- | :---------- |
|  [01]   | Standard Webhooks | `id.timestamp.body`, HMAC or Ed25519 | `webhook-signature`     | 5 minutes   |
|  [02]   | Stripe            | `timestamp.body`                     | `Stripe-Signature`      | 5 minutes   |
|  [03]   | GitHub            | Body                                 | `X-Hub-Signature-256`   | None        |
|  [04]   | Shopify           | Body, base64                         | `X-Shopify-Hmac-SHA256` | None        |
|  [05]   | Slack             | `v0:timestamp:body`                  | `X-Slack-Signature`     | 5 minutes   |
|  [06]   | Paddle            | `timestamp:body`                     | `Paddle-Signature`      | 5 seconds   |

1. Original bytes are verified. Any one of a header's signatures passes, since rotations send both
2. Event and one row per subscribed queue commit under vendor, account, mode and delivery ID. Known IDs answer 200 and commit nothing
3. Vendor receives its answer, and a mover takes rows to each app's queue

- Engine creates each vendor's endpoint at `hooks.<domain>/<vendor>` and seals its signing secret
- After an outage or restore, gateways read each vendor's event list from their last position. Stripe keeps 30 days
- Partners use `events(webhook({ scheme: 'standard', clientCertificate }))`. Hookdeck and Amazon EventBridge serve as hosted receivers
- `up` receives events through the vendor's own forwarder (`stripe listen`) or a tunnel

## [03]-[OUTGOING_WEBHOOKS]

- Sends join the app's transaction. Endpoints belong to customers and are created through `HOOKS_URL`, with event filter and rate
- Requests are signed by Standard Webhooks, over HTTPS, without following redirects or reaching private addresses
- Retries follow that specification: 5 s, 5 m, 30 m, 2 h, 5 h, 10 h, 14 h, 20 h, 24 h. `Retry-After` is honored, and 410 disables the endpoint
- Rotated secrets both sign for 24 hours. Each endpoint has its own backlog, attempt log and replay
- Svix and Hookdeck Outpost supply hosted delivery. Moving to one hands every customer a new signing secret

## [04]-[MAIL_SMS_PUSH]

| [INDEX] | [SUPPLIER]                       | [CHANNEL] | [REPEATED_SEND]                            |
| :-----: | :------------------------------- | :-------- | :----------------------------------------- |
|  [01]   | `selfHosted.stalwart`            | Mail      | `Message-ID`, port 25 open at the provider |
|  [02]   | `resend`                         | Mail      | `Idempotency-Key`, 24 hours                |
|  [03]   | `aws.ses`, `postmark`            | Mail      | None                                       |
|  [04]   | `telnyx`                         | SMS       | `Idempotency-Key`, 24 hours                |
|  [05]   | `twilio`, `aws.endUserMessaging` | SMS       | None                                       |
|  [06]   | APNs, FCM, Web Push              | Push      | `apns-id`, none, `Topic`                   |

- Lost replies with no key to repeat under end as `unresolved` with an alert, and are never sent again
- Mail leaves `mail.<domain>`. Engine registers it, writes SPF, DKIM, DMARC `p=reject` and return path records, and waits for verification
- Domain, suppression list and limits belong to one environment. Bounces and complaints suppress an address and reach the app as events
- Incoming mail for a stated `from` arrives in the app's queue, with attachments in a bucket
- SMS numbers are ordered once under the environment's reference. Sends wait in their queue while a country's registration is pending
- Push goes straight to Apple, Google and browsers. Tokens answered 404 or 410 are reported gone
- Web Push keys never rotate, since subscriptions bind to them
- Changing a mail supplier verifies the domain at both, then copies suppressions before any send

## [05]-[PAYMENTS]

- `stripe`, `adyen`, `paddle` and `polar` keep their own models, SDKs and event names. Each environment has its own sandbox or merchant account
- `stripe.product` and `stripe.price` are resources. Changing an amount creates a price and archives the old one
- `usage: stripe.meter('api_requests')` sends rows of `apiKeys` as `<key>/<minute>`, an identifier Stripe keeps unique for 24 hours
- Usage rows in the company's own database are authoritative. Daily comparison finds missing hours, and a restore sends rows again
- Metronome, OpenMeter and Lago accept the same rows

## [06]-[MODELS]

- Apps call each provider's own API through `MODELS_URL` with a key of their own. Provider credentials stay at the gateway
- `selfHosted.modelGateway`, OpenRouter, Cloudflare AI Gateway and Portkey route calls
- Providers include Amazon Bedrock, Gemini Enterprise Agent Platform and Microsoft Foundry
- Fallbacks stay among models of one API, skip a model lacking a needed modality, and stop at the first byte of an answer
- Each call reserves its highest price in a database row, then records reported usage. Calls past `budget` answer 429
- `selfHosted.vllm({ model, on: trainer })` serves open weights over OpenAI's API, downloaded once per machine
- GPU memory must hold those weights and one full sequence of cache. Planning refuses a machine with less

## [07]-[DEVICES]

- `devices` makes an app the enrolling service. Each device exchanges a one-time token for a certificate, then renews with it
- Certificates come from step-ca, OpenBao, AWS IoT Core or Smallstep, and the environment's MQTT broker trusts that authority alone
- Revoking a serial regenerates the revocation list. Brokers reload it, then refuse the device's next connection
- `update` runs through Mender, hawkBit or AWS IoT Jobs. Artifacts are signed, groups advance in stages, and a failure rate stops the rollout
- Devices joining a group later take its wanted artifact. Failed boots return to the previous image
- Plans name each artifact type that cannot return

## [08]-[FLAGS]

- Apps read flags through OpenFeature. `featureFlags` types each one with its default, and `overrides` set values per environment
- `selfHosted.flagd` answers OpenFeature's remote evaluation protocol. LaunchDarkly, ConfigCat and Unleash have their own providers
- Changing a value updates the flag service, and no process restarts. Unreachable services leave the declared default
