# [STATE]

Stored state: what units hold, the objects each unit keeps, the forms holding them, bootstrap, sealing, and the lock with its one takeover rule.

## [01]-[UNITS]

Each address belongs to one unit, which owns its records, its creation-only outputs, and its lock:

| [INDEX] | [UNIT]               | [HOLDS]                                                                                        |
| :-----: | :------------------- | :--------------------------------------------------------------------------------------------- |
|  [01]   | `account`            | State bucket, tailnet policy fragment, repository settings, GitHub App, CI's repository secret |
|  [02]   | `machine/<name>`     | One machine: its vendor objects, baseline, host key, tailnet join                              |
|  [03]   | `environment/<name>` | Instances, containers, daemons, routes, certificates, backup bucket, releases, CI's access     |
|  [04]   | `app/<name>`         | One app in every environment: processes, tasks, shares, artifacts                              |

- `<unit>` is written `account`, `machine/<name>`, `environment/<name>`, or `app/<name>`, the prefix of every object the unit keeps
- Code host objects join the unit their lifecycle follows, and no `repository` unit exists
- Repository settings, the GitHub App, and CI's age key secret exist once per backend, so `account` holds them
- Each environment's GitHub environment, its `DOPPLER_TOKEN` secret, and its runner registration end with that environment, so its unit holds them
- GitHub writes each Actions secret as its own object, `PUT /repos/{owner}/{repo}/actions/secrets/{name}` sealed to the repository's public key
- Secrets of separate units so never share one write
- Repository settings are one native document, written as `account`'s fragment through GitHub's generated client, and unstated fields stay untouched
- Units read another unit's records and creation-only outputs from its newest checkpoint, and only the owning unit writes them

## [02]-[OBJECTS]

One object table sits under each unit, `<backend>/<unit>/`, in either form:

| [INDEX] | [OBJECT]                 | [HOLDS]                                                             | [WRITTEN]                              |
| :-----: | :----------------------- | :------------------------------------------------------------------ | :------------------------------------- |
|  [01]   | `manifest`               | Lineage, serial, holder claim, journal head, checkpoint, recipients | Under `If-Match` of the version read   |
|  [02]   | `journal/<serial>/<seq>` | One `Request`, `Receipt`, or `Outcome` entry                        | Under `If-None-Match: *`, once         |
|  [03]   | `checkpoints/<serial>`   | Each last-applied record, creation-only outputs sealed in them      | Before the manifest raising its serial |
|  [04]   | `releases/<id>`          | Release manifest, in an environment unit alone                      | Under `If-None-Match: *`, once         |

Last-applied record of each address, removed addresses kept until their `Delete` closes:

| [INDEX] | [FIELD]           | [HOLDS]                                                                                 |
| :-----: | :---------------- | :-------------------------------------------------------------------------------------- |
|  [01]   | Physical identity | Each identity a system returned, both during a replacement                              |
|  [02]   | Ownership claim   | Unit owning the address, and its mutation scope                                         |
|  [03]   | Managed fields    | Values of the fields Zirbana manages, as applied, and a fingerprint per write-only path |
|  [04]   | Dependencies      | Addresses it needed at its apply, which order its `Delete`                              |
|  [05]   | Facts             | Retired mark, held major, recorded placement, the revision that applied it              |

- Managed fields are those a kind's render writes, never a mirror of the object, so a Docker object, daemon, share, or cluster object keeps few
- Observed fields are read again at every plan and never stored
- Rented machines keep their host key's public half from first boot, owned machines learn it at their first apply, and a changed key is refused
- Host keys compare by key data, since `ssh_key::PublicKey` equality reads a `.pub` file's comment
- Certificates are records of their route's name in their environment's unit, so one order per name serves every proxy
- Manifests hold no secret and are plain JSON, so any reader names a holder before opening a sealed object

Each `Request` entry holds its operation's address, action, ordinal, idempotency key, request fingerprint, and the key's validity:
- Timeouts, lost answers, and killed writers close as `Unresolved`, never `Failed`, since the call can have changed its system
- Retries of an `Unresolved` request run only on the vendor's recovery evidence: a key inside its validity, a receipt, a mark, or a recorded identity
- Operations with none of that evidence stop the run, naming its address, its request, and each evidence read

