# [STATE]

Stored state: what units hold, the objects each unit keeps, the forms holding them, bootstrap, sealing, and the claims of each unit with their one takeover rule.

## [01]-[UNITS]

Each address belongs to one unit, which owns its records, its creation-only outputs, and its claims:

| [INDEX] | [UNIT]                          | [HOLDS]                                                                                            |
| :-----: | :------------------------------ | :------------------------------------------------------------------------------------------------- |
|  [01]   | `account`                       | State bucket, tailnet policy fragment, repository settings, GitHub App, CI's repository secrets    |
|  [02]   | `machine/<name>`                | One machine: its vendor objects, baseline, host key, tailnet join                                  |
|  [03]   | `environment/<name>`            | Instances, containers, daemons, routes, certificates, backup bucket, releases, runner registration |
|  [04]   | `environment/<name>/app/<name>` | One app in one environment: processes, tasks, shares                                               |
|  [05]   | `app/<name>`                    | One app's artifacts, each keyed by its rebuild hash and platform                                   |

- `<unit>` is written as the table names it, the prefix of every object the unit keeps
- Apps hold a unit per environment, so applies of one app in separate environments claim no unit in common but `account`, which both read under shared claims
- Each pull request's copy holds units of its own, its environment's name joined with `pr-<number>`, removed with the copy
- Code host objects join the unit their lifecycle follows, and no `repository` unit exists
- Repository settings, the GitHub App, and CI's repository secrets exist once per backend, so `account` holds them
- Each environment's runner registration ends with that environment, so its unit holds it
- GitHub writes each Actions secret as its own object, `PUT /repos/{owner}/{repo}/actions/secrets/{name}` sealed to the repository's public key
- Secrets of separate units so never share one write
- Repository settings are one native document, written as `account`'s fragment through GitHub's generated client, and unstated fields stay untouched
- Units read another unit's records and creation-only outputs from its newest generation, its checkpoint and the chain after it, under a shared claim
- Only the owning unit writes its records

## [02]-[OBJECTS]

One object table sits under each unit, `<backend>/<unit>/`, in either form:

| [INDEX] | [OBJECT]                      | [HOLDS]                                                         | [WRITTEN]                            |
| :-----: | :---------------------------- | :-------------------------------------------------------------- | :----------------------------------- |
|  [01]   | `manifest`                    | Lineage, serial, exclusive claim, chain, checkpoint, recipients | Under `If-Match` of the version read |
|  [02]   | `journal/<serial>/<id>`       | One `Request`, `Receipt`, or `Outcome`, its id drawn once       | Created once                         |
|  [03]   | `checkpoints/<serial>/<id>`   | Each last-applied record, creation-only outputs sealed in       | Created once, before its manifest    |
|  [04]   | `claims/<run>`                | One shared claim, its holder and renewal                        | By its holder alone                  |
|  [05]   | `releases/<id>`               | Release manifest, in an environment unit                        | Created once                         |
|  [06]   | `edge`                        | Edge lease of its checks, in an environment unit                | Under `If-Match` of the version read |
|  [07]   | `lease/<instance>`            | Primary's lease of a PostgreSQL instance under `'machine'`      | Under `If-Match` of the version read |
|  [08]   | `artifacts/<hash>-<platform>` | Digest, platform, and archive of one artifact, in an app unit   | Created once                         |

Created once is the form's conditional create, and a reseal alone writes such an object again, under the version it read.

Journal:
- Entries are accepted once a manifest write appends their id to the chain
- Entries outside the chain, from a run stopped between both writes, are read past and removed at the next checkpoint
- Checkpoints carry each `Request` with no `Applied` or `Failed` outcome into the new chain, with its `Receipt` and a recorded `Unresolved`
- Carried entries are written again under `journal/<new serial>/` before the old serial's entries are pruned
- Manifests name their checkpoint's key and digest, so a checkpoint a stalled run wrote is read by no one and removed at the next checkpoint
- Artifacts take no claim: equal keys hold one artifact, so a second write's `412` leaves the first

Last-applied record of each address, removed addresses kept until their `Delete` closes, and a retired address holding data until `zirbana delete` removes its data:

