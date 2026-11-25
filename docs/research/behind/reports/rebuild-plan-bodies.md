BASE: `e45d588`, rebased onto `f63f0d1`. `own.patch` was checked against `49637b8`, which touches none of these files.

Both findings of the report are closed: every container now logs through `json-file` (F3), and every runtime role now gets its bounds (F5). All package checks pass and the live runs pass.

**What changed**
- **Container logs (`crates/planner/src/docker.rs`).** `logs()` now writes `json-file` for every container and probe helper. Its options are `max-size` 50000000, taken from `Logs`' own default, and `max-file` 5, matching how many files `tend` keeps of a daemon's log. It also sets `tag` `{{.Name}}` and `labels` `zirbana.project,zirbana.name`. I left out `compress`: a gzipped rotated file is one `file_log` cannot finish reading.
- **Role bounds (`crates/planner/src/share.rs`).**
  - `Wanted` gains `replicas`; `Database` gains `bound: Option<Bound>`; there is a new step `Step::Bound { database, bound }`; and `planned` now takes a new `Server { free, shares }`.
  - `CONNECTION LIMIT` is replicas × 4 + 2.
  - `temp_file_limit` is one value per process: the largest power of two in kB under `(free − 1) / (2048 × Σ limits)`, capped at 2^30. Without the power-of-two step, every plan would rewrite every role as free bytes move.
  - Only asked runtime roles count toward the sum; a migrator or a retired share counts for none. The bound step runs after the grant step.
- **Driver (`crates/drivers/src/postgres.rs`).** `observed` reads free bytes with `COPY FROM PROGRAM 'stat … "$PGDATA"'`, plus `rolconnlimit` and `pg_db_role_setting`. `created` now builds each statement as a sqlx `QueryScalar` with its values bound, replacing the template-plus-`Vec<&str>` fold. Integers are bound directly, so secrets are never copied into a `String`.
- **Tests.**
  - Golden hashes in `tests/src/docker.rs` and `tests/src/parts.rs` were recomputed with a separate Python RFC 8785 canonicalizer. It reproduced every old hash first.
  - The two log drift cases are flipped.
  - `tests/src/shares.rs` gains 14 bound cases with hand-worked values, and the round-trip property now covers bounds.
- **Live cases.** The database-share case now reads back each limit and setting, holds 10 sessions and sees the next refused with `53300`, and checks a limit that doubles when one share is asked alone. The hand-made container in `plan_sees_a_hand_change.rs` now copies the engine's log options, and there is a new case `container_log_is_json_file_and_each_line_carries_its_name_and_labels`.

**Breaks** (`breaks.tsv`): B1 to B7 were caught before and after, with the same failure counts. The new B8 to B13 are all caught: no bound step, no power-of-two floor, no cap, a pool of two, the half-volume floor off, and the bound placed before the grant.

**Checks** (HEAD plus `own.patch`): `cargo metadata --locked`, fmt, clippy, dylint, doc, nextest (2250 passed) and `xtask check` all exit 0. The first nextest run failed 15 `resources::` tests until the Python environment was synced.

**Live runs**: both database-share cases pass, and all 8 `plan_sees_a_hand_change` cases pass, the log case included. No containers, volumes or networks were left behind, and I pulled or removed no image. Three image changes appeared during the run that are not mine: `zirbana-postgres:19` changed ID, and `static-web-server` and `node` were added.

**Decision text to amend**
- **[581]**: "…`json-file` with `max-size` the size a daemon's log rotates at unless stated, `max-file` 5, no `compress`, `tag` `{{.Name}}`, and `labels` `zirbana.project,zirbana.name`; on a machine its size comes from its share of the disk…"
- **[566]**: "…a `temp_file_limit` per process, the largest power of two in kB up to 2^30, whose product with the sum of the asked runtime roles' limits stays under half the free volume of `$PGDATA` read at each plan; a migrator takes no bound."

**Not done, and why**
- **The mover's role bounds**: no mover exists yet; it belongs to the worker phases.
- **`max_connections` above the sum of limits**: that setting only takes effect at server start, and the part is created before any share is planned, so it has to become a setting of the part's server.

**Caveats**
- `DESIGN.md:694` says "from its limits", but a container has no `limits` field (`crates/document/src/local.rs:61-84`).
- No production caller passes `replicas` yet; `up` must pass the sum of each app's process replicas.
- In `share.rs` I tried splitting the per-share steps into a function of their own, but dylint's `single_reader` refused it, so `planned` stays one function of about 75 lines.
- The checkout's `docker.rs` also holds other agents' hunks (`on: ()` and the loopback registry work). `own.patch` holds my hunks only.

Unverified: whether a free-volume reading near a power-of-two boundary flips the bound between two plans. It passed live; settled by `cargo nextest run -P live -p zirbana-live-tests -E 'binary_id(zirbana-live-tests::database_share_holds_its_grants)'` run several times.

Files are in `/private/tmp/claude-501/-Users-bardiasamiee-Developer-zirbana/886614f8-167d-45a6-86c0-14852d122e40/scratchpad/agents/rebuild-plan-bodies/`:
- `own.patch`
- `breaks.tsv`
