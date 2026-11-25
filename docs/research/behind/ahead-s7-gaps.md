BASE: 59572a0. I read the plan at my start and again before this report. Since my start it changed only S6 and S8 rows and section 05.3; no S7 row or gap changed.

I wrote one suite, `/Users/bardiasamiee/Developer/zirbana/tests/ahead/s7/shares.rs`. It passes `rustfmt --check`, is registered nowhere, and nothing was built. It fails to compile until the code below exists.

Most of S7 is SQL run by `drivers` against a server, and `tests` does not depend on `drivers`. So the suite tests the one pure rule S7 owns: the store record a command writes for an instance's database shares. Everything else is described below as the live case.

**1. Tests**
- **Unchanged share keeps its record** (`a_share_unchanged_over_its_database_keeps_its_record`, 2 rows), decisions [337] and [462]. A share whose hash is unchanged, over a database the server holds, keeps its record whole. Catches a held password drawn again or a hash rewritten.
- **Fresh database takes a password per role** (`a_share_on_a_fresh_database_takes_a_password_for_each_role`, 5 rows), decisions [286], [328], [329] and [337]. The rows are:
  - fresh share without structure
  - fresh share with structure
  - beside a `queue` database no app asks for
  - structure changed over a dropped database
  - structure gained on a fresh database

  Catches a missing or extra role, a dropped held password, a password not drawn as [286] states, a share added for an unasked database, and a refusal that ignores whether the database exists.
- **Changed structure refused by name** (`a_structure_changed_over_its_database_is_refused_by_name`, 4 rows), decision [337], named the way [456]'s `Lost` is. The rows are hash changed, structure gained, structure dropped, and all together. The "all together" row also holds a share changed over a database the server no longer holds and one unchanged share. Catches a missed kind of change, a refusal over a fresh database, a report of only the first refusal, and a name given twice.
- **Property** (`every_share_keeps_what_is_held_and_draws_what_is_lacked`, 256 cases, 1 to 4 shares, no regressions file), decisions [286], [328], [329] and [455], plus the rule that a stage declares only the fields it decides. Catches one draw reused for two roles, a change to the instance's own password or ports, and a change to any other instance.

**2. Interface expected, in `zirbana_store`**
- `Wanted<'w> { spelling: &'w str, structure: Option<&'w str> }`
- `Changed { instance: Name, share: String }`, deriving `Debug, PartialEq, Eq, PartialOrd, Ord`
- `shared<R: CryptoRng>(record: &Record, instance: &Name, wanted: &[Wanted<'_>], made: &BTreeSet<String>, random: R) -> Result<Record, NEVec<Changed>>`, where `made` holds each database `pg_database` lists
- Passwords are keyed by role name, `<spelling>` and `<spelling>_owner`, as `tests/fixtures/store-full.json` already holds them, so the suite leaves no constant

**3. Open behaviors (no test written for any)**
- **O1, retired share in the record:** the decisions don't say whether the record keeps a retired share. Keeping it lets a re-asked share log in with the held password; dropping it needs `ALTER ROLE … PASSWORD`. Keeping matches how `drawn` keeps instances no command wants.
- **O2, re-asked retired share:** its role is `NOLOGIN`, so `created` must run `ALTER ROLE … LOGIN`. Decisions [278] and [461] are silent; the live case settles it.
- **O3, when a fresh share's hash is recorded:** if it is written before the create and the folder's transaction then fails, the empty database keeps an equal hash forever. Written after the commit, the next `up` refuses loudly instead. This needs a decision.
- **O4, record lacks what the server holds:** the server holds a database or role the record lacks. Candidates are a refusal like [456] or `ALTER ROLE … PASSWORD` as superuser.
- **O5, retiring on an unwanted instance:** [463] retires shares on an instance no app wants, but `up` starts no server there.
- **O6, extensions added later:** [277] observes no `pg_extension`, so an extension added to an existing database is never created.
- **O7, folder order:** [337] says only "name order". The file filter, byte order and subfolders are open.
- **O8, refusal type:** the suite expects `Changed`. The other candidate is `Refusal::Unhonored` at `Field::Structure`.
- **O9, trait shape:** [461] says "one trait per member form", but `types` names no `Member`. The instance address carries the admin password, so `types` either gains `secrecy` or takes `&str`.
- **O10, undecided drafts touching S7:** work-model [new-6] role bounds, observation [new-4] monitoring role, delivery [new-17] seed per database, and the integrations identity instance.