| [INDEX] | [FIELD]           | [HOLDS]                                                                                 |
| :-----: | :---------------- | :-------------------------------------------------------------------------------------- |
|  [01]   | Physical identity | Each identity a system returned, both during a replacement                              |
|  [02]   | Ownership claim   | Unit owning the address, and its mutation scope                                         |
|  [03]   | Managed fields    | Values of the fields Zirbana manages, as applied, and a fingerprint per write-only path |
|  [04]   | Dependencies      | Addresses it needed at its apply, which order its `Delete`                              |
|  [05]   | Facts             | Retired mark, held major, recorded placement, the revision that applied it              |

- Managed fields are those a kind's render writes, never a mirror of the object, so a Docker object, daemon, share, or cluster object keeps few
- Observed fields are read again at every plan and never stored
- Retired addresses keep their physical identities, storage, and backup references, which `zirbana delete` reads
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

| [INDEX] | [BACKEND]        | [FORM]                                       | [SEALED]                 | [CLAIMS]                          |
| :-----: | :--------------- | :------------------------------------------- | :----------------------- | :-------------------------------- |
|  [01]   | `local` alone    | `state/<backend>/` of the engine's folder    | No, mode 0600            | `File::lock`, `File::lock_shared` |
|  [02]   | Holding machines | Bucket `<backend>-state` at its state vendor | By `age`, manifest aside | In the manifest and `claims/`     |

File form:
- File form serves `local` alone, since a CI run applying on merge holds no file of a person's home
- Each unit's `lock` file sits beside its `manifest` and is never replaced, since a rename over a locked file leaves its lock on the file it replaced
- Writes go to a temporary file beside their object at mode 0600, synced and renamed over it, and the folder is synced after
- `File::lock` takes a mutated unit and `File::lock_shared` a unit read, each on a blocking task
- Operating systems release a lock when its process ends, and a waiting command wakes at its release
- Files stay unsealed, since a key file under the same home guards nothing a reader of that home lacks
- Records holding a field this engine does not read are refused naming the file, since a writer keeping an unknown field would drop it

Bucket form calls each vendor's own client with its own conditional write, never the S3 front a backend's machines run, since that front reads its keys from state:

| [INDEX] | [FORM]             | [CLIENT]               | [CREATE_ONCE]                    | [REPLACE_THE_VERSION_READ]            |
| :-----: | :----------------- | :--------------------- | :------------------------------- | :------------------------------------ |
|  [01]   | `cloudflare.r2()`  | `aws-sdk-s3`           | `If-None-Match: *`               | `If-Match` of its `ETag`              |
|  [02]   | `aws.s3()`         | `aws-sdk-s3`           | `If-None-Match: *`               | `If-Match` of its `ETag`              |
|  [03]   | `google.storage()` | `google-cloud-storage` | `ifGenerationMatch` of 0         | `ifGenerationMatch` of its generation |
|  [04]   | `azure.blob()`     | `azure_storage_blob`   | `If-None-Match: *` on `Put Blob` | `If-Match` of its `ETag`              |

- Cloud Storage takes `If-Match` and `If-None-Match` on a read alone and conditions a write on its generation, and Azure Blob speaks no S3 API
- `aws-sdk-s3` takes `request_checksum_calculation` at `when_required`, so each store takes each call
- Under R2 the endpoint is `https://<account>.r2.cloudflarestorage.com`, path-style, region `auto`
- R2's key id is the API token's id and its secret the SHA-256 hex of the token, read from the token's own verification
- Each call fails, naming the call, once its answer's head or a frame of its body takes over 30 s
- Runs holding claims of separate units never write one object, since each unit keeps its own table
- R2 takes 1 write a second to one key, so a holder writes its manifest at most once a second, a renewal joining the acceptance write that falls due

Bucket names:
- R2 names a bucket within its account, so its bucket is `<backend>-state`
- S3 and Cloud Storage names span every account, so there it is `<backend>-state-` and 8 hex digits of the SHA-256 over the account's id and the backend
- Azure's storage accounts span Azure, so its account is the first 16 letters and digits of the backend's name and those 8 hex digits, container `state`
- Names cut their backend part to the vendor's length, and no other account's bucket meets the name

