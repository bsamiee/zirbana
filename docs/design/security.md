# [SECURITY]

Secrets, user and device identity, authorization, customer API keys, operator access, audit and artifact trust are independently declared capabilities.

[Secret store package](../../crates/security/secret-stores/README.md) operations read Doppler configs. [Bucket state](../../crates/infrastructure/state/README.md) supports sealed records and replacement recipients. The model declares app identity roles. Supplier lifecycle, directory migration and other access operations below follow the target contract.

## [01]-[SECRETS]

`secret()` supplies a named runtime value. State-sealing identities, the app's secret store, provider login and build access have independent scopes. Sealed state can store generated credentials. Self-hosted OpenBao or Infisical and hosted alternatives such as AWS Secrets Manager, Google Secret Manager, Azure Key Vault, Vault and Doppler can supply app values. Each driver states its selected version, scope, payload and access semantics.

Resolve secrets only for the operation that consumes them. Plans and generated app interfaces carry names and types. Runtime values change through the consuming process's bindings. An operation that depends on a secret names its missing or inaccessible reference without emitting its value. Moving secret stores compares versions and changes bindings alongside their readers. Preserve prior copies through the recovery interval and retire them under their owning policy.

## [02]-[ROTATION]

Create a scoped successor and record its identity. Observe use at the intended consumers. Drain old sessions or wait for the expiry of existing grants, then retire the old credential. After interruption, compare both versions with observed consumers and resume. If a supplier cannot hold concurrent credentials, plan the required interruption.

| [INDEX] | [CREDENTIAL]     | [SUCCESSOR_AND_RETIREMENT]                                           |
| :-----: | :--------------- | :------------------------------------------------------------------- |
|  [01]   | PostgreSQL login | New login with required grants, then disable and drain               |
|  [02]   | Valkey user      | Persist overlapping passwords, then retire the old one               |
|  [03]   | Provider access  | New scoped key or token, then revoke the predecessor                 |
|  [04]   | Signed grants    | New signing identity with verifiers overlapping through grant expiry |
|  [05]   | State recipient  | Reseal reachable state and history to the intended readers           |
|  [06]   | Data key         | Make it current for writes and retain predecessor while referenced   |

Directory removal, state resealing and service credential replacement have different effects. Resealing controls later copies. An earlier copy already readable by a former recipient remains readable to them. The plan identifies dependent grants and shared credentials that must change to end continuing access.

## [03]-[IDENTITY_AND_AUTHORIZATION]

`identity({ callback })` supplies an issuer, discovery or JWKS address, audience and, where requested, an app client. A server app can hold confidential credentials. A file or native app uses a public client and PKCE. Derive allowed redirects from declared routes and native callbacks. Machine clients request the receiving app's audience and get independently scoped credentials.

Self-hosted Zitadel and Keycloak, and hosted options such as Zitadel Cloud, Auth0, WorkOS, Cognito and Google Identity Platform, report supported SSO, tenants, SCIM, passkeys and workload identities. Keep organization identity, member and group state, and external issuer mappings at their native scope. Changing directories preserves stable app users through explicit issuer and subject mappings. A passkey's relying-party binding and unsupported password export can require re-enrollment. Plans state those effects and how still-valid sessions transition. [OAuth security best practice](https://www.rfc-editor.org/rfc/rfc9700) · [SCIM](https://www.rfc-editor.org/rfc/rfc7644.html) · [WebAuthn](https://www.w3.org/TR/webauthn-3/)

`authorization({ model })` supplies one relationship store, its model or schema and the native app interface. Self-hosted OpenFGA or SpiceDB and hosted Auth0 FGA or Authzed use their own model and relationship semantics. A rollout keeps the former model usable by retained releases where the supplier supports parallel versions. Plan incompatible tuple changes and their ordered transfer. Refuse a model change stranding live relationships. A change of model language needs an explicit translation and a compatible relationship move. [OpenFGA model migrations](https://openfga.dev/docs/modeling/migrating/migrating-models)

## [04]-[CUSTOMER_API_KEYS]

`apiKeys({ limit })` creates a scoped service for issuing, expiring and revoking customer keys and metering their use. Return generated high-entropy keys at issuance. Retain a verifier, owner, key identity and policy without retaining the presented key. A named route can use the engine's authorization service beside its proxy, a hosted API gateway or a compatible managed key service.

Observe revocation and effective limits at each serving endpoint. A cache has an explicit maximum age and the distributed counters declare their scope, consistency and outage policy. Unknown credentials and exhausted budgets have distinct results. Authorized requests carry verified owner and key identity to the app. Usage records keep a stable key, meter and period to join the [billing contract](company-services.md).

## [05]-[OPERATORS_AND_AUDIT]

`access` grants named operations on a project or environment to people or groups from an external or self-hosted directory. A viewer can inspect authorized state and telemetry. An editor can change deployments. Administrative grants cover access and state changes. Interactive shells, database credentials, state access and release mutations each use their own scope. A lease to a shell or database records its issuer, expiry and the revocation boundary of already open sessions.

`auditLog()` accepts app events in the originating transaction. Operator, service and directory events retain actor, action, scope, time, release and result. Export immutable batches with stable identities to the selected retention store. Record the last accepted batch and compare its manifest and retention before replaying after a restore. Apply the declared retention, 365 days by default. Removing the application stops new records and keeps the retained archive and its declared readers.

## [06]-[ARTIFACT_TRUST]

Image identity is the digest used by the release. Attach the bill of materials, provenance and signatures to that digest. A selected policy states required signer identities, artifact evidence, accepted findings and time-bounded exceptions. Evaluate it against the exact artifacts deploying to each target. Refusals identify the affected digest and missing evidence or finding. Keep runtime findings tied to the running release.

Use Sigstore or another selected trust service. Grype can scan self-hosted artifacts. Hosted registries and scanners include Amazon ECR, Artifact Registry, Microsoft Defender and Docker Scout. Promotion preserves attestations and carries operator policy independently of the registry. [Sigstore signature verification](https://docs.sigstore.dev/cosign/verifying/verify/)
