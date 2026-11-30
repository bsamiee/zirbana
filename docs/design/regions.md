# [REGIONS]

Locations of machines, one environment reaching over many locations, residency that binds every store an environment holds to one jurisdiction, cells as environments per jurisdiction, and what crosses between them.

## [01]-[LOCATIONS]

Each machine's location is its vendor value's region, and its country is the mapping of that region its vendor module holds:
- Each machine vendor module maps every known region to its ISO 3166-1 alpha-2 country, data `cargo xtask bump` writes beside its regions
- Regions written as text outside the known names are refused by their vendor at planning, so no machine holds an unknown country
- Owned machines take their location from `country` of their `ssh` value, and one stating none holds no location
- Owned machines stating no `country` are refused under a `residency`, naming the machine and `country`
- Hosted forms map their own regions the same way: R2's jurisdictions, Neon's regions, and each vendor's region list in its module

One environment over many locations serves reach, with no residency:
- Placement spreads replicas over locations before machines, so each location holds a copy where its machines allow
- Each proxy balances over its location's replicas and fails over to every replica
- Stateful instances keep one primary, and their standbys follow the spread order
- Tunnels send each request to its nearest connector, and the self-hosted edge holds no nearest region, which `plan` states
- Cluster servers sit in one location, and agents anywhere on the tailnet
- Adding a location is one machine row, and every process with no `on` takes a replica there by the spread order

## [02]-[RESIDENCY]

`residency` of an environment names the jurisdiction every byte it stores stays inside, an ISO 3166-1 alpha-2 code or `eu`, the code ISO reserves for the European Union:
- `'eu'` holds every member state's country, and every other code its own country alone
- Machines of the environment must lie inside it, and a machine outside it is refused at planning, naming the machine, its region, and its country
- Every store, backup bucket, hosted form, mail region, and tried restore of the environment, copies included, takes a location inside it
- State holds plans, journals, records, and sealed credentials, never an app's data, so the one state bucket binds to no residency
- Each form takes the vendor's own guarantee for that jurisdiction: an R2 bucket takes R2's `eu` jurisdiction, never a location hint
- Vendors with no guarantee inside the jurisdiction are refused, naming the form, the jurisdiction, and the vendors that hold one
- R2 calls location hints a best effort and no guarantee, and holds jurisdictions `eu`, `us`, and `fedramp`
- So R2 serves `residency: 'eu'` and `'US'` and refuses every other code, and FedRAMP is a vendor guarantee apart from any residency
- Buckets under a jurisdiction answer at their own S3 endpoint, so `ENDPOINT` changes value and the property list holds
- Backblaze fixes one region per account, so B2 serves an environment whose residency holds that region
- Changes of `residency` are a move of every store they bind, which the plan derives and shows

Environments with no `residency` state no guarantee:
- Their stores take the location nearest their machines that each vendor offers, as a hint where the vendor holds hints alone
- `plan` prints each store's location and that no guarantee holds

Residency is stated, never derived from machines, since a guarantee is a promise a company makes to its customers, and machines placed for reach say nothing of one.

## [03]-[CELLS]

Cells are environments of their own, each holding its machines, stores, data, and releases, and residency for a tenant is a cell:
- Cells share the backend's apps, so every app runs in every cell with no app row changed
- Cells share a zone through `label`, each host prefixed by its cell's label, so a cell adds no zone
- One name routed from separate environments is refused, since its records or its Tunnel belong to one environment
- Each cell's users for that reason reach their cell's own names
- Which cell holds which tenant is a fact of the company's own product, kept in its data, and its app sends a tenant's users to their cell's names
- Cells can take another environment's directory, by `of` of their `identity` instance, and their plan states that sign-in data stays there
- Ledgers taking cells inside one region run an environment per cell in that region, each with its own `residency` where one binds it
- Each cell's apply is its own environment unit, so a failed cell's records hold no other cell's
- Release jobs run in the order `environments` lists, so an artifact a cell failed reaches no cell listed after it until a merge or rerun

## [04]-[SENDS]

Nothing crosses between environments but what a vendor carries:
- Queues and streams sit in their receiver's database of one environment, so a send never crosses to another environment
- Each cell's mail sends from `mail-<label>.<zone>` through the sending form of its own `forms`, in a region inside its residency
- Each vendor account's event destination belongs to one environment, and a second environment subscribing that account is refused by name
- Companies receiving one vendor's events in more cells than one take a vendor account per cell, as payment vendors offer one per region
- Telemetry of each cell stays in its own telemetry instance, inside its residency

## [05]-[GROWTH]

Adding a region is one value or one environment, and the plan derives the move:

| [INDEX] | [GROWTH]        | [WRITES]                                                      | [PLAN_DERIVES]                    |
| :-----: | :-------------- | :------------------------------------------------------------ | :-------------------------------- |
|  [01]   | Reach elsewhere | One machine row in another region                             | Replicas, proxy, Tunnel connector |
|  [02]   | Residency       | `residency` of the environment                                | Move of every store outside it    |
|  [03]   | Tenant cell     | `environment('<name>', { zone, label, residency, machines })` | Every app, store, and route       |

- App rows, app code, and tests change at no growth
- New cells take their first release from the backend's apps at their first apply, and their stores start empty

## [06]-[RESTORES]

Tried restores of an environment with a `residency` run where the data may go:
- Each runs on an expiring machine of the environment's own machine vendor in its location, sized from the backup, never on a production machine
- Expiring restore machines need a vendor billing by the hour or finer whose destroy stops billing
- Environments of owned machines alone restore on their owned machine with most room, which `plan` lists as shared with production for the restore's length
- GitHub-hosted runners sit outside every residency, so no tried restore of such an environment runs on one
- Environments with no `residency` take the hosted runner where the backup fits, else an expiring machine