## [03]-[FORMS]

State of a backend takes one form, decided by what it holds:

| [INDEX] | [BACKEND]        | [FORM]                                       | [SEALED]                     | [LOCK]                                |
| :-----: | :--------------- | :------------------------------------------- | :--------------------------- | :------------------------------------ |
|  [01]   | `local` alone    | `state/<backend>/` of the engine's folder    | No, each file at mode 0600   | `File::lock` on the unit's `manifest` |
|  [02]   | Holding machines | Bucket `<backend>-state` at its state vendor | By `age`, the manifest aside | Holder claim in the manifest          |

File form:
- File form serves `local` alone, since a CI run applying on merge holds no file of a person's home
- Writes go to a temporary file beside their object at mode 0600, synced and renamed over it, and the folder is synced after
- `File::lock` runs on a blocking task, the operating system releases it when its process ends, and a second command wakes at its release
- Files stay unsealed, since a key file under the same home guards nothing a reader of that home lacks
- Records holding a field this engine does not read are refused naming the file, since a writer keeping an unknown field would drop it

Bucket form:
- Calls go through `aws-sdk-s3` with each endpoint, `request_checksum_calculation` at `when_required`, so an S3-compatible store takes each call
- Under R2 the endpoint is `https://<account>.r2.cloudflarestorage.com`, path-style, region `auto`
- R2's key id is the API token's id and its secret the SHA-256 hex of the token, read from the token's own verification
- Each call fails, naming the call, once its answer's head or a frame of its body takes over 30 s
- Runs holding locks of separate units never write one object, since each unit keeps its own table

Planning probes the bucket's conditional write before any lock rests on it:
- Probe is a `PUT` of `<backend>/check` under `If-None-Match: *`, then a `DELETE` of it
- Buckets answering with neither 200 nor 412 are refused by name: 501 as holding no lock, any other answer by its status and body
- R2 gave one writer 200 and the other 412 in every race of 2, and 412 to a third write on a held claim
- B2 answers 501 `NotImplemented` to every conditional write, so B2 holds no state and no app's bucket, and serves `backup` alone

## [04]-[BOOTSTRAP]

State opens from inputs read outside it, so nothing it stores is needed to open it:

| [INDEX] | [INPUT]                 | [OPERATOR_S_COMPUTER]                           | [CI]                                |
| :-----: | :---------------------- | :---------------------------------------------- | :---------------------------------- |
|  [01]   | State vendor credential | Invoking environment, the client's own variable | Repository secret of that variable  |
|  [02]   | Age identity            | Operating system's keychain                     | Repository secret `ZIRBANA_AGE_KEY` |

- State vendor is the vendor of the backend's own hosted object form in `forms`, which a backend with machines states with its first machine
- State bucket is no instance of the object storage category: bootstrap makes it at that vendor's account, outside every unit
- Environments moving their object storage to another form, self-hosted among them, move no state, since their `forms` serves their apps alone
- Changing the backend's own object form is a move of state the plan shows, fenced, copied, and verified like any move
- Environments with machines in a backend whose `forms` names no hosted object form are refused at check, naming their `machines`
- State vendor credential sits outside the secret store, since the self-hosted secret store's records sit in the state bucket
- Under R2 that credential is `CLOUDFLARE_API_TOKEN`, a token reaching exactly one account, and a token reaching more is refused naming the count

Bootstrap runs before any plan, in order:
1. Read both inputs, and refuse a missing one by its variable or keychain entry
2. Verify the credential, reading its account
3. Read bucket `<backend>-state` by its name, the vendor's documented read, and create it where absent
4. Probe its conditional write
5. Open `account`'s manifest, writing lineage, serial 0, and recipients where none exists
6. Record the bucket in `account` by an `Import` once state exists, so a lost record finds the bucket again by its name

## [05]-[SEALING]

