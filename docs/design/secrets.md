# [SECRETS]

Secret values: those the engine generates, the secret store holding what a person or a vendor issued, each vendor's credential, and Docker's registry credential.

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
- Share credentials take 32 letters and digits: a login's by its spelling, a migrated database's also `<spelling>_owner`, a bucket key's 2 key words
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
- Each vendor's credential but the state vendor's, under the one variable its own client reads
- `DOCKER_AUTH_CONFIG`, where a planned pull is signed by a host no vendor's credential serves
- Each owned machine's SSH key, `ZIRBANA_MACHINE_<NAME>_KEY` with its name in upper snake case
- K3s's server token under `'cluster'`, and the GitHub App's key and webhook secret
- `secret()` whose variable is an owned machine's key's or `ZIRBANA_AGE_KEY` fails at check, naming both
- Under `local`, secret values come from the invoking environment's `ZIRBANA_<SETTING>`, and `DOCKER_AUTH_CONFIG` from it as Docker reads it

Secret store takes one form per backend:

| [INDEX] | [FORM]      | [STATED]                       | [HOLDS]                                                   |
| :-----: | :---------- | :----------------------------- | :-------------------------------------------------------- |
|  [01]   | Self-hosted | Default                        | Records in the state bucket, sealed to its recipients     |
|  [02]   | Doppler     | `doppler.project()` in `forms` | Project named for its backend, one config per environment |

Self-hosted form:
- Records sit in `account`'s table of the state bucket, sealed to the same recipients as every state object
- Bare definitions with machines need no secret vendor
- Operators are the repository's owners and collaborators, or its organization's members, recorded and changed by a plan line
- `access` of an environment narrows its operators by `grant(team, role)`

Doppler form:
- `doppler.project()` names the project named for the backend, which a person made before a first apply, and the engine reads it and never creates it
- Doppler refuses an unknown project at planning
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
|  [01]   | Wanted secret missing                 |   65   |
|  [02]   | Config Doppler lacks, with its reason |   65   |
|  [03]   | `DOPPLER_TOKEN` unset, naming it      |   78   |
|  [04]   | Token refused                         |   77   |
|  [05]   | Any other refusal or failed call      |   69   |
|  [06]   | Answer holding no object of text      |   76   |
|  [07]   | `DOCKER_AUTH_CONFIG` of another form  |   65   |

## [03]-[VENDOR_CREDENTIALS]

Each vendor holds one credential form, under the variable its own client or CLI reads, with no second name:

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
- Every credential but the state vendor's and CI's age identity is read from the secret store by name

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
