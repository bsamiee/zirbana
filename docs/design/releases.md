# [RELEASES]

Every change is a plan of operations applied against recorded state. Releases, rollbacks, previews and removals are plans with different inputs.

## [01]-[DEFINITION]

```ts
const staging = environment('staging', {
    domain: 'staging.studio.dev',
    machines: [box],
    trigger: github.push({ branch: 'main' }),
});
const production = environment('production', {
    domain: 'studio.dev',
    accounts: [live],
    overrides: [
        override(api, {
            processes: { web: { rollout: weighted([{ weight: 5, watch: '10m' }, { weight: 50, watch: '10m' }]) } },
        }),
    ],
    trigger: github.release(),
});
const preview = environment('preview', {
    domain: 'preview.studio.dev',
    machines: [box],
    trigger: github.pullRequest({ expires: '3d' }),
});

export default project('studio', {
    apps: [api],
    environments: [staging, production, preview],
    state: aws.s3({ account: core, bucket: 'studio-state' }),
});
```

## [02]-[PLAN]

```text
postgres orders       update   size s-2vcpu-4gb -> s-4vcpu-8gb   connections close once   +$60.00/month
schema orders         update   add column orders.note            none
process api.web       replace  image                             none                     after schema orders
container old-search  remove   left the definition               volume kept
```

- Saved plans hold operations, their inputs and the version of each record and live revision they rely on
- `apply --plan` compares those versions after taking its claims. A changed one ends it before any effect, naming the address
- Values known while planning must stay equal while applying. An update can become nothing, never a replacement
- `--only <name>` takes a thing with everything it depends on
- Unreadable systems appear as unknown, never as absent. Operations depending on them wait and the rest applies
- `plan` exits 0 with or without changes

## [03]-[STATE]

```text
<project>/<unit>/head                        claims, generation, address to record version
<project>/<unit>/records/<address>/<version> identity, fields as applied, dependencies, protection
<project>/<unit>/journal/<generation>/<id>   intent, receipt or outcome
<project>/<unit>/releases/<id>               artifacts, schema digest, settings, secret names
```

Units are `account`, `machine/<name>`, `environment/<name>` and `environment/<name>/app/<name>`. Records and entries are written once under new keys, then `head` is replaced on its condition.

| [INDEX] | [STORE]                        | [CREATE_ONCE]         | [REPLACE]              | [LIMIT]                           |
| :-----: | :----------------------------- | :-------------------- | :--------------------- | :-------------------------------- |
|  [01]   | Files, the default             | Exclusive create      | Rename under `flock`   | One computer                      |
|  [02]   | `aws.s3`                       | `If-None-Match: *`    | `If-Match` on the ETag | None                              |
|  [03]   | `cloudflare.r2`, S3-compatible | Same                  | Same                   | R2 takes 1 write a second per key |
|  [04]   | `google.cloudStorage`          | `ifGenerationMatch=0` | `ifGenerationMatch`    | 1 write a second per object       |
|  [05]   | `azure.blobStorage`            | `If-None-Match: *`    | `If-Match` on the ETag | None                              |
|  [06]   | `postgres`                     | Primary key           | Row version            | None                              |

- First use proves the store: create, repeated create, stale replace, current replace, delete. A store failing a step is refused, naming the step
- Its credential and the reader's key come from outside state
- Objects are sealed with age to each operator and CI identity, or to a key in AWS KMS, Google Cloud KMS or Azure Key Vault
- Removing a recipient seals every object of the unit again
- State moves by a fence, a copy and a pointer left at the source

## [04]-[CLAIMS]

- Claims last 15 seconds, are renewed every 2 and stop starting operations after 10 with no renewal, as in Kubernetes leader election
- Expiry is read against the store's clock. A taker raises the generation, and machine agents refuse calls holding an older one
- Units are claimed in name order after `account`, which keeps runs from waiting on each other
- Provider calls carry an ETag, unique name or idempotency token, as no claim stops a request already sent

## [05]-[RECOVERY]

Intent is stored before a call, its receipt before polling and its outcome before dependents start. Timeouts are unresolved, never failed.

