# [SECRETS]

Secret values: those the engine generates, the secret store holding what a person or a vendor issued, each vendor's credential, Docker's registry credential, rotation, and operator access.

## [01]-[GENERATED]

Each generated secret is named once, by a word of `Generated` in `state`, and drawn from the operating system's random source:

| [INDEX] | [WORD]               | [FORM]                                                                           |
| :-----: | :------------------- | :------------------------------------------------------------------------------- |
|  [01]   | `password`           | 32 letters and digits                                                            |
|  [02]   | `access-key-id`      | 32 letters and digits, and 32 uppercase letters and digits for SeaweedFS's admin |
|  [03]   | `secret-access-key`  | 32 letters and digits                                                            |
|  [04]   | `key-encryption-key` | 32 bytes written as 64 hex digits                                                |

- Letters and digits need no encoding in a URL
- SeaweedFS takes its key-encryption key as 64 hex digits alone
- SeaweedFS names its admin identity `admin-` and the key id's first 8 characters, so an uppercase key id meets no lowercase bucket user
- Each member's data states which words its containers read, and the engine draws and keeps each by that word in its instance's record
- Secret words no member reads are refused where a record is read
- Share credentials take 32 letters and digits: a login's by its spelling, its reader's by `<spelling>_read`, a migrated database's also `<spelling>_owner`
- Bucket keys the engine draws take 2 key words, and a SeaweedFS key is the one its `CreateAccessKey` returns
- `local` keeps every generated password and key in the file form, since a part's volume holds the password `initdb` wrote
- Fixtures' credentials are generated, returned, and never kept
- Creation-only outputs (a Stripe signing secret, a Tailscale auth key) are sealed into their unit's records by the `Create` returning them

Each wanted instance is checked against its record before anything is drawn:
- Instances whose record lacks a secret their member reads while their volume exists are refused, naming each instance and its volume
- No secret is drawn for a refused instance, since its volume's data can be written under the lacked secret
- Instances with no volume take each lacked secret drawn and keep each held one

## [02]-[SECRET_STORE]

Secret store holds what a person or a vendor issued:
- Each app's `secret()` values, as `ZIRBANA_<SETTING>`
- Each vendor's credential but the state vendor's and the secret store's own, under the variables its own client reads
- `DOCKER_AUTH_CONFIG`, where a planned pull is signed by a host no vendor's credential serves
- Each owned machine's SSH key, `ZIRBANA_MACHINE_<NAME>_KEY` with its name in upper snake case
- K3s's server token under `'cluster'`, and the GitHub App's key and webhook secret
- `secret()` whose variable is an owned machine's key's or `ZIRBANA_AGE_KEY` fails at check, naming both
- Under `local`, secret values come from the invoking environment's `ZIRBANA_<SETTING>`, and `DOCKER_AUTH_CONFIG` from it as Docker reads it
- One setting name is one value, so 2 apps each reading `stripeKey` read the same secret, and every plan prints each secret with every app reading it

Secret store takes one form per backend:

| [INDEX] | [FORM]      | [STATED]                       | [HOLDS]                                                   |
| :-----: | :---------- | :----------------------------- | :-------------------------------------------------------- |
|  [01]   | Self-hosted | Default                        | Records in the state bucket, sealed to its recipients     |
|  [02]   | Doppler     | `doppler.project()` in `forms` | Project named for its backend, one config per environment |

Self-hosted form:
- Records sit in the state bucket, each in the table of the unit it serves, sealed to that unit's recipients
- Each environment's `secret()` values and K3s's token sit in its environment unit, each owned machine's key in its machine unit, and every other record in `account`
- Bare definitions with machines need no secret vendor

