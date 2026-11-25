# Gaps the tests of slice S2 returned, as drafted text and picks

Written with `tests/ahead/s2/spellings.rs` and `tests/ahead/s2/fixtures/spellings-full/document.json` at `cfe6a82`. Each item below is a draft.

## Constants and names the suite picked

- `KEY_VALUE = "valkey-key-value"`: the name of the instance a `kv()` request derives, where decision [270] names instances and decision [484] gave `kv()` an instance of its own. The other candidate is `valkey-kv`
- `By::Spelling`: a new variant of `zirbana_types::By` for a spelling its member refuses, printing "`up--loads` holds a name, a spelling its member refuses", the words of plan gap [04.2][02]
- `By::Postgres` printing "which the member's image does not hold"
- `zirbana_resolver::spelled(owner: &Owner, category: Category) -> String` as the one function of decision [446]
- `zirbana_resolver::Instance { name: Name, category: Category, shares: Vec<Share>, placed: P }`, adding the name of decision [270]

## Behaviors left open, with no test

- Whether `Instance.name` in a named environment also holds a writer's instance name, which `Placed.id` already holds
- Whether an owner past its length limit that also holds `--` gets one refusal or two
- Whether an extension listed twice and refused is refused once or twice

## Drafted decisions

- F1, on decisions [365] and [448]: no document can produce a reserved word or two equal names, since an unnamed request is spelled `<app>_<key>` with exactly one `_`, a migrator `<spelling>_owner` holds two, and a named request's spelling names a pgmq queue alone. One case is reachable: an app named `pg` gets role `pg_db`, which PostgreSQL refuses (`postgres@REL_19_0:src/backend/catalog/catalog.c:319-325`, `src/backend/commands/user.c:358-363`). Drafted text: "A role a PostgreSQL instance holds whose spelling begins `pg_` is refused at planning as `Unhonored` by a word for a name PostgreSQL reserves, naming the request; the six words of decision [365] and two equal names cannot arise under decisions [271] and [272]"
- F2, on decision [274]: SeaweedFS 4.55 also refuses a bucket ending `-s3alias` (`weed/s3api/s3bucket/s3api_bucket.go:41-43`), and app `x` with key `s3alias` spells `x-s3alias`. Drafted text: "a bucket whose spelling begins `xn--` or ends `-s3alias`"
- F3, on decisions [302] and [282]: pgmq's archive convert renames `pgmq.a_<q>` to `a_<q>_old` and `archived_at_idx_<q>` to its `_old` form (`pgmq@v1.13.2:pgmq.sql:1698-1699`, `:1736`, `:1748`), so named queue `x` and app `x`'s private queue `old`, spelled `x_old`, meet on both names in database `queue`, and decision [302] drops `a_x_old` after the convert. No decision covers the collision
- F4: `docs/DESIGN.md` near lines 246, 361, and 371 and `docs/research/parts.md:53` still put `kv()` on the stream instance, against decision [484] as amended
- F5: `tests/src/document.rs:139-141` asserts "which PostgreSQL cannot install", which decision [448] makes false, and `tests/src/catalog.rs:263` gives the same reason in its name and comment

## Unverified

- Whether the self-hosted environment's document is refused by `checked` before `placed` runs
- Whether RustFS 1.0.6 refuses `xn--` and `-s3alias` as SeaweedFS does (its `s3s` bucket-name check)
- Whether SeaweedFS's admin identity `admin-<first 8 of the key id>` can equal a bucket user `admin-<key>` (`weed/s3api/auth_credentials.go:394-412`)