Each apply probes the bucket's conditional write before its first claim, on an object of its own run, `<backend>/check/<run>`:
1. Create it once: the store answers 200
2. Create it once again: the store answers 412, so a store ignoring the condition fails here
3. Replace it under a version it does not hold: the store answers 412
4. Replace it under the version it holds: the store answers 200
5. Delete it

- Buckets answering otherwise are refused by name: 501 as holding no claim, any other answer by its step, status, and body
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
- Environments with machines in a backend whose `forms` names no hosted object form are refused at check, naming their `machines`
- State vendor credential sits outside the secret store, since the self-hosted secret store's records sit in the state bucket
- Under R2 that credential is `CLOUDFLARE_API_TOKEN`, a token reaching exactly one account, and a token reaching more is refused naming the count

Bootstrap opens state before any plan, reading alone:
1. Read both inputs, and refuse a missing one by its variable or keychain entry
2. Verify the credential, reading its account
3. Read the state bucket by its name, derived from the backend and that account, the vendor's documented read
4. Read `account`'s manifest

Where the bucket or `account`'s manifest is absent, `plan` prints their creation as `account`'s first operations and changes nothing, and `apply` runs them before any other:
1. Create the state bucket at the state vendor
2. Probe its conditional write
3. Write `account`'s manifest with lineage, serial 0, and recipients, created once, so of 2 first applies one opens the lineage and the other reads it
4. Record the bucket in `account` by an `Import`, so a lost record finds the bucket again by its name

Changing the backend's own object form moves state:
- Generated workflows name the state vendor in the variable of its credential, so the default branch's workflow file names where state sits
- Bootstrap finding no bucket at the declared vendor reads that file, and another vendor it names is a move's source, refused without its credential
- Fresh state opens only where that file names no state vendor or names the declared one, so no absent bucket opens a lineage beside one that exists
- Moves of state are fenced, copied, and verified like any move, and the plan shows each
- Moves write their target's vendor and bucket into the source's `account` manifest before the target exists, and copy `account`'s manifest last
- So a target bucket holding no `account` manifest is a move the source names, which the next bootstrap resumes
- That move runs from a person's computer holding both credentials, since CI holds the old vendor's alone until `account` writes the new one

## [05]-[SEALING]

Every object of the bucket form but a manifest is sealed by `age` to each recipient the manifest lists:
- Recipients are each operator's X25519 recipient and CI's, and no root key exists apart from them
- `age` writes a file key per object and authenticates its header and payload, so a changed byte fails the object's opening
- Each operator's identity is made at that person's first command and kept in the operating system's keychain
- Each operator's recipient enters the manifest held apart under the GitHub login they name, and joins the sealing set once `access` gives that login a role
- CI's identity is made by the first apply, written as repository secret `ZIRBANA_AGE_KEY` by `account`, and only its recipient is kept
- Entries are sealed to the set at their write
- Changed recipient sets reseal every object of their unit, carried entries, releases, and artifacts among them, before the manifest names the new set
- Rewrites go under `If-Match` of the version read, so a rollback or a recovery a new operator runs opens every object it reads
- Identities decrypt from their own bytes in memory, never through `ssh-agent` or an `age` plugin of a security key, since a plugin is a program apart
- Kept secrets are `secrecy` types read through `expose_secret` where they are sent, so `Debug` of a record prints nothing of them

## [06]-[CLAIMS]

Each unit an apply reaches holds its claim, shaped as Kubernetes `Lease`: exclusive in the unit's manifest where the apply mutates the unit, shared in `claims/<run>` where it reads it:

| [INDEX] | [FIELD]       | [HOLDS]                                                               |
| :-----: | :------------ | :-------------------------------------------------------------------- |
|  [01]   | `holder`      | User, host, engine version, command, and the run's identity           |
|  [02]   | `mode`        | `exclusive`, `shared`, or `waiting`, an exclusive claim held back     |
|  [03]   | `lease`       | 15 s, kube-controller-manager's lease duration                        |
|  [04]   | `acquired`    | When this holder took the claim                                       |
|  [05]   | `renewed`     | Bucket's `Date` of the answer before the holder's last renewing write |
|  [06]   | `transitions` | Count of the manifest raised at each change of exclusive holder       |

