# [SECURITY]

Secrets, sign-in, permissions, customer keys, operator access, audit records and trust in images.

## [01]-[DEFINITION]

```ts
const keys = apiKeys('customers', { limit: { requests: 100, per: '1s' } });
const api = app('api', node('./api'), {
    resources: {
        auth: identity({ callback: '/auth/callback' }),
        permissions: authorization({ model: './access.fga' }),
        audit: auditLog(),
        keys,
    },
    env: { STRIPE_KEY: secret() },
    processes: { web: { port: 3000 } },
});

environment('production', {
    services: {
        secrets: azure.keyVault(),
        identity: selfHosted.zitadel({ logins: ['passkey', google.login()], organizations: true }),
        authorization: selfHosted.openfga(),
    },
    routes: [route(api.processes.web, { subdomain: 'api', authorize: keys })],
    access: [grant(github.team('platform'), 'edit'), grant(entra.group('support'), 'view')],
});
```

## [02]-[SECRETS]

| [INDEX] | [SUPPLIER]                        | [READ_BY]                             | [BOUND]                             |
| :-----: | :-------------------------------- | :------------------------------------ | :---------------------------------- |
|  [01]   | Sealed state, the default         | `age` recipients, hybrid post-quantum | State store's size                  |
|  [02]   | `selfHosted.openbao`, `hcp.vault` | Kubernetes, JWT or AppRole login      | KV version 2 keeps 10 versions      |
|  [03]   | `infisical`                       | Machine identity                      | Hosted or self-hosted               |
|  [04]   | `aws.secretsManager`              | IAM role                              | 64 KiB a value, `AWSPREVIOUS` label |
|  [05]   | `google.secretManager`            | Service account                       | 64 KiB a version                    |
|  [06]   | `azure.keyVault`                  | Managed identity                      | 25 KB a value                       |
|  [07]   | `doppler`, `onePassword`          | Service token of one config or vault  | Provider's plan                     |

- `zirbana secrets set STRIPE_KEY production` writes a value. Plans name each missing secret with its first reader before any change
- Operations read values at use. Plans, records, images and logs hold references and keyed fingerprints
- Generated passwords are 32 letters and digits, which need no encoding in a URL. Passwords of an existing volume are never drawn again
- Moving stores copies each value, compares fingerprints, switches readers, then deletes the source's copies

### [02.1]-[ROTATION]

`zirbana rotate production db` creates a successor, uses it once, releases it to every reader, then retires the first:

| [INDEX] | [CREDENTIAL]               | [SUCCESSOR]                                             | [RETIRED_BY]                               |
| :-----: | :------------------------- | :------------------------------------------------------ | :----------------------------------------- |
|  [01]   | PostgreSQL login           | Second role with `IN ROLE`, same settings and `CONNECT` | `NOLOGIN`, then ending its sessions        |
|  [02]   | Valkey user                | Second password in the user file, `ACL LOAD`            | Password removed, `ACL LOAD`               |
|  [03]   | AWS access key             | Second key of one user, IAM's limit                     | Key deleted                                |
|  [04]   | Provider token, SSH key    | New token or key with the same scope                    | Old one deleted                            |
|  [05]   | Webhook or URL signing key | Second key ID, both verified                            | After the longest lifetime signed          |
|  [06]   | State recipient            | Every object sealed again                               | Recipient removed, readable secrets listed |
|  [07]   | Data encryption key        | New key for new data                                    | Once no data under it remains              |

## [03]-[DIRECTORY]

| [INDEX] | [SUPPLIER]                            | [TENANT_SSO]                         | [SCIM]                            |
| :-----: | :------------------------------------ | :----------------------------------- | :-------------------------------- |
|  [01]   | `selfHosted.zitadel`, `zitadel.cloud` | SAML, OIDC per organization          | Users per organization, no groups |
|  [02]   | `selfHosted.keycloak`                 | SAML, OIDC per realm or organization | Users and groups per realm        |
|  [03]   | `auth0`, `workos`                     | SAML, OIDC per organization          | Users and groups per connection   |
|  [04]   | `aws.cognito`                         | SAML, OIDC per user pool             | None                              |
|  [05]   | `google.identityPlatform`             | SAML, OIDC per tenant                | None                              |

