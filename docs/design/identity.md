# [IDENTITY]

Who signs in, what each one may do, which device or machine is which, and the record of every act, each a category of an environment with no credential in an app's code.

## [01]-[DIRECTORY]

Identity is a category an app asks for, served by Zitadel, its image pinned by digest and serving on 8080, each app taking a project and its clients. Each identity request states the protocol role its app holds:

| [INDEX] | [REQUEST]                           | [ROLE]                             | [ADDS]                                                   |
| :-----: | :---------------------------------- | :--------------------------------- | :------------------------------------------------------- |
|  [01]   | `identity()`                        | Resource server that checks tokens | `ISSUER`, `DISCOVERY_URL`, `JWKS_URL`, `AUDIENCE`, `TLS` |
|  [02]   | `identity({ callback })`, a process | Confidential sign-in client        | `CLIENT_ID`, `CLIENT_SECRET`, `CALLBACK`, `SCOPES`       |
|  [03]   | `identity({ callback })`, `files`   | Public sign-in client with PKCE    | `CLIENT_ID`, `CALLBACK`, `SCOPES`                        |
|  [04]   | `identity({ native: [...] })`       | Native client of listed redirects  | `NATIVE_CLIENT_ID`                                       |

- `AUDIENCE` is the app's project, and every role a request states sits in that one project
- `SCOPES` holds `openid`, `profile`, `email`, and `urn:zitadel:iam:org:project:id:<id>:aud` of each identity-holding app whose process it names
- User tokens from one app hold no audience of another project without that scope
- Every client and machine user the engine makes issues JWT access tokens, since one made with no token type issues opaque ones
- Apps that sign no one in take a project for their audience and no client, since a client with no served redirect is a second meaning
- `native` redirects meet the redirect rule, as Zitadel refuses a native client's `http` redirect to a host other than `localhost` or a loopback
- Client kinds are protocol roles, and public clients hold no secret, so a `files` app is the one case where a base decides
- Directory values sit on `instance(identity, '<name>', { logins, organizations, of })`, `logins` defaulting to `passkey` and `password`
- Directory hosts are routes whose target is `identity` passed uncalled
- Passkey prompts and authenticator apps show the name mail shows, set as Zitadel's `WebAuthNName` and OTP `Issuer`, which default to `ZITADEL`

Joins the engine makes from those requests, each through Zitadel's v2 API under an id the engine draws and records, and found again by that id:
- Each app takes a project, its id the `AUDIENCE`, and each sign-in request a client in it
- Client redirects are `https://<host><callback>` for each route reaching its app, and `http://localhost:<port>` under `local`
- Directory's store is PostgreSQL instance `identity-main` of its own, and its login UI runs beside it
- Directory's host is `route(identity, ...)`, else `auth` with the environment's `label`, and that host is its issuer and its passkeys' domain
- Social logins come from `logins`, each provider's client read from the secret store, and `plan` prints the callback each vendor's console takes
- Google and GitHub expose no API that sets an OAuth client's redirect, so a person enters that callback once in each console
- Preview copies register their own redirects in their environment's directory through the same calls

Directory forms:
- Zitadel is the one form, since no move into Zitadel Cloud keeps passkeys, machine keys, history, or client ids
- Host changes of a directory holding passkeys are refused by name, since a passkey binds to its requested domain
- Tenant SSO is Zitadel organizations, each with its SAML or OIDC identity providers
- SCIM in is Zitadel's `/scim/v2/{orgId}` under a bearer token, users without groups

## [02]-[CALLS_BETWEEN_APPS]

Apps naming another app's process under `needs`, where both hold `identity`, receive under that key the target's `AUDIENCE` and a credential:
- Credential is `CLIENT_ID` and `CLIENT_SECRET` of a Zitadel machine user the engine makes per caller and target
- Machine users take a token by client credentials with scope `urn:zitadel:iam:org:project:id:<id>:aud`, which puts the target's project in `aud`
- OIDC applications cannot use the client credentials grant, so a call with no user holds a machine user's token

## [03]-[DIRECTORY_EVENTS]

`events` of `identity({ events })` lists the directory events its app receives: `user.created`, `user.changed`, `user.deactivated`, `user.reactivated`, `user.removed`, `organization.created`, `organization.removed`, `grant.changed`, each `{ id, type, user, organization, at, claims }`:
- Relay's reader lists Zitadel's `ListEvents` ascending by creation date from one microsecond before the date it keeps, 1,000 events a page
- `from` takes events strictly after it, so that microsecond holds the kept date's own events
- It drops each event at that date whose aggregate id and sequence it already took, since `ListEvents` exposes no global position
- Zitadel drains its writers in progress by an advisory lock before it answers, and answers no event positioned past its own clock
- No event so commits behind a read's kept date
- Events map to their category's names and OIDC's standard claims (`email`, `name`, `given_name`), so a member change changes no handler
- Zitadel's Actions targets carry no event an app receives, since they retry nothing and stop past five minutes

