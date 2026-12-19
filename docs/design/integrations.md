# Integrations and identity

## Current boundary

The engine resolves provider credentials, deployment inputs and registry credentials at the point of use. Doppler is one source for an environment. The engine also generates per-service values and records those that must survive later runs. A provider catalog read uses the selected account, resource scope and location. The deployment state store, application object storage and backup destination are independent choices.

The definition can name managed PostgreSQL offerings on DigitalOcean, AWS RDS, Google Cloud SQL and Azure Flexible Server. The engine reads relevant service catalogs. An offer still needs a real server, a reachable endpoint, database access and a supported lifecycle before a customer can deploy to it. A declaration or an image pin for an identity service does not run a directory.

## Provider behavior to complete

Use each supplier's maintained SDK or published API. Preserve resource and request IDs, pagination, asynchronous operation status, quota scope, retry advice and the fields needed for a conditional update. Use generated API types where they exist. An adapter should own the missing domain operation. A second copy of the provider model drifts as the API changes.

A new provider needs a way to adopt an existing object, determine effective defaults, compute differences, attribute ownership, recover a lost response and retire what it owns. Treat a missing resource, a forbidden observation, an unsupported capability and an exhausted quota separately. Free and personal plans carry real limits. Select accounts independently across providers and resources.

Move from bootstrap inputs to durable ownership for secret generation, delivery, rotation and retirement. Observe the new credential working before removing the previous one. Preserve access to the store while rotating the identity used to open it.

## Customer-facing services still to build

| Subject | Contract |
| --- | --- |
| Identity | User directories, organization membership, federation, SSO, SCIM, account recovery, machine and device principals, partner access and audit. A directory and a per-application authorization model have different lifecycles. |
| Authorization | Provision a store and versioned relationship model per request. Support checks, object listing, tuple changes, policy rollout and recovery. Keep issuer, audience and service credentials tied to the selected environment. |
| API access | Issue and revoke customer keys. Attribute usage, enforce per-customer rate and concurrency limits, and reconcile billing periods without counting retries twice. |
| Webhooks and payments | Verify the supplier's original bytes and delivery identity, persist acceptance before acknowledgement, deliver to the right subscribers and reconcile missing events. Sign outgoing deliveries, track attempts, disable failing destinations and allow replay. |
| Messaging | Own sending domains and DNS, sender identity, suppression, templates, delivery receipts and bounce handling. Model SMS, APNs, FCM and notification fan-out with provider-specific status and expired destinations. |
| Inference | Route by model capabilities, data residency, latency, context and cost. Support hosted and self-hosted models, streaming cancellation, usage reporting, isolation, capacity and response policy. |
| Devices and media | Provide MQTT identities and topic rights, durable ingestion and staged device updates. Preserve upload identity through transcoding, storage, signed delivery and metering. |
| Exposure | Coordinate firewall rules, request budgets, abuse response, bans, image provenance, vulnerability scanning and operator audit with the actual traffic and release paths. |

The runtime that handles incoming and outgoing integrations needs a durable record of acceptance, subscribers, retries and terminal failure. It should distinguish an event accepted by a supplier from delivery to the end user. Separate backlogs and failure budgets. After a restore, recover provider positions and duplicate identities before replay. Do not promise exactly-once effects across two independent systems.