| [INDEX] | [INTERRUPTED]         | [NEXT_RUN_READS]                                      | [THEN]                                         |
| :-----: | :-------------------- | :---------------------------------------------------- | :--------------------------------------------- |
|  [01]   | Provider call         | Receipt, else the provider's repeat guarantee         | Resends, looks up or stops at that address     |
|  [02]   | Container replacement | Labels naming candidate and predecessor               | Finishes with a ready candidate, else restores |
|  [03]   | Schema change         | Live catalog and the digest stored in its transaction | Applies the remaining difference               |
|  [04]   | Release task          | Exit status of the kept container                     | Runs again only where the container is gone    |
|  [05]   | Route change          | Routes each proxy serves                              | Finishes the drain, or returns the old routes  |

Each new release settles the unfinished work of the one it replaces. Provider requests stay open until their own evidence settles them, and the next `apply` sends again what its provider does not hold.

`state` shows records, settles an unresolved request by its evidence and releases a lapsed claim, naming its holder.

## [06]-[ROLLOUT]

1. Build once per platform, or take the digests an earlier environment accepted
2. Add schema objects the release needs
3. Run release tasks
4. Start new replicas beside old ones and wait for readiness
5. Shift traffic by the strategy, watching alerts and objectives of the new replicas
6. Drain and stop old replicas, keeping them startable for the longest alert window
7. Remove schema objects no retained release reads

Rolling releases repeat starting, shifting and draining for each batch. Replicas holding a host port or single volume stop first.

| [INDEX] | [STRATEGY]                        | [TRAFFIC]                                               |
| :-----: | :-------------------------------- | :------------------------------------------------------ |
|  [01]   | `rolling({ batch })`, the default | One replica at a time                                   |
|  [02]   | `weighted([...])`                 | Listed shares, one client keeping one version by cookie |
|  [03]   | `blueGreen()`                     | All at once after every new replica is ready            |
|  [04]   | `recreate()`                      | Old stops first                                         |

| [INDEX] | [SPLIT_BY]                | [WEIGHTS]                     |
| :-----: | :------------------------ | :---------------------------- |
|  [01]   | Traefik, Caddy, Envoy     | Weighted services             |
|  [02]   | Kubernetes Gateway API    | `backendRefs` weight          |
|  [03]   | AWS load balancer         | Target group weight, 0 to 999 |
|  [04]   | Cloud Run, Container Apps | Percent per revision          |
|  [05]   | App Platform              | None. `weighted` is refused   |

Measurements are passing, failing or inconclusive. Failing ones return traffic and stop the release, inconclusive ones hold it.

## [07]-[RETURN_AND_PROMOTION]

- `rollback production [--to <release>]` applies a retained release with no build and no task, and pins the environment to it
- Schema is never reversed. A rollback is refused naming each object the older release reads that is gone
- `promote staging production` applies staging's accepted digests with production's own settings and secrets
- Older commits than the running release change nothing. Order is commit ancestry, never queue order

## [08]-[DELIVERY]

Commands write the pipeline file (`.github/workflows/zirbana.yml`, `.gitlab-ci.yml`, `.forgejo/workflows/zirbana.yml`) with a pinned engine. A runner evaluates, builds and saves the plan. The controller applies it, or the runner does where none exists.

| [INDEX] | [CODE_HOST] | [IDENTITY]              | [ORDER]                                      | [REPORT]               |
| :-----: | :---------- | :---------------------- | :------------------------------------------- | :--------------------- |
|  [01]   | GitHub      | `id-token: write`       | `concurrency` with `queue: max`, 100 pending | Deployment, comment    |
|  [02]   | GitLab      | `id_tokens`             | `resource_group`                             | Environment, note      |
|  [03]   | Forgejo     | `enable-openid-connect` | `concurrency`                                | Commit status, comment |

- Clouds trust the runner's OpenID token for the repository and environment, and no provider key is stored at the code host
- Change requests receive the plan of each environment. Requests from forks receive no secret and no plan holding one
- Previews are whole environments with their own data from schema and seeds, a name per request, no backup and mail captured
- Closing the request or its `expires` without traffic removes a preview. One its machines cannot hold is refused with the shortage

## [09]-[DRIFT]

- Hand edits show as drift, apart from edits of the definition waiting to be applied
- Controllers compare daily by default and keep one report per environment, closed by the first clean comparison
- `apply` returns drifted fields to the definition. `import` writes the observed ones into it
- Environments leaving the definition are planned as removals, and their stored data is listed until its removal is approved