- `identity()` alone gives `ISSUER`, `JWKS_URL` and `AUDIENCE`. `callback` adds a confidential client, a `files` app gets a public client with PKCE
- `native: ['app.studio:/callback']` adds a native client. Redirects derive from the app's routes, with loopback under `up`
- Apps calling another app's process receive a machine client and request that app's audience
- Zitadel and Keycloak run on their own PostgreSQL 18 server, the newest major they accept
- Passkeys bind to the directory's domain. Changing it is planned with the count of users who must enroll again
- User changes reach apps as events with OIDC claim names, read by position
- Moving directories copies users under stable IDs. Plans count passkeys and password hashes the target refuses

## [04]-[AUTHORIZATION]

- `selfHosted.openfga` and `auth0.fga` read `.fga` models, `selfHosted.spicedb` and `authzed` read `.zed` schemas
- Changing from one language to the other needs a new model, and stored relationships are copied
- Each request is one store. Apps receive `URL`, `STORE_ID`, `MODEL_ID` and `TOKEN`, and use the supplier's own SDK
- Model changes write an immutable version. Copies of the previous release keep their `MODEL_ID` until they stop
- Removing a relation that stored tuples name is refused with their count

## [05]-[API_KEYS]

- Apps create, list, limit, expire and revoke keys through `KEYS_URL`. Each key is returned once and stored as SHA-256
- `authorize` on a route makes its proxy ask the engine's authorization role on its own machine, over Envoy `ext_authz` or HTTP forward authentication
- Passed requests hold owner and key ID headers without the key. Unknown keys answer 401, and exhausted limits 429 with `Retry-After`
- Machines share their counters. Losing them passes known keys and alerts
- Checks are cached for `revocation`, 10 seconds unless stated, and a revoked key fails everywhere within it
- Usage is one row per key and minute, delivered to the app as events
- `aws.apiGateway`, `cloudflare.apiShield` and `kong.konnect` hold keys at their own edge

## [06]-[OPERATORS]

| [INDEX] | [ROLE]  | [CAN]                                                          |
| :-----: | :------ | :------------------------------------------------------------- |
|  [01]   | `view`  | `plan`, `logs`, `metrics`, `traces`                            |
|  [02]   | `edit`  | `apply`, `connect`, `exec`, `rollback`, `run`                  |
|  [03]   | `admin` | `rotate`, `secrets`, `state`, `restore`, removal of protection |

- Groups come from GitHub, GitLab, Google Workspace, Entra, Okta or the environment's own directory
- Grants become state recipients, SSH certificates that expire, database logins and network policy. `for: '4h'` ends one by itself
- Removing a person seals records again and prints each secret they read access to, ready for `rotate`

## [07]-[AUDIT]

- Engine operations, operator sessions, directory changes and `auditLog()` events hold actor, action, target, time and release
- App events commit in the transaction of their cause
- Each hour's rows become one object written with `If-None-Match: *` under the bucket's object lock, listing its SHA-256
- `auditLog({ keep: '365d' })` is the default, PCI DSS 10.5.1's minimum. `drift` reports a removed lock

## [08]-[IMAGES]

- Sigstore signs a build's bill of materials and provenance with the pipeline's OIDC identity, leaving no key to store
- Grype matches the bill of materials on self-hosted runs. Amazon ECR, Artifact Registry, Defender and Docker Scout scan at their registry
- High or critical findings with a fixed version stop the release, naming package and version. `allow: [{ id, until }]` excepts one until a date
- Images without a scan or signature wait. Running images are matched daily, and new findings alert