Doppler form:
- `doppler.project()` names the project named for the backend, which bootstrap reads and, where absent, the first apply makes by Doppler's `projects-create`, as it makes the state bucket
- Each environment's config is the root config of a Doppler environment of its own, a resource of its environment unit made by `environments-create`
- Doppler environment slugs hold 50 characters, so a longer name takes its first 41 characters, `-`, and the first 8 hex digits of its SHA-256
- Doppler bounds a project's environments by its plan, 4 on Developer, and `plan` names that bound where an environment would pass it
- `DOPPLER_TOKEN` opens the store, so it is a bootstrap input like the state vendor's credential, read from the invoking environment and never from the store
- `DOPPLER_TOKEN` is a personal token `dp.pt.` or a CLI token `dp.ct.` of a workplace Owner or Admin, the roles reaching every project of a workplace
- Doppler's service accounts, the tokens belonging to no person, need its Team plan, and a config's service token reads that config alone
- So one kind of token makes projects, environments, and configs and reads every config, for an operator's apply and CI's alike
- CI holds repository secret `DOPPLER_TOKEN`, which `account` writes at the first apply from the token of the person running it
- Each read names its project and config, which Doppler's `secrets-download` takes under every token but a config's service token
- Every answer also holds `DOPPLER_CONFIG`, `DOPPLER_ENVIRONMENT`, and `DOPPLER_PROJECT`, which the check reads past
- Empty values count as held

Wanted secrets, named before any apply:
- Plans name each wanted secret the store lacks as missing, with its first reader in document order
- Wanted secrets are each app's `secret()` where it has a process, each owned machine's key, and each vendor credential a later operation reads
- Applies make a missing project, environment, or config first, since no value enters a config before it exists
- Each operation reading a missing secret then stops naming it, its dependents blocked and every independent operation finishing
- `exec` refuses a secret its environment lacks by its variable before any part starts

Each answer of a secret read maps to one exit status:

| [INDEX] | [ANSWER]                              | [EXIT] |
| :-----: | :------------------------------------ | :----: |
|  [01]   | Wanted secret missing                 |   78   |
|  [02]   | Config Doppler lacks, with its reason |   78   |
|  [03]   | `DOPPLER_TOKEN` unset, naming it      |   78   |
|  [04]   | Token refused                         |   77   |
|  [05]   | Any other refusal or failed call      |   69   |
|  [06]   | Answer holding no object of text      |   76   |
|  [07]   | `DOCKER_AUTH_CONFIG` of another form  |   65   |

## [03]-[VENDOR_CREDENTIALS]

Each vendor holds one credential form, under the variables its own client or CLI reads, with no second name:

| [INDEX] | [VENDOR]     | [VARIABLES]                                   | [READ_BY]                 |
| :-----: | :----------- | :-------------------------------------------- | :------------------------ |
|  [01]   | Cloudflare   | `CLOUDFLARE_API_TOKEN`                        | `wrangler`                |
|  [02]   | DigitalOcean | `DIGITALOCEAN_ACCESS_TOKEN`                   | `doctl`                   |
|  [03]   | Backblaze    | `B2_APPLICATION_KEY_ID`, `B2_APPLICATION_KEY` | `b2`                      |
|  [04]   | Tailscale    | `TS_API_CLIENT_ID`, `TS_API_CLIENT_SECRET`    | Tailscale's `get-authkey` |
|  [05]   | Doppler      | `DOPPLER_TOKEN`                               | `doppler`                 |

- Each vendor module states its variables as one typed value, which the vendor's generated client reads
- Cloudflare's credential is its API token alone, since an R2 key derives from a token and the account is read from the one a token reaches
- Tailscale's credential is an OAuth client, from which the engine issues each machine's auth key
- CI joins the tailnet by Tailscale's workload identity federation, with no stored Tailscale secret
- Every credential but the state vendor's, `DOPPLER_TOKEN`, and CI's age identity is read from the secret store by name

## [04]-[REGISTRY_CREDENTIAL]

