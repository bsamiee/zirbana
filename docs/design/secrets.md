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
- Records sit in `account`'s table of the state bucket, sealed to the same recipients as every state object
- Bare definitions with machines need no secret vendor

Doppler form:
- `doppler.project()` names the project named for the backend, which bootstrap reads and, where absent, the first apply makes by Doppler's `projects-create`, as it makes the state bucket
- Each environment's config is a resource of its environment unit, made by `configs-create`, its service token beside it
- `DOPPLER_TOKEN` opens the store, so it is a bootstrap input like the state vendor's credential, read from the invoking environment and never from the store
- `DOPPLER_TOKEN` of an apply is a workplace service account token, `dp.sa.`, of the Admin role, which makes projects, configs, and service tokens
- Service accounts belong to no person, so one token serves every operator's apply and CI's alike
- CI's config-scoped service token reads its own config alone
- Each named plan reads its environment's config through Doppler's generated client with `DOPPLER_TOKEN` alone
- Every answer also holds `DOPPLER_CONFIG`, `DOPPLER_ENVIRONMENT`, and `DOPPLER_PROJECT`, which the check reads past
- Empty values count as held

Wanted secrets, refused by name before any apply:
- Plans refuse each wanted secret the store lacks as missing, naming the secret and its first reader in document order
- Wanted secrets are each app's `secret()` where it has a process, each owned machine's key, and each vendor credential a later operation reads
- Plans refuse what an apply would lack, since each wanted kind is one an operation of that plan reads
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

What each credential's successor is:

| [INDEX] | [CREDENTIAL]            | [SUCCESSOR]                                                | [RETIRED_BY]                     |
| :-----: | :---------------------- | :--------------------------------------------------------- | :------------------------------- |
|  [01]   | PostgreSQL share role   | Other login role of the pair, `<role>` or `<role>_clone`   | `NOLOGIN`, each session ended    |
|  [02]   | Valkey share user       | Second password, `ACL SETUSER <user> ><password>`          | `ACL SETUSER <user> <<password>` |
|  [03]   | SeaweedFS or RustFS key | Second access key of one identity and policy               | Old key deleted                  |
|  [04]   | R2 token, B2 key        | New token or key of one scope and mark                     | Old one deleted                  |
|  [05]   | Doppler service token   | New token of one config, in its GitHub environment         | Old token revoked                |
|  [06]   | Owned machine SSH key   | New key in the baseline's marked `authorized_keys`         | Old key's line removed           |
|  [07]   | K3s server token        | `k3s token rotate` on a server, the store's value replaced | Old token refused                |
|  [08]   | CI's age identity       | New identity, its recipient in every manifest              | `ZIRBANA_AGE_KEY` replaced       |

- PostgreSQL holds one password per role, so a share alternates between its login role and `<role>_clone`, AWS's alternating users, its values naming the newer
- Clone is `IN ROLE` its role with `ALTER ROLE … SET role` to it, so each object it creates is its role's and the pair never owns apart
- Each login role takes the share's connection bounds, and the overlap lasts the release's bake, which `plan` prints
- Valkey users hold more than one password, so its share keeps one user
- Values a person or a vendor issued rotate by a person's act in the store, and a changed value's fingerprint starts a release, as a setting does
- Expiring vendor tokens print their days left at each plan, read from their vendor's verification, and the drift issue names each within 14 days
- Keys encrypting stored data keep their predecessor while its data lives: pgBackRest's passphrase changes by a new repository path and full backup
- Old paths keep their passphrase until the horizon passes their last set
- Records and state objects are sealed to the recipients at their write, and a changed set reseals the next checkpoint and each record, as SOPS does
- Secret store moves copy each record into the target and verify its fingerprint, then plans read the target and the source's records go

## [06]-[OPERATOR_ACCESS]

People who act on an environment are the repository's owners and collaborators, or its organization's members, and `access` narrows them:

```typescript
environment('production', {
    access: [grant('platform', 'edit'), grant('support', 'view')],
});
```

- `grant(team, role)` takes a team slug of the repository's organization and a role of Kubernetes' default user roles: `'view'`, `'edit'`, or `'admin'`
- GitHub's Read, Write, and Admin and Doppler's Viewer, Collaborator, and Admin hold the same steps, so each role maps onto both
- Unstated `access` gives every person of the repository `'edit'`
- `access` in a repository a user owns is refused at check, since GitHub gives a user no team
- Plans read each team's members through GitHub's client under the App, which holds the organization's members read

| [INDEX] | [ROLE]    | [STATE]                | [TAILNET]                          | [DOPPLER]    | [ACTS]                                     |
| :-----: | :-------- | :--------------------- | :--------------------------------- | :----------- | :----------------------------------------- |
|  [01]   | `'view'`  | Recipient of its units | Observation's service addresses    | Viewer       | `plan`, `logs`, `connect telemetry`        |
|  [02]   | `'edit'`  | Recipient of its units | SSH `check` to its machines, parts | Collaborator | Every act but `unlock`, `delete`, `rotate` |
|  [03]   | `'admin'` | Recipient of its units | SSH `check` to its machines, parts | Admin        | Every act on the environment               |

- Each person's recipient enters a manifest by a merged change naming their GitHub login, so a role reaches state by that login
- Each person's tailnet login is their GitHub login at `@github`, Tailscale's name for a GitHub sign-in, written into `account`'s policy fragment as a grant
- Persons with no tailnet login of that name are printed by each plan, holding their state reach alone
- Grant and membership changes reconcile at each apply: recipients, policy grants, and Doppler roles on its config, and no other environment's
- People leaving every grant leave the recipients at that apply, and its plan names each record they could open, for `zirbana rotate`
- Acts a role lacks fail where they reach: a plan without a recipient cannot open state, and a connection without a grant is refused by the tailnet
