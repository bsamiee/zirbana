BASE: ebbb403. Target: `docs/research/behind/ahead-s7-gaps.md` with `tests/ahead/s7/shares.rs`, both uncommitted.

## 1. Verdict

`overturn` for the interface of section 2 and the suite's REFUSED group. The record cannot hold a structure hash atomically with the folder it names, and a hand-edited password passes `up` in silence. Draft F1, F3 and F4 hold, and a trial proves F3 and F4. Draft F2 holds but understates the fault.

## 2. Faults by harm

**F1 `decision`, `missing-join`, decision [462], gap [04.7][03], draft O3.** `CREATE DATABASE` commits outside the folder's transaction, so a hash in the store record fails either way:
- **Written before the folder:** a failed `003` leaves an empty database whose hash matches forever.
- **Written after:** the next `up` refuses the empty database forever, and no phase 06 command can drop it ([278]).

A `COMMENT ON DATABASE` issued last inside the folder's transaction commits and rolls back with the folder. In the trial the migrator, which owns the database and is no superuser, committed `H1`, and a failing second folder left `H1` in place, not `H2`.

Text: "[462] A structured share's folder transaction ends with `COMMENT ON DATABASE "n" IS '<hash>'`, read back through `shobj_description`; a database with no comment and no relation in its schemas takes the folder as fresh, and any other mismatch is refused by name".

Readers that change:
- `Share.structure` leaves `crates/store/src/record.rs:51` and `tests/fixtures/store-full.json`
- `shared` loses `made`, `Changed`, and its `Result`
- the refusal moves to the planner, over the observed comment

**F2 `decision`, `naive-scope`, the purpose, draft O1, O2, O4, O5.** When a password in the record is edited by hand, `shared` keeps it and `pg_roles` cannot show the change. `up` then passes and the app fails at login.

To observe this, the engine logs in as each role with the record's password through PgBouncer's 6432, whose `auth_query` checks SCRAM whatever `pg_hba` says. The server's answer decides the step:
- `28P01` takes `ALTER ROLE … PASSWORD`, reported in the plan
- `28000` reads as retired and takes `ALTER ROLE … LOGIN` where the share is wanted again
- success takes nothing

The trial shows each `ALTER ROLE … PASSWORD` writes a new salt. Setting the password on every run would break "a second run changes nothing", so the engine sets it only on a mismatch.

This one rule closes four opens:
- O4: a share the record lacks is drawn and then reset
- O1: the record keeps every share it held, as `drawn` keeps instances
- O2: a re-asked share takes `LOGIN`
- O5: kept shares retire when their instance next runs

Text, amending [461] and [463]: "`observed` logs in as each role of a share with its record's password, and `created` makes, resets, or re-enables what that login lacks".

**F3 `fault`, decisions [329] and [330], draft F3, proved.** Run connected to `postgres`, `ALTER DEFAULT PRIVILEGES` put its two rows in `postgres`'s `pg_default_acl` and none in `a_db`. The runtime role then got `permission denied for table t`. Run connected to `b_db`, the same statements worked. As written, every structured share breaks. Draft F3's text stands.

**F4 `reduction`, decision [329], draft F4, proved.** With no `GRANT USAGE ON SCHEMA public`, the runtime role inserted and selected in `b_db`. `has_schema_privilege('public','public','USAGE')` returned `t`, and `CREATE` stayed refused. Text: delete "`, and GRANT USAGE ON SCHEMA public TO "n"`" from [329].

**F5 `fault`, plan 02.1 members row [04], draft F2.** The fault reaches beyond `PGOPTIONS`:
- `PgStream::connect` dials `hostaddr` ahead of `host` (`sqlx-postgres@c7f014b:src/connection/stream.rs:46-51`), and `PGHOSTADDR` fills it (`options/mod.rs:89-91`). A share driver that sets only `host` makes roles on another server.
- `PGSSLMODE` sets the TLS default (`:103-106`).
- `parse_from_url` also starts from `new_without_pgpass` (`options/parse.rs:10`), so no constructor escapes `PGOPTIONS`.
- `unsafe_code = "deny"` (`Cargo.toml:173`) rules out `env::remove_var`.

Change: the driver sets `hostaddr(Ipv4Addr::LOCALHOST)`, `port`, `username`, `password`, `database`, and `ssl_mode(PgSslMode::Disable)`. A share procedure run while `PGOPTIONS` is set is refused, naming the variable.

**F6 `fault`, `missing-join`, `crates/resolver/src/parts.rs:39-41`, `:210`.** `ShareKind::Database` holds `extensions` alone and drops `Postgres.structure`. The plan's S7 row names this type as the slice's input, but no reader can reach the folder or its hash. Change: `Database { extensions, structure: Option<Structure> }`, with the folder resolved against its app's folder.