`DOCKER_AUTH_CONFIG` holds Docker's own form, `{ "auths": { "<host>": { "auth": "<base64 of user:token>" } } }`, wanted by the plan's registry read alone:
- Its entries are keyed as Docker keys them: Docker Hub's as `https://index.docker.io/v1/` alone, every other registry by host name
- `auths` can be left out, a host keyed more than once is refused, and an entry holding a field beside `auth` is refused
- Key `docker.io` is refused naming `https://index.docker.io/v1/`, and a key holding a scheme, a path, or no registry host is refused as written
- Each refused entry of one value is named together by its key, with its reason: a key, or an `auth` that is no base64, no UTF-8, or no user and token
- Undecodable values fail only a plan holding a pull its registry refuses unsigned, since a person's value can hold fields the engine never reads
- That failure names each such reference, its host, and the path and kind of the decode's failure, and a plan signing nothing runs
- Pulls a registry refuses unsigned with no entry for its host are refused, naming the image and the host
- GHCR's entry holds a classic personal access token with `read:packages`, since GHCR takes no other token outside a workflow
- Workflow's `GITHUB_TOKEN` signs no pull, since it expires with its job and a cluster pulls after it
- `registry.digitalocean.com` takes `DIGITALOCEAN_ACCESS_TOKEN` as user and password, and an ECR host a 12-hour token `GetAuthorizationToken` issues from AWS's credential
- Entries for a host a vendor's credential serves are refused, naming both

## [05]-[ROTATION]

Rotation replaces a credential with a successor while every reader keeps working, by AWS Secrets Manager's four steps (create, set, test, finish) as operations of one plan:
1. `Create` of the successor at its issuer, sealed into its unit's record beside the predecessor, as a replacement holds both identities
2. `Verify`: the successor logs in or calls once, as its readers will
3. Release: a new release carries the successor to every reader, passing its watch and bake as any release
4. `Delete` of the predecessor at its issuer, once the release's bake passes

Requests a consumer writes:
- `zirbana rotate <environment>` rotates every generated credential of that environment, and `zirbana rotate <environment> <name>` the one its address or setting names
- Plans removing a recipient print each record its identity could open and each credential to rotate for it
- Rotation runs on evidence (a person leaving, a credential exposed) and never on age, since a drawn 190-bit credential gains nothing by age

Every generated credential kind states its successor and its retirement in one of 2 forms:
- Issuers holding 2 credentials of one identity take a second credential beside the first, then retire the first
- Issuers holding one take a second identity of equal grants and alternate between both, AWS's alternating users, its values naming the newer

What each credential's successor is:

| [INDEX] | [CREDENTIAL]            | [SUCCESSOR]                                                | [RETIRED_BY]                                    |
| :-----: | :---------------------- | :--------------------------------------------------------- | :---------------------------------------------- |
|  [01]   | PostgreSQL share role   | Other login role of the pair, `<role>` or `<role>_clone`   | `NOLOGIN`, each session ended                   |
|  [02]   | ClickHouse share user   | `ADD IDENTIFIED WITH sha256_password BY`                   | `RESET AUTHENTICATION METHODS TO NEW`           |
|  [03]   | Valkey share user       | Second password on its users' file line, then `ACL LOAD`   | Old one off the line, `ACL LOAD`                |
|  [04]   | Azure Managed Redis key | Other of its 2 access keys, regenerated first              | Old key regenerated                             |
|  [05]   | Aiven service user      | Other user of the pair, by `ServiceUserCreate`             | `ServiceUserDelete`                             |
|  [06]   | SeaweedFS or RustFS key | Second key of one user, an IAM key or a service key        | Old key deleted                                 |
|  [07]   | S3 or Cloud Storage key | Second IAM key of one user, or HMAC key of one account     | Old key deleted, HMAC's after `INACTIVE`        |
|  [08]   | R2 token, B2 key        | New token or key of one scope and mark                     | Old one deleted                                 |
|  [09]   | Rented machine's key    | New drawn key in the baseline's marked `authorized_keys`   | Old key's line and vendor key object removed    |
|  [10]   | K3s server token        | `k3s token rotate --new-token` on one server               | Old token kept past its last snapshot's horizon |
|  [11]   | CI's age identity       | New identity, every object resealed to its recipient first | Old recipient removed once its queued runs end  |