- Shared claims stand beside each other, and an exclusive claim stands alone
- Each shared claim is its own object its holder alone writes and renews, so readers never contend for the manifest R2 writes once a second
- Exclusive claims meeting shared ones are written into the manifest as `waiting`, and hold once a listing of `claims/` shows no live claim
- Shared claims write their object, then read the manifest again, and withdraw it to exit 75 where an exclusive or `waiting` claim stands there
- So a listing after `waiting` meets every reader that stays, and an environment apply waits on the app applies reading it, which run beside each other
- `account` takes an exclusive claim only when it changes, and a shared one otherwise
- Units read are also pinned by `(lineage, serial)` in the plan's basis
- Applies claim each unit they reach before the basis check, in one order: `account`, then machines, environments, and their apps by name
- One order of claims lets no apply wait on another that waits on it
- Holders renew every 2 s, kube-controller-manager's retry period, and stop starting operations once 10 s, its renew deadline, pass with no renewal
- Times are the bucket's own: a lapse reads a claim's `renewed` against the `Date` of the reader's answer, so no computer's clock decides one
- Each `Request` is accepted by a manifest write under `If-Match` before its call, batched for operations ready together, so a holder whose claim moved starts no call
- Calls a holder accepted before its claim moved can still reach their system after a takeover, since no state write fences a vendor call
- So a taker's call of such an address carries its native condition (an idempotency key, a name its system holds unique, an `ETag`), which a late call meets
- Certificate renewals of the daily maintenance job take their environment unit's exclusive claim alone
- Runs meeting another holder's live exclusive or `waiting` claim, or a shared run meeting a `waiting` one, exit 75, naming the holder and when its lease lapses

Takeover follows one rule, whoever held the claim:
1. Claim lapses once its lease passes from `renewed` with no renewal
2. Taker writes the manifest under `If-Match` of the version it read, its claim in place of the lapsed one, `transitions` raised for an exclusive one
3. Old holder's next manifest write fails its `If-Match`, so it accepts no further `Request`
4. Every accepted `Request` with no `Applied` or `Failed` outcome plans a `Read` with cause `Pending`, since a lapsed lease proves no earlier change finished
   - Lapsed shared and `waiting` claims accepted no `Request`, so their objects and entries are removed and nothing of theirs plans a `Read`
5. Recovery then replays, polls, finds a mark, or stops naming the address, as the journal's recovery states

- Code hosts reporting a run finished take over nothing early, since a vendor holds a call the run sent after the run ends
- `zirbana unlock <unit>` runs the rule over every lapsed claim of the unit with no apply after, printing each holder it removed and each request left `Pending`, or `lock <unit>: absent`
- Claims whose holder this engine cannot read lapse all the same, the read's failure printed in place of the holder
- Backends whose state sits in files hold no lease, so `unlock` of one exits 64, and an unset state vendor credential exits 78

## [07]-[TRIALS]

| [INDEX] | [RISK]                             | [TRIAL]                                                                                            |
| :-----: | :--------------------------------- | :------------------------------------------------------------------------------------------------- |
|  [01]   | Killed writer loses a change       | Kill a run between a vendor create and its `Outcome`: the next run plans a `Read`, one object      |
|  [02]   | Old holder calls after takeover    | Stop a holder's renewals mid-apply: its next acceptance fails, and the taker plans each `Pending`  |
|  [03]   | Concurrent runs race one unit      | Concurrent applies of one unit: one exclusive claim, every entry accepted through the manifest     |
|  [04]   | Read unit changes under an apply   | Environment apply beside 2 app applies reading it: it waits until both end, then holds             |
|  [05]   | Entry orphaned between both writes | Kill a run after an entry's write: the next run accepts a new id, and the checkpoint removes it    |
|  [06]   | Rename moves the file lock         | Processes of one unit across a manifest replace: the second waits on `lock`                        |
|  [07]   | Vendor's condition misread         | Manifest, entries, and checkpoints on R2, S3, Cloud Storage, and Azure Blob, each by its condition |
|  [08]   | Moved object form moves state      | Environment's object storage moved to SeaweedFS: no state object changes                           |