**4. Decisions against sources**
- **F1, decision:** [462] reuses [363]'s hash, which covers the request's document form. So adding an extension to a structured request over an existing database is refused as a "changed folder". [363] also hashes every file while [337] applies only `.sql` files, so a README in the folder changes the hash. Proposed text: "[462] holds the SHA-256 of the structure folder's `.sql` files by name and bytes in name order".
- **F2, fault:** plan 02.1 members row [04] says setting each field guards against the `PG*` variables. At `c7f014b`, `new_without_pgpass` reads `PGOPTIONS` (`sqlx-postgres/src/options/mod.rs:113`), and `options()` only appends to it (`:477-490`). No setter clears it, so a user's `PGOPTIONS` reaches every share connection.
- **F3, decision:** [329] and [330] say "as `postgres`" but not which database the connection opens. `ALTER DEFAULT PRIVILEGES`, `GRANT USAGE ON SCHEMA public` and `CREATE EXTENSION` act in the connected database (docs/19/sql-alterdefaultprivileges). Proposed text: "each statement after `CREATE DATABASE` runs connected to database `n`".
- **F4, caveat:** [329]'s `GRANT USAGE ON SCHEMA public` repeats what PostgreSQL 15 and later already grant to PUBLIC (`parts.md` 05.1 [06]). No read-back can fail if it is left out.
- **F5, structure:** ARCH:122, :496 and :543 have catalog forms written against the traits, while [461] implements them in `drivers`.

**5. Live case**

`live-tests/tests/database_share_holds_its_grants.rs`, on the member image built by `built`, every object named `zirbana-trial-s7-*`. Expected values come from [277], [329], [330] and `parts.md` 05.1 and 05.2.
- **Without structure,** using share `web-shop_db`, which needs `%I` quoting:
  - `datdba` is the share's role, and `has_database_privilege('public',…,'CONNECT')` is false
  - the role has no superuser, createrole or createdb, and is not a member of `pg_read_all_data` or `pg_write_all_data`
  - each requested extension is in that database's `pg_extension`
- **With structure:**
  - `_owner` owns the database
  - the runtime role has CONNECT and TEMPORARY and no CREATE on the schema
  - folder files `001` then a dependent `002` run as the migrator, which owns the tables
  - the runtime role holds `SELECT`, `INSERT`, `UPDATE` and `DELETE` but not `TRUNCATE`, `USAGE` and `SELECT` on sequences, and `EXECUTE` on functions where PUBLIC has none
  - `pg_default_acl` rows sit in database `n` and none in `postgres`
  - a failing `003` leaves no table
- **Run twice:** the second run issues no `CREATE`, and the stored password logs in. A database dropped by hand is made again under the existing roles.
- **Retire and change:**
  - a retired role is refused with 28000, directly and through PgBouncer, and its rows stay
  - a changed folder is refused and the tables are untouched
  - one runtime login goes through 6432
  - one run under `PGOPTIONS='-c default_transaction_read_only=on'` checks F2
- **Registration:** move the file to `tests/src/shares.rs` and add `mod shares;`, or merge it into `tests/src/store.rs`, whose `plain` and `instance` helpers it repeats. No new dev-dependency is needed.

My brief asked for no breaks, and I changed no production code. My work amends decisions [462] and [337] (F1) and [329] and [330] (F3), with the texts above. It closes or changes no row of `docs/STANDARD.md` section 08.

Unverified:
- That PgBouncer 1.26.1's default `auth_query` filters on `rolcanlogin`; `rg auth_query doc/config.md` at its tag settles it.
- That 19.0 accepts `has_database_privilege('public', …)`; one `psql` call in the member image settles it.
