# [BACKEND]

Every backend is one root value holding its private network, each category's form, its apps, and its environments, and every other fact of a backend is derived from those values.

## [01]-[ROOT]

Fields of the root, each holding what its writer stated:

| [INDEX] | [FIELD]        | [HOLDS]                                     | [UNSTATED]                                                |
| :-----: | :------------- | :------------------------------------------ | :-------------------------------------------------------- |
|  [01]   | `network`      | Tailnet value every machine and CI join     | None, refused once an environment has machines            |
|  [02]   | `forms`        | Form values, at most one per category       | Each category's self-hosted form                          |
|  [03]   | `apps`         | App values, from any module the root reads  | None                                                      |
|  [04]   | `environments` | Environment values beside `local`           | None                                                      |
|  [05]   | `local`        | `docker`, `containers`, and `daemons`       | Exists unstated, this computer                            |
|  [06]   | `displayName`  | Name each recipient and passkey holder sees | Each environment's zone, the backend's name under `local` |
|  [07]   | `timeout`      | Duration one act of the definition can take | The invoker's deadline alone                              |

- Backends with machines state `network` and an object storage form in `forms` with their first machine, so a second machine adds no row
- Check refuses an environment holding machines where `network` or an object storage form is missing, naming that environment's `machines`
- No field names the repository, the registry, a DNS account, or where stored state sits: each is a slot derived from the values above
- Backends with `local` alone state neither `network` nor `forms`, and their stored state sits in files under the user's home
- `local` holds `docker`, `containers`, and `daemons`, and `docker` holds `cpus`, `memory`, and `start`
- Fields enter `local` or `docker` only with a consumer that needs them
- `local` is an environment every backend has, its one implied machine is this computer, and no named environment takes the name `local`

Each change edits one small place:
- New machine: one `machine(...)` value in its environment's `machines`
- New environment: one environment value
- New app: one app value in the definition, in whichever module of its language the project keeps it, which the root's `apps` names
- New member of a category: one catalog member
- Self-hosted to hosted: one value in `forms` of the backend or an environment, or one `place` row, with the move the plan derives
- Machines to cluster: one word of `scheduling`, with the move the plan derives

## [02]-[SLOTS]

Each slot of the backend takes its form from the root's values, and no resolution reads which vendors a definition names:

| [INDEX] | [SLOT]              | [FORM_FROM]                                                        | [WITH_LOCAL_ALONE] |
| :-----: | :------------------ | :----------------------------------------------------------------- | :----------------- |
|  [01]   | Repository          | Git remote `origin` of the repository holding the definition       | Unused             |
|  [02]   | DNS                 | `zone` of each environment                                         | Unused             |
|  [03]   | Stored state        | Bucket `<backend>-state` at the backend's object storage form      | Files under home   |
|  [04]   | First backup target | Backend's object storage form                                      | Unused             |
|  [05]   | Registry            | Derived per `scheduling` of each environment                       | Unused             |
|  [06]   | Secret store        | Age records in the state bucket, or `doppler.project()` in `forms` | Files under home   |
|  [07]   | Private network     | `network`                                                          | Unused             |

- Each slot's value is recorded at the first apply and printed by that plan, and a later change of one is a move the plan shows
- Engine names each bucket it makes after the backend, so an object storage form under `forms` takes no bucket
- Key of the state bucket sits outside the secret store, since the secret store's self-hosted form is records in that bucket
- Secret store holds secret values, each vendor's credential but the state vendor's, and each owned machine's key
- Each vendor module reads one typed credential variable, the one its vendor's client reads (`DIGITALOCEAN_ACCESS_TOKEN`), and no field repeats one
- Under `'machine'` the registry is the deploying computer's, tunnelled to each machine over SSH, and under `'cluster'` it is K3s's own

Repository is the one Git remote `origin` names, imported and never created:
- No field holds its visibility or merge methods, so GitHub's live values of both stay
- Import reads its live values through GitHub's generated client, and the diff leaves each field no value states untouched, so no field is held aside

## [03]-[FORMS]

Form of a category for one instance follows one order, most specific winning:
1. Form value `on` of a `place` row that places that instance
2. Form value of its category under `forms` of its environment
3. Form value of its category under `forms` of the backend
4. Self-hosted form its member states for its environment's `scheduling`, or the sole form of a member that has one

- Request builders passed uncalled in an environment's `forms` (`bucket`) state their category's self-hosted form there, printed as their word
- That word overrides a hosted form the backend's `forms` names, with no machine constraint, and the plan derives the move
- Stored state stays at the backend's hosted object storage form whatever an environment states, so state and app buckets choose apart