- PostgreSQL holds one password per role, so a share alternates between its login role and `<role>_clone`
- Share spellings hold 51 bytes, so `<spelling>_owner_clone` fits PostgreSQL's 63-byte names and no name is cut
- Clone is `IN ROLE` its role with `ALTER ROLE … SET role` to it, so each object it creates is its role's and the pair never owns apart
- Membership carries no setting and no grant, so the clone takes its role's `ALTER ROLE … IN DATABASE … SET` settings and `CONNECT` and `TEMPORARY`
- Pairs split their share's connection bounds by each release's replicas, in `CONNECTION LIMIT` and PgBouncer's `[users]` rows, written before `Verify`
- So an overlap takes no connection past its share, and it lasts the release's bake, which `plan` prints
- Records name the current login of each pair, and the retired one's `NOLOGIN` is its wanted state, so no share diff gives it a login again
- Hosted PostgreSQL takes the same pair through SQL, as every role of its shares is made
- Valkey users hold more than one password, so its share keeps one user, and both hashes sit in the file each server loads through the overlap
- AWS holds 2 access keys per IAM user, so an inactive key a lost answer left is deleted before `CreateAccessKey`
- Bucket keys retire once 7 days pass the release carrying their successor, since a presigned URL holds up to 7 days and fails with its key
- Owned machines' keys are a person's: the next apply after a new one enters the store adds its line by the old key, then removes the old line
- K3s restarts each server one at a time while quorum holds, then each agent, with the new token in its configuration, as `k3s token rotate` requires
- K3s snapshots restore only with the token they were taken under, so the old token stays in the store until the horizon passes its last snapshot
- CI's old recipient stays in every manifest until each run queued before `ZIRBANA_AGE_KEY` changed ends, since GitHub reads a run's secrets as it is queued
- Values a person or a vendor issued rotate by a person's act in the store, and a changed value's fingerprint starts a release, as a setting does
- Expiring vendor tokens print their days left at each plan, read from their vendor's verification, and the drift issue names each within 14 days
- Keys encrypting stored data keep their predecessor while its data lives: pgBackRest's passphrase changes by a new repository path and full backup
- Old paths keep their passphrase until the horizon passes their last set
- Objects are sealed to the recipients at their write, and a changed set reseals each object of its unit before the manifest names it, as SOPS does
- Secret store moves copy each record into the target and verify its fingerprint, then plans read the target and the source's records go

## [06]-[OPERATOR_ACCESS]

People who act on an environment are the repository's owners and collaborators, or its organization's members, and `access` narrows them:

```typescript
environment('production', {
    access: [grant('platform', 'edit'), grant('support', 'view')],
});
```

- `grant(team, role)` takes a team slug of the repository's organization and a role of Kubernetes' default user roles: `'view'`, `'edit'`, or `'admin'`
- GitHub's Read, Write, and Admin hold the same steps, so each role maps onto GitHub's
- Unstated `access` gives every person of the repository `'edit'`
- `access` in a repository a user owns is refused at check, since GitHub gives a user no team
- Plans read each team's members through GitHub's client under the App, which holds the organization's members read

| [INDEX] | [ROLE]    | [STATE]                | [TAILNET]                          | [ACTS]                                     |
| :-----: | :-------- | :--------------------- | :--------------------------------- | :----------------------------------------- |
|  [01]   | `'view'`  | Recipient of its units | Observation's service addresses    | `plan`, `logs`, `connect telemetry`        |
|  [02]   | `'edit'`  | Recipient of its units | SSH `check` to its machines, parts | Every act but `unlock`, `delete`, `rotate` |
|  [03]   | `'admin'` | Recipient of its units | SSH `check` to its machines, parts | Every act on the environment               |

- Each person's first command writes their recipient into `account`'s manifest under the GitHub login they name, held apart from the sealing set
- Applies seal to a held recipient once `access` gives its login a role, so a merged change decides each recipient
- Each person's tailnet login is their GitHub login at `@github`, Tailscale's name for a GitHub sign-in, written into `account`'s policy fragment as a grant
- Persons with no tailnet login of that name are printed by each plan, holding their state reach alone
- Grant and membership changes reconcile at each apply: recipients and policy grants of its units, and no other environment's
- Doppler's reach is its workplace's own membership, which `access` writes nothing of, since a Doppler user holds no GitHub login
- People leaving every grant leave the recipients at that apply, and its plan names each record they could open, for `zirbana rotate`
- Acts a role lacks are refused before they start, the engine reading the role of the login the opening identity's recipient names
- Plans without a recipient cannot open state, and connections without a grant are refused by the tailnet
