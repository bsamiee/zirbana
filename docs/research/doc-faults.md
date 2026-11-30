# [DOC_FAULTS]

Statements of `docs/BRIEF.md`, `docs/SHAPE.md`, `docs/design/`, `README.md`, and `CLAUDE.md` that the owner's rulings of 2026-11-29, `docs/research/foundations.md`, the code, or another doc refute, each under the task of `docs/PLAN.md` that fixes it. Each entry reads `<location>: <fault> -> <fix>`, and a task's commit deletes its entries. Contradictions between docs sit under the task that writes the lower doc, and the higher doc's statement stands unless the owner rules otherwise.

Line numbers are those of `5f157c0`, which `docs/SHAPE.md`, `README.md`, and `CLAUDE.md` still hold. Faults of ARCHITECTURE, STANDARD, and PLAN closed with `dbb274a`, `d92042e`, and PLAN's rebuild, and the BRIEF faults left are those `f802bc9` did not carry.

## [01]-[SHARED_TERMS]

B4 checks that each shared term is defined in one file of `docs/design/` and used by the others:
- `model.md`: address, operation, action, cause, step, plan, journal entry, edge, endpoint, its bound, and the kinds as kinds
- `document.md`: refusal and its relations, `By`, identity `<kind>:<name>`, names, durations
- `declaring.md`: interface description, builder roles, attach protocol records
- `backend.md`: form, slot, `forms`, `members`, `scheduling`, `local` as an environment
- `apps.md`: connection properties and `ZIRBANA_` variables
- `catalog.md`: share procedure, spelling, category interface
- `vendors.md`: vendor module, vendor kind, credential variable, ownership mark, capability matrix row
- `queues-and-streams.md`: work schema, lease, delivery token, home, relay role
- `relay.md`: relay
- `integrations.md`: vendor event
- `placement.md`: placement record, memory budget, store filesystem, project limit
- `network.md`: tailnet, service address, route, edge form, certificate
- `keep-and-lifetimes.md`: `keep`, readiness, lifetime, deadline
- `docker.md`: labels `zirbana.*`, config hash
- `daemons.md`: supervisor, engine folder, housekeeping
- `local.md`: session process, session label
- `state.md`: unit, manifest, lineage, serial, lock and takeover, unresolved outcome
- `data-movement.md`: window, move, cutover, restore
- `delivery.md`: release, release manifest, workflow file

## [02]-[FAULTS]

### [02.1]-[A6]

- `BRIEF.md:120`: "a cluster driver added late changes no shape" -> machines or a cluster belong to the model and the first release
- `BRIEF.md:132`: Dagger row takes "One schema as the generator's only input" -> one description as every generator's only input
- `BRIEF.md:144`: Compose row takes "Observed state, reconcile, and executor as stages" -> observed state reconciled into operations, each with a cause
- BRIEF's category table: signed playback, SMS, connection drain, metered usage, over-the-air updates, and Regions stand uncommitted
  - Fix: committed with the other A6 entries under the owner's approval

### [02.2]-[DS8]

- `delivery.md:34`: `cargo xtask bump` reads each action's commit through GitHub's client, where `xtask` names no generated client -> action pins through `vendors`' `bump` binary
- `valkey.md:17-18`: kept requests share one server and refuse each other's writes once one fills its memory -> a Valkey server per `kv()` request
- `data-movement.md` [03]: where `backup` names no vendor and the state vendor is R2, backups sit in an unversioned bucket no lock holds -> one stated default target
- Vendor-only categories (payment events, push, vendor models, DNS zones) state no form for a request naming no vendor -> one default rule
- BRIEF categories with no design section: SMS, signed playback, over-the-air updates, standbys, change capture, exports
  - Fix: a section each in `integrations.md`, `network.md`, `gateways.md`, `postgresql.md`, `catalog.md`, and `analytical.md`

- SHAPE settles no request word for SQLite, fixed egress, change capture, exports, signed playback, SMS, or over-the-air updates
  - Fix: the word each design section states
- `backend.md:52`: `DIGITALOCEAN_TOKEN` -> `DIGITALOCEAN_ACCESS_TOKEN`, the variable `doctl` and `secrets.md` read
- `adopt`, which ARCHITECTURE names, is missing from `commands.md` -> its command form
- `keep-and-lifetimes.md`: `'on-failure'` and `attempts` refused on a container under `'machine'` -> held, as BRIEF [10] closes gaps
- `webhooks` gives 2 values the one name `URL`, the send link and the relay management API -> one name each

### [02.3]-[B4]

- `README.md:3`: "a whole backend" -> BRIEF's opening sentence: backend and infrastructure, one tool in place of those a company combines
- `README.md:3`: "background processes" -> daemons
- `README.md:5`: "`docs/ARCHITECTURE.md` section 06" -> the tree by its section title, and `docs/design/`
- `CLAUDE.md:31`: the `docs/DESIGN.md` row -> `docs/design/`, one file per subject at the same rank