Every object of the bucket form but a manifest is sealed by `age` to each recipient the manifest lists:
- Recipients are each operator's X25519 recipient and CI's, and no root key exists apart from them
- Each operator's identity is made at that person's first command and kept in the operating system's keychain
- Each operator's recipient enters the manifest by a merged change, its plan line naming the person
- CI's identity is made by the first apply, written as repository secret `ZIRBANA_AGE_KEY` by `account`, and only its recipient is kept
- Changed recipient sets seal the next checkpoint to the new set, and entries are sealed to the set at their write
- Identities decrypt from their own bytes held in memory, never from `ssh-agent`, a security key, or the Secure Enclave, which `age` reads none of
- Kept secrets are `secrecy` types read through `expose_secret` where they are sent, so `Debug` of a record prints nothing of them

## [06]-[LOCKS]

Each unit an apply mutates has one lock, the holder claim of its manifest, shaped as Kubernetes `Lease`:

| [INDEX] | [FIELD]       | [HOLDS]                                                     |
| :-----: | :------------ | :---------------------------------------------------------- |
|  [01]   | `holder`      | User, host, engine version, command, and the run's identity |
|  [02]   | `lease`       | 15 s, kube-controller-manager's lease duration              |
|  [03]   | `acquired`    | When this holder took the claim                             |
|  [04]   | `renewed`     | Last renewal                                                |
|  [05]   | `transitions` | Count raised at each change of holder                       |

- Holders renew every 2 s, kube-controller-manager's retry period, and stop starting operations once 10 s, its renew deadline, pass with no renewal
- Times are the bucket's own: a lapse reads the manifest's `Last-Modified` against the answer's `Date`, so no computer's clock decides one
- Each `Request` is accepted by a manifest write under `If-Match` before its call, batched for operations ready together, so a holder whose claim moved starts no call
- Applies lock each unit they mutate before the basis check, in one order: `account`, then machines, environments, and apps by name
- One order of locks lets no apply wait on another that waits on it
- Units a plan only reads take no lock and stay pinned by `(lineage, serial)`
- Housekeeping's certificate renewal takes its environment unit's lock alone
- Runs meeting a live claim of another holder exit 75, naming the holder and when its lease lapses

Takeover follows one rule, whoever held the claim:
1. Claim lapses once its lease passes from `renewed` with no renewal
2. Taker writes the manifest under `If-Match` of the version it read, as holder, `transitions` raised
3. Old holder's next manifest write fails its `If-Match`, so it accepts no further `Request`
4. Every accepted `Request` with no `Outcome` plans a `Read` with cause `Pending`, since a lapsed lease proves no earlier change finished
5. Recovery then replays, polls, finds a mark, or stops naming the address, as the journal's recovery states

- Code hosts reporting a run finished take over nothing early, since a vendor holds a call the run sent after the run ends
- `zirbana unlock <unit>` runs the rule with no apply after, printing the holder it replaced and each request left `Pending`, or `lock <unit>: absent`
- Claims whose holder this engine cannot read lapse all the same, the read's failure printed in place of the holder
- Backends whose state sits in files hold no claim, so `unlock` of one exits 64, and an unset state vendor credential exits 78

## [07]-[TRIALS]

| [INDEX] | [RISK]                              | [TRIAL]                                                                                           |
| :-----: | :---------------------------------- | :------------------------------------------------------------------------------------------------ |
|  [01]   | Killed writer loses a change        | Kill a run between a vendor create and its `Outcome`: the next run plans a `Read`, one object     |
|  [02]   | Old holder calls after takeover     | Stop a holder's renewals mid-apply: its next acceptance fails, and the taker plans each `Pending` |
|  [03]   | Concurrent runs race one unit       | Concurrent applies of one unit: one claim, every entry accepted through the manifest              |
|  [04]   | `aws-sdk-s3` defaults break a store | Manifest, entries, and checkpoints on R2, SeaweedFS, and RustFS at `when_required`                |
|  [05]   | Moved object form moves state       | Environment's object storage moved to SeaweedFS: no state object changes                          |