**F7 `decision`, decisions [277], [363], [462], draft F1 and O6, widened.** [363]'s document form also holds `Structure.allow` (`crates/catalog/src/relational_database/postgres.rs:40`). A new hazard word for step 04 therefore refuses the share as a changed folder.

Under F1, the comment's hash covers the `.sql` files alone, and extensions leave it. [363] keeps its own hash for template names. Text for [277]: "…observed through `pg_database`, `pg_roles`, `pg_extension` in database `n`, …; each requested extension `pg_extension` lacks is created, none dropped".

**F8 `decision`, decision [337], draft O7.** `structure_hash` hashes whatever its caller passes (`record.rs:162`). Without the rule below, a subfolder of `.sql` files is skipped in silence. Text: "the `.sql` files directly in the folder, in byte order of their names, are both hashed and applied, and a folder holding a subfolder that holds a `.sql` file is refused at planning".

**F9 `structure`, decision [461], draft O9 and F5.** No crate but `drivers` implements the trait, and `executor` looks the implementation up by member. A `match` over the member form inside `drivers` does that lookup with no trait, and `types` then needs no `secrecy`. Writing [461] this way also removes the contradiction with ARCH:122 that draft F5 names.

**F10 `fault`, the suite.**
- The REFUSED group and the `made` parameter move to a planner test over an observed comment.
- No case holds a share the record keeps but no app asks, so O1 can pass either way untested.
- The property's `!*made || structure == *hash` (`shares.rs:250`) tests nothing. The strategy sets `made` only when the held hash equals the wanted one (`:213`).

## 3. Trials

I ran these on `zq:19` (PostgreSQL 19.0) in container `zirbana-trial-second-draft-s7-pg`, which I then removed. I pulled no images.

| Case | Result |
| :--- | :--- |
| Default privileges set from `postgres` | Runtime role denied on `t` |
| Default privileges set in `b_db` | Runtime role inserts and selects, `TRUNCATE` denied |
| No `GRANT USAGE ON SCHEMA public` | Reads and writes work, `CREATE` denied |
| `COMMENT ON DATABASE` in the migrator's transaction | Commits with the folder, rolls back with a failure |
| `has_database_privilege('public','b_db','CONNECT')` | `f` (`postgres` gives `t`) |
| Wrong password from a second container | `password authentication failed` |
| Wrong password from inside the container | Accepted, by the image's `127.0.0.1/32 trust` line |
| `NOLOGIN` role | `role "b_db" is not permitted to log in` |
| `ALTER ROLE … PASSWORD` twice | A new salt each time |
| `PGOPTIONS='-c default_transaction_read_only=on'` | `on` in the session |

Two of the draft's unverified lines are now settled:
- PgBouncer 1.26.1's default `auth_query` ends `AND rolcanlogin` (`doc/config.md` at tag `pgbouncer_1_26_1`), and decision [494] keeps that default.
- 19.0 accepts `has_database_privilege('public', …)`.

## 4. Closing

- **What changed:** no repository file. The strongest alternative to F1 keeps the hash in the record and writes it after the commit, but a failed first apply still sticks, so it fails. A probe that reads `pg_authid` would need `postgres-protocol`, which ledger row [43] refuses. F2 therefore uses a login, which is also what the app does.
- **Breaks:** none, since `draft` mode has none.
- **Decisions amended:**
  - [277] by F7
  - [329] by F3 and F4
  - [330] by F3
  - [337] by F8
  - [461] by F2 and F9
  - [462] by F1
  - [463] by F2
- **Gap and open rows:** gap [04.7][03]'s pick becomes "the database's comment". No row of `docs/STANDARD.md` section 08 closes.
- **Spec lines contradicted:** ARCH:122 against [461], and the plan's S7 slice row against `parts.rs:39-41`.
- **Caveat for F2:** a login probe sent to 5432 from inside the container passes any password. It must go through PgBouncer or the published port.
- Unverified: PgBouncer re-runs `auth_query` at each login after `ALTER ROLE … PASSWORD` and caches no verifier. Settle with `rg -n 'auth_query|cache' src/client.c` at tag `pgbouncer_1_26_1`, then one run.
- Unverified: pgschema's diff leaves a database comment alone. Settle with `rg -n 'COMMENT ON DATABASE'` over pgschema 2.0.0's source.
- Unverified: on Colima and Lima, Docker's published port reaches the container from the bridge gateway, not from `127.0.0.1`. Settle with one wrong-password login to the published port.