- `forms` of the backend and of an environment, and `on` of a `place` row, are the one statement of a hosted form
- One value under the backend's `forms` moves one category in every environment with machines, and mail in its zone's environment with no `label` alone
- One value under an environment's `forms` moves its category there alone
- `forms` of an environment states only a form that differs from the backend's
- Form values under `on` move one instance: `place(postgres, { on: neon.postgres() })` puts one at its vendor, and `forms` keeps every other
- `place` rows whose `on` names machines hold their instance self-hosted on them, whatever `forms` states for its category
- Categories take their form from these values alone and never from which vendors a definition names elsewhere
- Resolver refuses a second form of one category in one `forms` list, backend or environment, as it resolves `local` or places an environment
- More than one member of one category in `members` is refused alike
- Form values under `on` outside their thing's category are refused at check, naming the row and the form
- Hosted forms ignore `scheduling`, and every self-hosted member has a form for each value of it
- Radius applies the same order to parameters, environment values overriding recipe-pack values, and Humanitec to definitions

Forms stated in one environment and read by every other would give a value a scope its field does not show. Resolving a category to the one vendor a document names let a backup bucket in staging refuse production's `bucket()` with no row of production changed, and Radius resolves a recipe from its environment's own table alone.

Consequences for a writer:
- App rows never name a form, vendor, machine, port of a part, or credential
- Every form of a category holds each of its options, so a change of form refuses no option, and a form lacking one is unfinished work of that form
- Hosted forms take the options of their vendor's service this product integrates, and no raw vendor API field passes through
- App-scoped categories no app requests create no instance and no share
- Environment categories every environment holds (backup, telemetry, audit log, edge) follow their defaults with no row

## [04]-[ENVIRONMENT]

Fields of an environment, each holding what its writer stated:

| [INDEX] | [FIELD]      | [HOLDS]                                                     | [UNSTATED]                                       |
| :-----: | :----------- | :---------------------------------------------------------- | :----------------------------------------------- |
|  [01]   | `zone`       | Zone value its routes, directory, and mail answer under     | No zone                                          |
|  [02]   | `label`      | Name prefixing each of its names                            | No label                                         |
|  [03]   | `each`       | `'pull-request'`, a copy per open pull request              | One environment, no copies                       |
|  [04]   | `machines`   | Machine values, each whole                                  | None                                             |
|  [05]   | `scheduling` | `'machine'` or `'cluster'`                                  | Absent from the document, read as `'machine'`    |
|  [06]   | `residency`  | ISO 3166-1 alpha-2 code, or `'eu'`                          | No guarantee                                     |
|  [07]   | `forms`      | Form values that differ from the backend's                  | Backend's                                        |
|  [08]   | `members`    | Member values                                               | Catalog defaults                                 |
|  [09]   | `backup`     | Object storage form, its bucket by position                 | `<backend>-<environment>-backup` at state vendor |
|  [10]   | `instances`  | Instance values                                             | Derived                                          |
|  [11]   | `apps`       | App identities, at least one                                | Every app of the backend                         |
|  [12]   | `place`      | `place` rows                                                | Derived and recorded                             |
|  [13]   | `routes`     | `route` rows                                                | Derived                                          |
|  [14]   | `settings`   | `set` rows, one per app                                     | Each app's own                                   |
|  [15]   | `containers` | Container values                                            | None                                             |
|  [16]   | `daemons`    | Daemon values                                               | None                                             |
|  [17]   | `oncall`     | Destination values                                          | Repository's issues                              |
|  [18]   | `access`     | `grant(team, role)` rows                                    | Repository's people                              |
|  [19]   | `window`     | `weekdays`, and whole UTC hours `start` and `end`           | Derived and recorded                             |
|  [20]   | `status`     | `{ subdomain }` of its public status page                   | No status page                                   |

- `machines` holds each machine value whole, its one home, and `on` of a `place` row and every other field naming a machine holds its identity
- Machines sit in one environment each, so no code collects machine values across fields
- `apps` is a list of at least one, and an empty list is refused at its path, since an empty list equals one left out and would mean every app
- Every app of a backend runs in every environment unless `apps` narrows it
- Entries of `apps` naming no app of the backend are refused at check
- `window` holds at least one weekday, and whole hours `start` and `end` from 0 to 23 that differ, `end` excluded, and any other is refused at its path

## [05]-[SCHEDULING]

`scheduling` is one field of an environment, `'machine'` or `'cluster'`:
- `'machine'`: each machine runs Docker Engine, and the engine places each thing on a machine with no scheduler
- `'cluster'`: the environment's machines are the nodes of one K3s cluster, and a scheduler places, restarts, and replaces containers
- Machines take their baseline from it: Docker Engine under `'machine'`, K3s under `'cluster'`
- It is stated once per environment, never per machine, instance, or app, and separate environments can differ
- App rows are identical under both values, and hosted forms ignore it
- `local` is `'machine'` on this computer, with its daemon and endpoint derived from that computer's operating system
- Changes of its value are moves the plan derives, holding both container ranges of the environment while they run
- `machine` names a kind and a value of `scheduling`, the one double use of a word

`'cluster'` belongs to the schema and the engine of the first release, since a model shaped without a cluster takes one only through a refactor.