## [04]-[AUTHORIZATION]

Authorization is a category, apart from identity: identity states who calls, and authorization what each caller may do, with no role claim in a token:

| [INDEX] | [PIECE]   | [FORM]                                                                               |
| :-----: | :-------- | :----------------------------------------------------------------------------------- |
|  [01]   | Request   | `authorization(name, { model })` under `needs`, named so apps share one by its value |
|  [02]   | Member    | OpenFGA, its default and one member, over PostgreSQL instance `authorization-main`   |
|  [03]   | Share     | One OpenFGA store per request, a model written at an apply that changes it           |
|  [04]   | Record    | `URL`, `STORE_ID`, `MODEL_ID`, `TOKEN`, `TLS`                                        |
|  [05]   | App reads | `Check`, `ListObjects`, and tuple writes through OpenFGA's own SDK of its language   |

- `model` holds types, each a record of relations, in the constructs of OpenFGA's model schema 1.1
- Relations are `direct([...])`, `computed(relation)`, `tupleToUserset(tupleset, relation)`, and `union`, `intersection`, or `difference` of them
- Each model change writes a new model by `WriteAuthorizationModel`, which OpenFGA keeps immutable under a new id
- Plans compare the wanted model with the store's latest, since OpenFGA makes a new id at every write, so an unchanged model writes nothing
- Readers on an older `MODEL_ID` keep answering until their release rolls
- Changes removing a type or relation a stored tuple names are refused at planning, naming the count of such tuples
- Tuples are the app's data, and no row of the definition holds one
- Relationship checks hold roles too, as a `member` relation of an organization type, so tenant permissions take no second form
- OpenFGA publishes its API as Swagger 2.0, so the engine's calls go through its generated client

## [05]-[DEVICES]

Device identity is a certificate per device, issued by a certificate authority of the environment:
- `devices()` under an app's `needs` makes the app its environment's enrolling service, served by step-ca on PostgreSQL instance `devices-main`
- Its record holds `URL`, `ROOT`, `PROVISIONER`, and `PROVISIONER_KEY`, with which app code signs one enrollment token per device
- Devices take a certificate by that token, and renew it before its end with the certificate itself, so no device holds a long-lived secret
- Its root is the authority every device-facing server requires, the MQTT broker's among them, so no CA file enters the definition
- Revocation is step-ca's, by serial, which alone blocks only a renewal, so each certificate names step-ca's CRL in `crlDistributionPoints`
- Each revocation regenerates step-ca's CRL, and a timer the engine keeps beside the broker reloads it into `crlfile` each minute by `SIGHUP`
- Revoked devices' next connections after that reload are refused, and a connection open at revocation lasts until it closes

## [06]-[MACHINES]

Machine identity holds what each machine and CI present:
- Machines present the SSH host key the engine generated, a fact of its baseline, and their tailnet node key through their auth key
- CI presents Tailscale's workload identity federation, with no stored Tailscale secret
- Calls between apps present a machine user's token, and no app holds a machine's key

## [07]-[AUDIT]

Every environment holds one audit log with no row, an append-only record of who did what and when:

| [INDEX] | [SOURCE]  | [WRITES]                                                                     |
| :-----: | :-------- | :--------------------------------------------------------------------------- |
|  [01]   | Engine    | Each act's record: actor, commit, plan, each operation's address and outcome |
|  [02]   | Directory | Sign-ins, grants, and changes of users and organizations, through the reader |
|  [03]   | App       | Each event app code sends through `audit()` under its `needs`                |

- `audit()` gives a send link, a private queue of its app whose one worker is the relay, so an event commits with the change it records
- Relay writes the events it accepted in each hour as one object into its environment's audit bucket, locked with `lock: true` and expiring after 400 days
- Late events enter the object of the hour the relay accepted them, so no written object changes
- Locked objects refuse every delete and overwrite through an app's key or the relay's before their end
- Admin tokens can remove a bucket's lock rule, which the daily drift job reports as `Drifted` on the audit bucket
- Each event also enters the log store under stream `zirbana.audit`, read by `zirbana logs` and the observation interface
- Events hold `{ actor, action, target, at, data }`, `actor` a user, a machine user, or an operator, and `data` app JSON
- Retention is fixed at 400 days, a year and its review month, and a company needing longer copies its bucket, which every form allows
