# [AUDIT]

Faults two outside readers reported in code the rebuild has not reached, each checked against the code by a third reader. Each line names its file and line when read, the fault with the input that triggers it, its fix, and the read or run that showed it. Claims the check refuted, work a later slice owes, and faults `docs/PLAN.md` already lists are left out.

## [01]-[WORKER]

Faults in `crates/worker`:

### [01.1]-[POSTGRES_RS]

`crates/worker/src/postgres.rs`:
- crates/worker/src/postgres.rs:221 — `json_to_recordset` turns a JSON `null` payload into SQL NULL (PostgreSQL states that a JSON null becomes an SQL null in every case, even for a `json` output column), so a send of `{"payload":null}`, which `tests/messages.rs:46` decodes as valid, reaches `zirbana.send` with NULL and fails `job.message`/`outbox.message`/`intake.payload` NOT NULL with 23502, alone and in its fallback; fix: unpack with `json_array_elements($1::json) WITH ORDINALITY AS s (row, n)` and pass `s.row->'message'`, `s.row->>'name'`, `s.row->>'key'`, `(s.row->>'delay')::bigint`, `(s.row->'headers')::jsonb`; checked: postgres.rs:214-228, postgres.sql:23,43,82,148-167, PostgreSQL's json_populate_record conversion rules.
- crates/worker/src/postgres.rs:199 — `Err(_) if sends.len() > 1` resends every gathered send alone after any error, so a batch that committed before its connection dropped (an `Io` error after commit) is sent again and each unkeyed send gets a fresh `uuidv7()` id, duplicating its jobs, and a `PoolTimedOut` waits the 30 s acquire timeout once per send while holding `turn`; fix: fall back to single sends only on `PostgresError::Sql(sqlx::Error::Database(_))` (the server refused the one atomic statement, as DESIGN.md:1834 states) and answer every other error to all waiters; checked: postgres.rs:197-208, postgres.sql:112-123,148-167, sqlx-core 0.9.1 pool/options.rs:160.
- crates/worker/src/postgres.rs:196 — the caller holding `turn` drains every gathered `(send, reply)` into its own future, so dropping that future while `sent` awaits drops the other callers' replies, and each of them, finding `gathered` empty, answers `Unanswered` whether or not its send committed; fix: run each batch in a spawned task that owns its sends and replies (pool clone, owned `turn` guard), so no caller's cancellation cancels the batch; checked: postgres.rs:192-212.
- crates/worker/src/postgres.rs:265 — `trim` detaches (269) and drops (270) in separate statements, so a process ending between them leaves a table that no longer sits in `pg_inherits` and `doomed` never finds again, its bytes kept and its unread entries never counted, and a `DETACH ... CONCURRENTLY` interrupted in its second transaction leaves `inhdetachpending` set, after which PostgreSQL refuses each later `DETACH CONCURRENTLY` of it (55000, asking for `FINALIZE`) and `trim` fails at that partition forever; fix: `doomed` answers `DETACH PARTITION ... FINALIZE` where `inhdetachpending`, and also lists `zirbana.log_<number>_*` tables outside `pg_inherits` for `dropped`; checked: postgres.rs:265-273, postgres.sql:446-472, PostgreSQL ALTER TABLE DETACH PARTITION documentation.
- crates/worker/src/postgres.rs:140 — `complete` takes the lease out of `Leases` before `end` runs, so a store error leaves the job unchanged, stops its renewals, and a repeated `complete` with the same id and delivery answers `Ok(())` with no statement, the outcome lost and the job read again once its lease lapses; fix: remove the lease only after `end` answers (success or ZW001), keeping it held and renewed on a store error; checked: postgres.rs:139-152, decisions.rs:214-219.
- crates/worker/src/postgres.rs:118 — `Leases::stop` removes the running lease (decisions.rs:233) before `end` releases it, so a store error at grace end returns `Err` with no release and no `Cancel`, and the next poll finds nothing running and answers `Shutdown` while the handler runs on and its job stays leased up to 30 s, against DESIGN.md:2079; fix: let `stop` name the lease without removing it and remove it once `end` answers; checked: postgres.rs:115-120, decisions.rs:226-240.
- crates/worker/src/postgres.rs:134 — `hand` records the lease before the envelope decodes, and `zirbana.send` is public and takes any `jsonb` as headers, so a job sent with `headers => '{"n":1}'` makes every lease of it fail `decoded(&headers)?` after `hand`, and with no `timeout` the core renews that lease forever while no handler holds it; fix: refuse headers other than an object of text at the schema (a check on `job.headers`, `outbox.headers`, `intake.headers`) and decode the envelope before `hand`; checked: postgres.rs:132-136, postgres.sql:24,44,148-167.
- crates/worker/src/postgres.rs:244 — `retire` ships every receipt of an origin as one `uuid[]` (`zirbana.receipts` aggregates with no bound), so a home holding receipts of a long restore window at high rate builds one array of tens of millions of ids, against PostgreSQL's 1 GB field limit and the bound `transfer`, `sweep`, and `log` each take; fix: a `bound` on `retire` and a keyset page in `zirbana.receipts` (`id > $after ORDER BY id LIMIT bound`); checked: postgres.rs:244-249, postgres.sql:399-406.
- crates/worker/src/postgres.rs:128 — `NonZero<u32>` values (`retry.attempts`, and `bound` at 238, 257, 262) are bound as `i64` and cast `$2::int`, so a valid opening with `attempts` above 2,147,483,647 fails every lease with 22003 as `PostgresError::Sql`, and `j.attempt + 1` overflows `int` at the top of the range; fix: give `attempts` and the bounds a type whose whole range both stores hold, refused at decode, and bind it without a cast; checked: postgres.rs:124-130,236-263, postgres.sql:27,176-199.
- crates/worker/src/postgres.rs:114 — local lapse is the nominal last renewal offset plus 30 s (decisions.rs:243-245), while the database extends from the instant a renewal ran, so for a 20 s timeout whose 15 s renewal ran at 20 s the database holds the lease to 50 s and the core drops it at 45 s, answering a completion in between with `Ok(())` and no statement, so the work runs again; fix: record the instant each renewal succeeded and count the lapse from it; checked: postgres.rs:110-114, decisions.rs:173-195, postgres.sql:222-226.
- crates/worker/src/postgres.rs:112 — `held(renewed)?` ends the renewal pass at the first store error, skipping the other independent renewals and the shutdown step of that poll, against CLAUDE.md's rule that independent operations combine and accumulate every error (no lapse follows, since each is retried after the 1 s rest within 15 s of slack); fix: run every due renewal, apply each answer, and return the first error after all; checked: postgres.rs:110-123.
- crates/worker/src/postgres.rs:65 — `$n * interval '1 microsecond'` with an `int8` parameter resolves through `float8 * interval`, exact only below 2^53 µs (about 285 years) and erring as interval out of range near `i64::MAX`, where sqlx's `PgInterval` encodes the `i64` microseconds exactly; fix: bind `PgInterval { months: 0, days: 0, microseconds: micros(length)? }` at 65, 111, 129, 147 (not `std::time::Duration`, whose encode refuses a sub-microsecond length, sqlx-postgres interval.rs:129) and carry the rows' delay as an interval; checked: postgres.rs:65,71,111,129,147,220, sqlx-postgres 0.9.1 types/interval.rs:82-139.
- crates/worker/src/postgres.rs:46 — `Headers(#[from] serde_json::Error)` reads "headers the core cannot write" and also catches `RawValue::from_string(payload)` (135) and the rows' `serde_json::to_string` (224), so it names a cause it does not hold; fix: one variant named for the payload and row codec, or none where the call cannot fail; checked: postgres.rs:44-47,135,224.
- crates/worker/src/postgres.rs:17 — the file holds no section divider and mixes `[CONSTANTS]`, `[MODELS]`, `[TYPES]`, `[ERRORS]`, `[SERVICES]`, and `[OPERATIONS]` declarations out of the table order of CLAUDE.md [05]; fix: dividers and declarations in table order; checked: postgres.rs:1-273.

### [01.2]-[POSTGRES_SQL]

`crates/worker/src/postgres.sql`:
- crates/worker/src/postgres.sql:122 — `opid` derives ids from the step's name (`hold` sets `zirbana.step` to it and `zirbana.n` to 0, line 212), so two steps of one name in one run, or two sleeps (every sleep is named `sleep`, DESIGN.md:2121), each followed by a send in its own transaction, give both sends `md5(job/name/1)`, and the second is dropped in silence by `on conflict do nothing` (outbox) or `enqueue`'s id check (home); fix: key the id on the op's ordinal (`got.replayed + 1`, with a marker apart from every ordinal for `complete`), setting the `zirbana.*` settings only in `complete`, `step`, `sleep`, and `wait`, and state the ordinal at DESIGN.md:1825; checked: postgres.sql:112-123,127-146,204-214,251-316.
- crates/worker/src/postgres.sql:340 — `emit`'s outbox insert has no `on conflict do nothing`, so a handler run again after a committed `step(name, result)` (whose replay answers the first result, then emits again under the same `opid`) raises 23505 and aborts its transaction, where `send` (160) and `intake` (164) take the repeat; fix: `on conflict do nothing` on that insert; checked: postgres.sql:112-123,158-166,330-343, DESIGN.md:1826.
- crates/worker/src/postgres.sql:367 — `nextval('zirbana.accepted')` is not transactional, so with two movers admitting into one home (DESIGN.md:1873), A draws 1, B draws 2 and commits (`high` = 2), a restore point falls before A commits, A commits and its source row is acknowledged with 1, and after a restore to that point `reopen` reopens only `accepted > 2` and never row 1, which the home no longer holds; fix: lock `zirbana.high` `FOR UPDATE` at the start of `admit`, number each row from it, write it once at the end, and drop the sequence; checked: postgres.sql:55-57,355-391,408-412.
- crates/worker/src/postgres.sql:400 — with `restore_window` at its default `'0'`, `settled` answers an acknowledged id at once, so when two movers took the same row by their unlocked `take` and one admitted, acknowledged, and retired its receipt, the other's later `admit` meets no receipt and makes a second job or log entry, against DESIGN.md:1892; fix: settle an id only once its acknowledgment is older than the horizon `swept` deletes at (`greatest(restore_window, home_window, 1 day)`) and bound a transfer's run below it; checked: postgres.sql:349-353,355-391,399-406,524-526.
- crates/worker/src/postgres.sql:170 — `schedule` calls neither `known` nor a home check, so an unknown name fails with the slot's foreign key (23503) where DESIGN.md:1803 raises ZW002, and a queue row with `home = false` or a stream takes a job that `lease` then refuses (ZW005, line 183); fix: read the row through `zirbana.known(name)` and raise ZW005 where it is not homed or is a stream, before the slot insert; checked: postgres.sql:68,170-174,176-185.
- crates/worker/src/postgres.sql:458 — `doomed` takes only partitions wholly below `next`, so the partition holding `next` is never trimmed and a stream of a few entries a day keeps every entry far past its `retention` (one 200,000-position range lasts centuries), against DESIGN.md:1898; fix: delete expired entries of the partition holding `next` by row under the head row's lock (the lock `moved` takes), counting unread ones into `dropped`; checked: postgres.sql:83-92,431-462.
- crates/worker/src/postgres.sql:420 — `ahead` reads the head with no lock and creates after a `to_regclass` check, so two movers running `log` for one stream both create the same partition and one fails with 42P07, and an unknown stream leaves `head` NULL and fails on malformed DDL in place of ZW002; fix: `select ... for update` of the head row, raising ZW002 where none is found; checked: postgres.sql:414-429, postgres.rs:260-263.
- crates/worker/src/postgres.sql:437 — `moved` takes up to `bound` entries while `ahead` attaches three ranges from `next`'s range, so a bound above the room left (between 400,001 and 600,000 at width 200,000) inserts a position no partition holds (23514), rolling back the batch, and the same bound fails every round; fix: limit the take to `least(bound, (next / width + 3) * width - next)`; checked: postgres.sql:421-427,431-444.
- crates/worker/src/postgres.sql:521 — the event delete of `swept` takes no `bound`, and the outbox delete selects by `position`, which no index covers for acknowledged rows (`outbox_open` holds only `acked_at is null`), so each sweep scans the outbox; fix: limit the event delete by `bound`, delete outbox rows by `id`, and index `acked_at` where `acked_at is not null`; checked: postgres.sql:39-53,512-529.
- crates/worker/src/postgres.sql:373 — `admit` reads the row's queue through `known` and never checks `home`, so a home moved between `homed()` and `admit` enqueues jobs a lease there refuses, and the source acknowledges them; fix: raise ZW005 in `admit` where the row's queue is not homed; checked: postgres.sql:183-185,345-353,373-386,393-397.
- crates/worker/src/postgres.sql:478 — `claim` checks only that the name is known, so a claim on a queue or a stream homed elsewhere finds no head row and answers NULL, the answer a group held by another holder gives, and a misconfigured worker waits forever; fix: raise ZW005 where the row is not a homed stream; checked: postgres.sql:474-486.
- crates/worker/src/postgres.sql:184 — a lease on a homed stream raises "homed in the database of app <NULL>", since a stream's row holds no `receiver`; fix: a message of its own for a stream; checked: postgres.sql:11-18,95-99,183-185.
- crates/worker/src/postgres.sql:400 — `settled` (400) and `doomed` (446) are declared `stable` and call the volatile `clock_timestamp()`, against PostgreSQL's volatility rule that a function whose value can change within one query is volatile; fix: drop `stable` from both; checked: postgres.sql:400-403,446-462, PostgreSQL function volatility documentation.
- crates/worker/src/postgres.sql:1 — the file holds no section divider, and indexes (35-37, 53, 66, 79) and seed inserts (9, 57) sit among the tables, where CLAUDE.md [05] puts tables under `[MODELS]`, functions under `[OPERATIONS]`, and indexes under `[COMPOSITION]`; fix: dividers in table order with indexes under `[COMPOSITION]`; checked: postgres.sql:1-529.

### [01.3]-[TASK_RS]

`crates/worker/src/task.rs`:
- crates/worker/src/task.rs:181 — `reply.send(Ok(Poll::Work(_)))` answering `Ok` only means the receiver was alive, so a `Worker::poll(true)` future dropped after that send and before it reads the value (a `select!` or a timeout) drops the envelope while the store holds its lease, renewed forever on PostgreSQL and never lapsing in memory where no `timeout` is set; fix: a drop guard on `Worker::poll` that asks the task to release an unread `Work` (id and delivery) when its future drops before reading it; checked: task.rs:54,64-68,174-189, tokio 1.54.1 sync/oneshot.rs `Sender::send`.
- crates/worker/src/task.rs:201 — every store call (renewals, lease, release, and `complete` at 226) is awaited inside the task, so while one waits on the pool (sqlx's acquire timeout is 30 s) or a blocked statement, the task reads no ask and fires no timeout cancel or grace end, and a shutdown asked then overruns Docker's 10 s before `KILL` (DESIGN.md:2054,2082); fix: bound each store call by a deadline below the renewal half (`tokio::time::timeout` around it, or the pool's `acquire_timeout` with a statement deadline), an elapsed call counting as a store error; checked: task.rs:194-236, sqlx-core 0.9.1 pool/options.rs:160.
- crates/worker/src/task.rs:54 — a closed reply reads as `Poll::Shutdown` (54) and `Ok(())` (57), so a task that panicked or whose runtime was dropped looks like an orderly shutdown and an applied completion, and `run` resolves where DESIGN.md:2084 has it reject and the process exit; fix: answer `Shutdown` and `Ok` to a closed reply only after the task returned through its shutdown, and an error otherwise (the `JoinHandle`'s result); checked: task.rs:29-75,209-210.
- crates/worker/src/task.rs:200 — the 1 s rest after a store error only withholds leasing, so each ask that wakes the task during it calls `store.poll(now, false)`, which on PostgreSQL retries every due renewal at once, against DESIGN.md:2072; fix: hand the rest to the store poll so renewals wait for it; checked: task.rs:197-208,223-235, postgres.rs:106-113.
- crates/worker/src/task.rs:205 — `rest` and `wake` are counted from `ticked` taken before `store.poll(...).await`, so a store call failing after 1 s or more leaves a rest already past and the next read follows at once, and repeated reads of the inner loop stamp leases with that stale `now`; fix: read `ticked` and `now` again after each store call; checked: task.rs:194-216.
- crates/worker/src/task.rs:85 — without the `postgres` feature `Store::opened` only borrows its `open` (clippy::needless_pass_by_value) and `Store::send` always answers `Ok` (clippy::unnecessary_wraps), both pedantic lints the workspace denies (Cargo.toml:241), and no gate step builds the worker without the feature, since `feature-unification = "workspace"` (.cargo/config.toml) and `live-tests` turn it on; fix: a gate step `cargo clippy -p zirbana-worker --all-targets --config 'resolver.feature-unification="package"'`, and code that holds under both feature sets; checked: task.rs:84-147, Cargo.toml:241, mise.toml:35.
- crates/worker/src/task.rs:159 — the file holds no section divider, and `tended` nests four levels in `handed` (closure, `for`, `match taker`, `match reply.send`) and in its `select!` arm, against CLAUDE.md's three; fix: dividers, and the delivery step rebuilt flat; checked: task.rs:1-237, tests/src/snapshots/metrics.snap:272.
- Unsettled: crates/worker/src/task.rs:96 — `clippy::unused_async_trait_impl` fires on `Store::poll` and `Store::complete` without `postgres`, beside the `unused_async` they expect; settles: `cargo clippy --locked -p zirbana-worker --tests --config 'resolver.feature-unification="package"'` on the pinned toolchain, run when no other build holds the checkout

### [01.4]-[MEMORY_RS]

`crates/worker/src/memory.rs`:
- crates/worker/src/memory.rs:74 — `find` walks `queued` in the lexical order of its id text, so ready work is handed out by id, not by visibility: id `10` goes before `2`, and a retried id `1` visible at 12 s goes before id `2` visible since 1 s, where PostgreSQL takes the earliest visible (postgres.sql:189-190, DESIGN.md:1842) and DESIGN.md:1971 has memory keep every promise of a queue; fix: an index of waiting work ordered by visible instant, then issue number; checked: memory.rs:44-49,73-86.
- crates/worker/src/memory.rs:75 — `saturating_add` holds `attempt` at `u32::MAX`, so under `attempts: 4294967295` the read past it never comes and the work never dies; fix: the same bounded attempts type as postgres.rs:128, below `u32::MAX`; checked: memory.rs:73-86, decisions.rs:41.
- crates/worker/src/memory.rs:34 — `Memory::new` ignores `source`, so an opening of the PostgreSQL store builds a memory queue, where `Postgres::new` refuses the memory store (postgres.rs:96); fix: refuse an opening whose source is not `memory`, as `Postgres::new` does; checked: memory.rs:33-37, postgres.rs:95-98.
- crates/worker/src/memory.rs:118 — `due` passes the lease's renewal offsets on, though memory renews nothing (`made` stays 0), so each leased piece wakes the task once at 15 s to do nothing; fix: memory's `due` reads timeouts, lapses, and grace alone; checked: memory.rs:115-119, decisions.rs:197-208.
- crates/worker/src/memory.rs:12 — the file holds no section divider; fix: `[MODELS]` and `[SERVICES]` dividers; checked: memory.rs:1-123.

### [01.5]-[LIB_RS]

`crates/worker/src/lib.rs`:
- crates/worker/src/lib.rs:1 — `mod` lines and `pub use` lists sit under no `[COMPOSITION]` and `[EXPORTS]` dividers, which CLAUDE.md [05] gives Rust; fix: those two dividers; checked: lib.rs:1-13.

### [01.6]-[DECISIONS_RS]

`crates/worker/src/decisions.rs`:
- crates/worker/src/decisions.rs:31 — `Source` lacks `deny_unknown_fields`, so `{"store":"postgres","url":"...","name":"uploads","extra":1}` decodes, where every other record of the message refuses an unknown key at its path; fix: `deny_unknown_fields` on `Source`, which serde_derive passes to the struct variant (de/enum_internally.rs:97-102), the unit `memory` variant still reading past its keys as DESIGN.md:2045 states; checked: decisions.rs:19-88, serde_derive 1.0.229 de/enum_internally.rs:80-104, de/struct_.rs:580.
- crates/worker/src/decisions.rs:178 — `renewing` counts renewals by walking every offset from the first on each poll (and `due` walks to `nth(made)`, 200), against CLAUDE.md's one-pass rule; fix: the count from arithmetic, `min(elapsed, timeout - 1 ns)` in whole seconds over 15; checked: decisions.rs:173-208,289-293.
- crates/worker/src/decisions.rs:288 — the `cfg_attr(all(test, ...), expect(single_reader))` on `renewals` (288) and `shutdown` (295) never applies, since `[lib] test = false` compiles the library under no `cfg(test)`, and they are the reason `mise.toml:39-40` runs `cargo shear` on the worker apart; fix: delete both and fold the two shear steps into one; checked: decisions.rs:288,295, Cargo.toml:9-11, mise.toml:39-40.
- crates/worker/src/decisions.rs:306 — `slot` builds a `CronIterator` (which clones the pattern) for its first item, where croner states `find_previous_occurrence(&t, true)` and `find_next_occurrence(&t, false)`; fix: call those two; checked: decisions.rs:303-312, croner 5.0.0 lib.rs:337-352,677-697.
- crates/worker/src/decisions.rs:19 — the file holds no section divider, unit enums `Cause` and `Reason` and the constant `LEASE` sit after models, `WorkerError` after `Cron`, and `impl FromStr for Cron` after the operations, apart from its type; fix: dividers in table order with `FromStr` beside `Cron`; checked: decisions.rs:1-338.

### [01.7]-[TESTS_DECISIONS_PROPTEST_REGRESSIONS]

`crates/worker/tests/decisions.proptest-regressions`:
- crates/worker/tests/decisions.proptest-regressions:1 — `.cargo/config.toml` sets `PROPTEST_DISABLE_FAILURE_PERSISTENCE`, which sets `failure_persistence` to `None` (proptest 1.12.0 test_runner/config.rs:141-142), so the file is never read, and its seed is already the row `second_failure_under_a_cap_a_nanosecond_past_a_second` (tests/decisions.rs:19); the current docs/PLAN.md no longer states it; fix: delete the file; checked: the file, .cargo/config.toml, tests/decisions.rs:19.

### [01.8]-[TESTS_TASK_RS]

`crates/worker/tests/task.rs`:
- crates/worker/tests/task.rs:126 — the dropped-poll case drops its poll before the task answers it, and no case drops a poll after a `Work` was sent into its reply, the race at task.rs:181; fix: a case that lets the task send, drops the poll unread, and expects the same work at the next leasing poll; checked: tests/task.rs:125-135, task.rs:174-189.

### [01.9]-[TESTS_MEMORY_RS]

`crates/worker/tests/memory.rs`:
- crates/worker/tests/memory.rs:56 — the file is 557 lines (the census counts it the one long file of `zirbana-worker::tests`, tests/src/snapshots/metrics.snap:288) and opens its four groups with subsection dividers under no section divider, and `main.rs`, `decisions.rs`, `messages.rs`, and `task.rs` hold none; fix: section dividers in every test file and the memory cases split by group; checked: tests/*.rs, tests/src/metrics.rs:90.
- crates/worker/tests/memory.rs:16 — `decoded` is written three times in one test binary (memory.rs:16, messages.rs:15, task.rs:10, the last without `json.end()`), and `Seen`/`seen` twice; fix: one `decoded` in `tests/main.rs` read by each module; checked: tests/main.rs, tests/memory.rs:16-44, tests/messages.rs:15-19, tests/task.rs:10-28.

### [01.10]-[TESTS_DECISIONS_RS]

`crates/worker/tests/decisions.rs`:
- crates/worker/tests/decisions.rs:11 — `Timestamp`, `CronError`, and `Direction` come through `zirbana_worker`'s re-exports while `Span`, `Date`, `Weekday`, and `Offset` come from `jiff` (also `Timestamp` at memory.rs:12 and messages.rs:13), against CLAUDE.md's rule that every package naming a crate's types references it directly, and `nearest` nests four levels (fn, closure, `loop`, `if let`); fix: import from `jiff` and `croner`, and a flat search; checked: tests/decisions.rs:1-90, lib.rs:7-9.

### [01.11]-[WORKER_CARGO_TOML]

`crates/worker/Cargo.toml`:
- crates/worker/Cargo.toml:18 — the stable check (`mise.toml:47`) builds `zirbana-worker` alone, where stable ignores workspace feature unification, so `postgres` and its `sqlx` tree are never built on stable, though STANDARD.md:43 has every crate a consumer's app builds build on newest stable; fix: `--all-features` on that step; checked: mise.toml:47, .cargo/config.toml, Cargo.toml:17-18.

## [02]-[CODEGEN_XTASK_PROVIDERS]

Faults in `crates/codegen`, `xtask`, and `crates/providers`:

### [02.1]-[MAIN_RS]

`xtask/src/main.rs`:
- xtask/src/main.rs:11 — `execute`, `main`, and `mod tests` sit under no divider, against the CLAUDE.md rule that every declaration sits under a divider and `mod` lines are `[COMPOSITION]`; fix: `[OPERATIONS]` over `execute`, `[COMPOSITION]` over `main`; checked: read of the file, `rg -- '--- \['` finds none.

### [02.2]-[LIB_RS]

`xtask/src/lib.rs`:
- xtask/src/lib.rs:66 — the TypeScript and Python generators are independent, and `try_collect` reports the first failure alone, against the CLAUDE.md rule that independent operations accumulate every error; any description both generators refuse triggers it, none today; fix: run both generators and return every `CodegenError` together (an `XtaskError` variant holding a non-empty list); checked: read of lines 64-69.
- xtask/src/lib.rs:104 — `check` returns `Version` before it compares a single generated file, so a version mismatch hides every stale and orphaned path; triggered by a `package.json` whose version differs while any generated file is stale; fix: the version mismatch and the stale paths join one refusal; checked: read of lines 100-114.
- xtask/src/lib.rs:15 — `VERSION`, `Command`, `XtaskError` with its `From`, `Manifest`, and `run` sit under no divider; fix: `[TYPES]`, `[CONSTANTS]`, `[MODELS]`, `[ERRORS]`, `[OPERATIONS]` in table order; checked: read of the file.

### [02.3]-[XTASK_CARGO_TOML]

`xtask/Cargo.toml`:
- xtask/Cargo.toml:8 — `[lib]` builds its own test harness though `src/lib.rs` holds no test, where every library crate of the workspace states `test = false`; fix: `test = false` with the comment the other manifests carry; checked: `rg '^test = ' crates/*/Cargo.toml xtask/Cargo.toml`.
- xtask/Cargo.toml:12 — dependency rows put `zirbana-*` first and out of order (`document` before `codegen`), where the rebuilt manifests (`codegen`, `providers`, `document`, `planner`, `resolver`) order every row alphabetically with `zirbana-*` last; fix: that order; checked: read of the five manifests.

### [02.4]-[DESCRIPTION_RS]

`crates/codegen/src/description.rs`:
- crates/codegen/src/description.rs:111 — inside a union, `stand` reads no `Shape::List` member, so the kind of a list's items enters `among`'s kinds only when a bare member of that kind sits beside it, and a list of another kind prints each value whole; triggered by a union such as `Id_machine | [Id_container]`, while today's one list in a union (`Place.on`) has a bare `Id_machine` beside it; fix: `stand` of a `Shape::List` member reads its item's stand, since both kernels' `among` already map a list item by item; checked: read of lines 97-122, `packages/javascript/zirbana/src/kernel.ts:64-69`, `_kernel.py:131-139`, `jq` of the schema's unions.
- crates/codegen/src/description.rs:133 — `uncalled` reads the role of the field node alone, so an `uncalled` role on a list's items yields no step and passes the function value through, and `read`'s check (read.rs:381-391) skips list items too; no shape today holds a list of uncalled builders; fix: `read` refuses `Fault::Uncalled` for an `uncalled` role under a list item, as no generator spells it; checked: read of lines 97-142 and read.rs:381-391.
- crates/codegen/src/description.rs:140 — `uncalled` scans every builder of every module for each word, a linear search over keyed data against CLAUDE.md; fix: `Description` holds builders keyed by `(shape, word)` once; checked: read of lines 133-142.
- crates/codegen/src/description.rs:1 — `mod read;` precedes the imports and every declaration sits under no divider, where `mod` lines are `[COMPOSITION]` after the declarations; fix: dividers in table order with `mod read;` under `[COMPOSITION]`; checked: read of the file.

### [02.5]-[CSHARP_RS]

`crates/codegen/src/csharp.rs`:
- crates/codegen/src/csharp.rs:15 — `placed` keeps two dots in a row and a C# keyword segment as written, so `A..B.csproj` gives `namespace A..B;` and `class.csproj` gives `namespace class;`, neither of which compiles; no project of the fixtures has such a name; fix: spell an empty segment `_` and a keyword segment `@<word>`, checked against what `dotnet new console -n` makes of the same names, since docs/DESIGN.md 950 has the namespace follow `dotnet new`; checked: read of lines 15-28.
- crates/codegen/src/csharp.rs:14 — `placed`, `impl Read`, `Computed`, and `written` sit under no divider; fix: `[MODELS]` and `[OPERATIONS]` dividers; checked: read of the file.

### [02.6]-[PYTHON_RS]

`crates/codegen/src/python.rs`:
- crates/codegen/src/python.rs:1 — its three `mod` lines sit under no `[COMPOSITION]` divider; fix: that divider; checked: read of the file.

### [02.7]-[TESTS_CHECK_RS]

`xtask/tests/check.rs`:
- xtask/tests/check.rs:13 — constants, `Edit`, `written`, and the cases sit under no divider, where every file of `tests/src` but four holds them; fix: `[TYPES]`, `[CONSTANTS]`, `[OPERATIONS]` dividers; checked: divider count over `tests/src/*.rs`.

### [02.8]-[REFUSAL_RS]

`crates/codegen/src/refusal.rs`:
- crates/codegen/src/refusal.rs:4 — `CodegenError` and the unit enums `Fault`, `Unbuilt`, `Unmade`, `Named` sit under no divider, and the error leads the file where unit enums are `[TYPES]` ahead of `[ERRORS]`; fix: `[TYPES]` over the four unit enums, then `[ERRORS]`; checked: read of the file.

### [02.9]-[LIB_RS]

`crates/codegen/src/lib.rs`:
- crates/codegen/src/lib.rs:92 — `records` keys each record type by category alone, so two needs of one category with different property lists share the type of whichever comes last; triggered by an app holding `identity({ callback })` and `identity()`, whose lists differ (crates/document/src/app.rs:427-442) and which no rule refuses, and then TypeScript's literal misses or exceeds `interface Identity`, Python's dataclass call raises `TypeError`, C#'s positional `new(...)` fails CS1729, and Rust reads the wrong properties; no fixture holds two identity needs in one app; fix: key each record type by its category and property list, naming the client form apart (`Identity` and `IdentityClient`), since `given` is the one place a list varies within a category; checked: read of lib.rs, document/src/app.rs:423-444 and 446-489, catalog/src/lib.rs:161-178, `tests/fixtures/identity/backend.ts`.
- crates/codegen/src/lib.rs:10 — the `mod` lines and `pub use` precede the models and operations, and nothing sits under a divider; fix: `[TYPES]` (`Read`), `[MODELS]`, `[OPERATIONS]`, `[COMPOSITION]`, `[EXPORTS]` in table order; checked: read of the file.

### [02.10]-[PYTHON_RESOURCES_RS]

`crates/codegen/src/python/resources.rs`:
- crates/codegen/src/python/resources.rs:242 — with `[tool.uv.build-backend] module-root` stated, a package with no `__init__.py` under it (a namespace package, or one not yet made) gets its file at `<folder>/<module>`, outside the module uv builds; triggered by `module-root = "lib"` with `module-name = "api"` before `lib/api/__init__.py` exists; no fixture holds a `pyproject.toml`; fix: where `module-root` or `module-name` is stated, `otherwise` is the stated path itself, and only an unstated layout falls back to the flat one; checked: read of lines 220-251.
- crates/codegen/src/python/resources.rs:220 — `path` runs the reads of `pyproject.toml` and of each `__init__.py` through closures inside a crate that docs/STANDARD.md 81-82 has take what was observed as a value; fix: the CLI hands `path` the config's text and the set of markers that exist among the candidates, which `path` names before any read; checked: read of lines 220-251 and crates/cli/src/resources.rs:51-57.
- crates/codegen/src/python/resources.rs:13 — `written` precedes the manifest models, and nothing sits under a divider; fix: `[MODELS]` then `[OPERATIONS]`; checked: read of the file.

### [02.11]-[PYTHON_BUILDERS_RS]

`crates/codegen/src/python/builders.rs`:
- crates/codegen/src/python/builders.rs:57 — Python checks each parameter's spelling (line 64) and never its builder's, so a builder JavaScript names `_` or `$` snake-cases to an empty `def (`; no builder of today's schema triggers it; fix: refuse `Unbuilt::Unspelled` where `spelled(builder.name)` is not `spoken`; checked: read of lines 57-74 and 96, `heck` snake-casing of `_`.
- crates/codegen/src/python/builders.rs:303 — each overload class (`AppProcesses` today) stays out of `exported`, so `__all__` omits it (generated `__init__.py:12` against `:660`), `from zirbana import AppProcesses` fails, and its name is never checked against the module's other names; fix: add each overload class to `exported`, where `repeated` checks it and `__all__` lists it; checked: read of lines 96-106 and 300-316, generated `_generated/__init__.py`.
- crates/codegen/src/python/builders.rs:43 — the `type _<Name><Key>` aliases of a functional `TypedDict` are checked for no collision, so keys `a-b` and `a_b` of one record each write `type _XAB` and the second replaces the first; no shape today; fix: refuse two keys of one record whose child names are equal, as `Fault::Collides`; checked: read of lines 18-55, generated aliases (`rg '^type _'`).
- crates/codegen/src/python/builders.rs:16 — `modules` and `function` sit under no divider; fix: `[OPERATIONS]`; checked: read of the file.

### [02.12]-[PYTHON_TYPES_RS]

`crates/codegen/src/python/types.rs`:
- crates/codegen/src/python/types.rs:127 — `chunk_by` groups every adjacent word member, one with an `uncalled` role included, so such a word beside another word types as `Literal[...]` where the kernel's `among` takes the builder; today's uncalled word (`Route.target`'s `identity`) has no word beside it; fix: the grouping predicate also requires neither member to hold `Role::Uncalled`; checked: read of lines 122-136, schema roles listing.
- crates/codegen/src/python/types.rs:92 — a module imports another under its last segment alone, so `zirbana/cloud/google` and `zirbana/maps/google` read from one module import as one alias and the second shadows the first; every module of today's schema is `zirbana/<vendor>`; fix: `read` refuses two modules sharing a last segment, since that segment is also the name `__all__` exports (builders.rs:97-99); checked: read of lines 87-98.
- crates/codegen/src/python/types.rs:11 — every function sits under no divider; fix: `[OPERATIONS]`; checked: read of the file.

### [02.13]-[TYPESCRIPT_RS]

`crates/codegen/src/typescript.rs`:
- crates/codegen/src/typescript.rs:1 — its two `mod` lines sit under no `[COMPOSITION]` divider; fix: that divider; checked: read of the file.

### [02.14]-[DESCRIPTION_READ_RS]

`crates/codegen/src/description/read.rs`:
- crates/codegen/src/description/read.rs:20 — `worded` takes a required positional field with options after it, and both generators then give options-only overloads (`queue(options)`-style, typescript/builders.rs:325, python/builders.rs:273) that print a record missing that field; triggered by a tagged record such as `CloudflareR2` gaining an option while `bucket` stays required, and today's two word-and-record builders (`queue`, whose `name` is optional, and `cloudflare.r2`, which holds no option) do not trigger it; fix: `worded` refuses a required positional field once any option follows it, as `Unbuilt::Word`; checked: read of lines 10-24, 197-201, generated `queue` and `r2`.
- crates/codegen/src/description/read.rs:356 — `joined` keeps the record builder's `shape` alone, so `uncalled` (description.rs:140) cannot find the word builder under its own shape (`Form` for `cloudflare.r2`) and `read` refuses as `Fault::Uncalled` a field that takes it uncalled; no field of today's schema takes a `Form` builder uncalled; fix: the joined builder keeps the word builder's shape beside its own, and `uncalled` matches either; checked: read of lines 356-378.
- crates/codegen/src/description/read.rs:348 — two builders attaching one reference shape to rows of different shapes collect into `attached`, a map, whose last row wins; only `App.processes` attaches today; fix: refuse the second as `Fault::Unattached`, as `Rekeyed` refuses two value shapes of one key; checked: read of line 348.
- crates/codegen/src/description/read.rs:343 — a key whose values hold, inline, a field keyed by that same key recurses with no bound in both generators' `typed` (typescript/builders.rs:79-81, python/types.rs:102-104) and overflows the stack; today's two keys (`settings`, `needs`) hold named shapes, which `typed` prints by name; fix: `read` refuses a key whose values reach that key again through no named shape; checked: read of lines 338-346 and both `typed` functions.
- crates/codegen/src/description/read.rs:165 — a word builder returns before its `positional` is read, so a positional field a word lacks goes unrefused, where docs/DESIGN.md 406 refuses a positional field the shape lacks; no word builder of today's schema states one; fix: refuse `Fault::Absent` for the first positional of a word builder; checked: read of lines 165-167.
- crates/codegen/src/description/read.rs:312 — the root is decoded twice, once as `Root` and again as a `Node`, against CLAUDE.md's one pass over an input; fix: one decode giving `title`, `$defs`, and the root node together; checked: read of lines 311-315.
- crates/codegen/src/description/read.rs:301 — `referable` walks the bare-union graph again from every shape, quadratic where one walk with visited and finished sets finds any cycle; fix: one depth-first walk over all shapes; checked: read of lines 300-308.
- crates/codegen/src/description/read.rs:227 — keyed data is found by linear search: `keyed.iter_mut().find` (227), `served.iter().any` inside `find` (340), `held.iter().position` (365), and the reverse scan of `kinds` (211); fix: maps keyed by `(above, by)`, by map, by builder name, and by word; checked: read of the named lines.
- crates/codegen/src/description/read.rs:10 — `worded`, `placed`, `Built`, and the three `impl` blocks sit under no divider; fix: dividers in table order, each `impl` in its type's section; checked: read of the file.

### [02.15]-[SCHEMA_RS]

`crates/codegen/src/schema.rs`:
- crates/codegen/src/schema.rs:135 — a `$ref` becomes `Shape::Named` with every sibling keyword dropped, `required` among them, and `Raw` ignores keywords it does not name, so a narrowing stated beside a reference vanishes in silence; triggered today by `Receive.queue.queue` and `Instance.serves` items (`{ "$ref": "#/$defs/Queue", "required": ["name"] }`, written by crates/document/src/app.rs:316), so `receive(queue({ retention: '1d' }))` and `serves: [queue({ retention: '1d' })]` pass `tsc` and `ty` and are refused only at decode; fix: read a `$ref`'s sibling `required` as a narrowing of that shape, typed `Queue & { readonly name: string }` in TypeScript and a `TypedDict` subclass in Python, with the overload of `queue` that takes `name` returning the same narrowed type, and refuse any other sibling keyword as `CodegenError::Shape`; checked: `jq` for `$ref` nodes with siblings, generated `receive` and `instance` (zirbana.ts:846-857, 1032-1041).
- crates/codegen/src/schema.rs:133 — `null` is dropped from every `type` list and every union, a required field's, a list item's, and a map value's included, so a builder cannot give a `null` that the type behind such a node reads as its own value; no node of today's schema is nullable other than an optional field (`jq` over the 48 nullable nodes); fix: strip `null` from a record field's node only where the field is not required, and keep `Shape::Null` as a union member elsewhere; checked: read of lines 132-153, `jq` of nullable nodes against `required`.
- crates/codegen/src/schema.rs:7 — `Untyped`, `Root`, `Raw`, `Json`, `AdditionalProperties`, `Role`, `Fill`, `Node`, `Shape`, `Field` sit under no divider; fix: `[TYPES]`, `[MODELS]`, `[ERRORS]` dividers with the `TryFrom` beside `Node`; checked: read of the file.

### [02.16]-[RUST_RS]

`crates/codegen/src/rust.rs`:
- crates/codegen/src/rust.rs:172 — each fixture's raw-string delimiter is counted by hand, where genco's `quoted` writes a correct Rust literal of any text; triggers on every fixture constant; fix: `quoted(text)` in place of the `#` count, with the fixture app files rewritten; checked: read of lines 170-177, genco 0.20.1 `src/lang/rust.rs` holds no raw-literal form.
- crates/codegen/src/rust.rs:12 — `Field`, `record`, and `written` sit under no divider; fix: `[MODELS]` and `[OPERATIONS]`; checked: read of the file.

### [02.17]-[TYPESCRIPT_RESOURCES_RS]

`crates/codegen/src/typescript/resources.rs`:
- crates/codegen/src/typescript/resources.rs:184 — `rooted` refuses three `extends` forms `tsc` reads: a package (`@tsconfig/node22`), refused as `CodegenError::Package`; `".."`, refused the same way since it starts with no `./` or `../`; and `"extends": null`, which `OneOrMany` refuses as `CodegenError::Config`; triggered by any app whose tsconfig extends a shared package, the usual form; docs/PLAN.md 542-543 holds the package case as an untried fact, which the probe settles; fix: resolve a bare `extends` as `tsc` does, through `node_modules` up from the config's folder to the named file or that package's `tsconfig.json`, and read `null` as no `extends`; checked: `tsc --showConfig` of TypeScript 7.1.0-beta in scratch projects resolved `"@x/base"` and `"@x/base/tsconfig.json"` from `node_modules`, `".."` to the parent's `tsconfig.json`, and accepted `null`.
- crates/codegen/src/typescript/resources.rs:164 — `path` runs every read of a tsconfig and its `extends` chain through a closure inside a crate that docs/STANDARD.md 81-82 has take observations as values; fix: the CLI walks the chain, and codegen gives the parse of one config (its `extends` and `rootDir`) and the placement over the texts read; checked: read of lines 164-224 and crates/cli/src/resources.rs:44-49.
- crates/codegen/src/typescript/resources.rs:19 — `Field`, `written`, `Config`, `Options`, and `path` sit under no divider, models split by an operation; fix: `[MODELS]` then `[OPERATIONS]`; checked: read of the file.

### [02.18]-[TYPESCRIPT_BUILDERS_RS]

`crates/codegen/src/typescript/builders.rs`:
- crates/codegen/src/typescript/builders.rs:20 — a vendor module's last segment becomes `export const <vendor>` unchecked, so a module `zirbana/do-x` writes invalid TypeScript; no module of today's schema triggers it; fix: `read` refuses a module whose last segment is no identifier, as `Unbuilt::Unspelled` refuses a builder name; checked: read of lines 20-46 and description.rs:144.
- crates/codegen/src/typescript/builders.rs:158 — `builder` imports another module's builder by its bare name, and genco 0.20.1 aliases no clash (`src/lang/js.rs:412-480`), so two vendor modules each holding `server` referenced from one module write two `import { server }`; no module of today's schema imports another's builder; fix: import each under `<vendor>.<name>` through the vendor object the module exports, or refuse two such builders reaching one module; checked: read of lines 144-160, genco source.
- crates/codegen/src/typescript/builders.rs:14 — every function sits under no divider; fix: `[OPERATIONS]`; checked: read of the file.

### [02.19]-[TESTS_BUILDERS_RS]

`crates/codegen/tests/builders.rs`:
- crates/codegen/tests/builders.rs:120 — `ran` keeps each refused line's number in a `BTreeSet`, dropping the diagnostic's code and count, so a wrong call refused for another reason, or one refusal standing in for two, still passes every negative case; fix: keep `(line, code)` pairs in order (`TS2345`, ty's rule name) and compare them whole; checked: read of lines 109-125.
- crates/codegen/tests/builders.rs:1028 — `inspect.getdoc` strips the leading blank line, so the case cannot see the docstring fault docs/PLAN.md 126 states; fix: assert `g.bare.__doc__` exactly; checked: read of lines 1002-1038 and python/builders.rs:240.
- crates/codegen/tests/builders.rs:2425 — no case holds a builder name JavaScript spells and Python cannot (`_`), since no refusal of it exists (see python/builders.rs:57); fix: a Python case beside the TypeScript one, once that refusal lands; checked: read of lines 2400-2441.
- crates/codegen/tests/builders.rs:14 — `Runner`, the runners, `Unran`, `ran`, `rooted`, and the cases sit under no divider; fix: dividers in table order; checked: read of the file's head.

## [03]-[PACKAGES]

Faults in the hand-written files of `packages`:

### [03.1]-[KERNEL_TS]

`packages/javascript/zirbana/src/kernel.ts`:
- packages/javascript/zirbana/src/kernel.ts:24 — `keyed` matches by `===`, which compares primitives by value, so the word `secret()` returns (generated `secret` returns the literal `"secret"`) loses identity: with two `secret()` settings, an env reading one of them prints `"secret"`, and with one declared secret, every inline `secret()` in an env prints that setting's key; at run time with no type checker, a text equal to a settings key also passes as that reference (DESIGN 03.3 says each step refuses at the writer's call a value no builder returned); fix: have the generated `secret` return a fresh carrier per call that prints as `"secret"` (an object whose `toJSON` returns the word), and have `named` match objects alone so a text stays as passed; checked: probe of `app('x', node('.', {env: {X: s.a}}), {settings: {a: secret(), b: secret()}})` printed `{"X":"secret"}`, the inline case printed `{"X":"only"}`, and the text `'v'` printed as key `v`.
- packages/javascript/zirbana/src/kernel.ts:68 — `among` returns any value no kind, row, or word matched, so `place('container:x')` prints `{"thing":"container:x"}` with no builder behind it, and `place({entry: [...]})` prints the plain row, against DESIGN 03.3's "each step refuses at the writer's call a value no builder of its kind returned"; fix: have the generator pass `among` the union's plain members (`Form` words, tagged records such as `{queue}` of `serves`), and have `among` throw `refused` for any other value; checked: probe of the generated `place` printed both values unrefused.
- packages/javascript/zirbana/src/kernel.ts:77 — `some` destructures `[first, ...rest]`, so an empty list passed at run time becomes `[each(undefined)]`: `environment('e', {apps: []})` throws "was given undefined", and `instance(postgres, 'p', {serves: []})` prints `"serves":[null]`, where DESIGN 03.3 says the engine refuses an empty list at its field's path; fix: `return items.map(each)` with the tuple type kept on the signature; checked: probe printed both results.
- packages/javascript/zirbana/src/kernel.ts:19 — `attach` spreads each row, so a `null`, number, or boolean process row becomes `{}`, a valid process that runs its base's entry, and a text row becomes `{"0":…}`; fix: have `attach` throw `refused(builder, 'processes', 'a process row', row)` for a non-object row before spreading; checked: probe of `app('x', node('.'), {processes: {web: null}})` printed `{"web":{}}`.
- packages/javascript/zirbana/src/kernel.ts:30 — a wildcard step reads an array as an object, so `needs: [postgres()]` passed at run time becomes the map `{"0": …}` instead of reaching the document as a list the engine refuses, where Python's `at` leaves a non-`Mapping` as it is (_kernel.py:58); fix: return `held` for `Array.isArray(held)` in the guard at kernel.ts:29; checked: `Object.fromEntries(Object.entries(["x","y"]))` printed `{"0":"x","1":"y"}`.
- packages/javascript/zirbana/src/kernel.ts:24 — `named` filters every entry of `keys` for each leaf it resolves, a linear search per value that CLAUDE.md ("looks keyed data up by key, never a repeated pass or linear search") refuses; fix: build one `Map` from each value to its keys once per `keyed` call (`Map.groupBy(Object.entries(keys ?? {}), ([, kept]) => kept)`) and read it per leaf; checked: read of kernel.ts:22-34.
- packages/javascript/zirbana/src/kernel.ts:39 — `refused` calls `JSON.stringify`, which throws its own `TypeError` for a BigInt or a cyclic value, so the builder's message naming builder and field is lost; fix: describe the value with `inspect` from `node:util`, which also names a function, in place of the `typeof value === 'function'` branch; checked: probe of `thing(10n, …)` threw "Do not know how to serialize a BigInt".
- packages/javascript/zirbana/src/kernel.ts:3 — `export const { version } = manifest` makes the emitted `dist/kernel.d.ts` declare `export declare const { version }: { name: string; version: string; description: string; … }`, publishing the whole manifest's type; fix: `export const version: string = manifest.version`; checked: read of dist/kernel.d.ts:1-5.
- packages/javascript/zirbana/src/kernel.ts:1 — the file has no section divider and mixes `[CONSTANTS]` (`reference`, `called`), `[TYPES]` (`Kind` at :36), and `[OPERATIONS]`, against CLAUDE.md [05]; fix: `[TYPES]`, `[CONSTANTS]`, and `[OPERATIONS]` dividers, with `Kind` moved under `[TYPES]`; checked: read of the whole file.

### [03.2]-[TEST_TS]

`packages/javascript/zirbana/src/test.ts`:
- packages/javascript/zirbana/src/test.ts:65 — `attached` keeps its promise after the attach child exits, so every later `fixture` or `release` writes to a destroyed stdin, which raises no event (the write callback alone gets `ERR_STREAM_DESTROYED`), and waits on an entry no handler settles, so the test hangs until its timeout; fix: set `attached = undefined` in the `exit` handler so the next call starts a new child; checked: probe writing to a child's stdin after `exit` showed `destroyed true`, no `error` event, and the callback error alone.
- packages/javascript/zirbana/src/test.ts:71 — `child.unref()` and `stdin.unref()` run at spawn, so when `session attach` exits before its hold line, the loop ends before `exit` fires: the rejection naming its status is never seen, and a top-level `await fixture(...)` ends with Node's status 13 ("unsettled top-level await"); fix: call both `unref`s in the first-line branch, once the hold arrives; checked: probe of the same spawn pattern on `sh -c 'exit 3'` ended with 13 in all 15 runs, and with the `unref`s moved there it printed "rejected: ended 3".
- packages/javascript/zirbana/src/test.ts:85 — `relational` reads a missing value as `''`, a port as `Number` (so `''` gives 0 and a malformed value gives `NaN`), and TLS as `=== 'true'`, so a wrong engine answer becomes a plausible record; fix: decode `values` with the readers codegen already writes for app files (port 1 to 65535, `true` or `false`, refusing a missing key), as tests/fixtures/portfolio/resources.ts:93-110 does; checked: read of test.ts:84-97 against session.rs:327, which answers a property-to-text map.
- packages/javascript/zirbana/src/test.ts:8 — `RelationalDatabase` is a hand-written copy of the record codegen writes for each app file (tests/fixtures/portfolio/resources.ts:50-60, its property names taken from the catalog), so the two drift apart; fix: have codegen write each category's record and reader into the declaring package's generated module, and have `Fixed` map each request to that record; checked: read of both files.
- packages/javascript/zirbana/src/test.ts:78 — `asked` registers the waiting entry and refs stdout before `JSON.stringify` runs, so a request that cannot be serialized (a BigInt at run time) leaves an entry that holds stdout ref'd and the process alive forever; fix: build the line first, then register, ref, and write; checked: read of test.ts:75-82.
- packages/javascript/zirbana/src/test.ts:8 — the file has no section divider over `[TYPES]` (the interfaces, `Fixed`), `[SERVICES]` (`attached`, `attach`, `asked`), and `[OPERATIONS]`; fix: those dividers in table order; checked: read of the whole file.

### [03.3]-[PLATFORM_TS]

`packages/javascript/zirbana/src/platform.ts`:
- packages/javascript/zirbana/src/platform.ts:9 — the bare `catch` turns every resolution failure (`ERR_PACKAGE_PATH_NOT_EXPORTED`, a malformed `package.json`) into `undefined`, which engine.ts:7 and test.ts:43 report as "not installed"; fix: return `undefined` only for an error whose `code` is `MODULE_NOT_FOUND`, and rethrow every other (`module.findPackageJSON` throws `ERR_MODULE_NOT_FOUND` for a missing package too, so it removes nothing); checked: read, and a probe of `findPackageJSON` on a missing package.
- packages/javascript/zirbana/src/platform.ts:4 — the file has no `[CONSTANTS]` or `[OPERATIONS]` divider; fix: add both; checked: read.

### [03.4]-[ENGINE_TS]

`packages/javascript/zirbana/src/engine.ts`:
- packages/javascript/zirbana/src/engine.ts:10 — `spawnSync` leaves the engine a separate child, so a SIGTERM sent to the launcher alone (by npx's forwarding, a supervisor, or a CI cancel) kills Node by default and orphans a running `zirbana up` with the terminal still inherited; fix: `process.execve(binary, [binary, ...process.argv.slice(2)])`, which replaces the launcher with the engine so every signal and the exit status are the engine's own; checked: probe of the same `spawnSync` pattern showed `sleep` reparented to pid 1 after `kill -TERM` of the launcher, and `process.execve` on Node 26.13.1 replaced the process and returned the child's status 7.
- packages/javascript/zirbana/src/engine.ts:5 — the entry point's statements sit under no `[COMPOSITION]` divider; fix: add it; checked: read.

### [03.5]-[DEFINITION_TS]

`packages/javascript/zirbana/src/definition.ts`:
- packages/javascript/zirbana/src/definition.ts:33 — `JSON.stringify` prints `NaN` and `±Infinity` as `null`, and the engine reads `null` in an `Option` field as absent (serde_json-1.0.154 de.rs:1677-1681 `visit_none`; `Process.cpus` and `port` are plain `Option` at crates/document/src/app.rs:372-376), so `cpus: NaN` silently becomes "no limit", where the Python runner refuses with `allow_nan=False`; fix: give both `JSON.stringify` calls a replacer that throws a `TypeError` naming the key for a non-finite number, which the existing `catch` reports; checked: `JSON.stringify({a: NaN, b: Infinity})` printed `{"a":null,"b":null}`.
- packages/javascript/zirbana/src/definition.ts:16 — `placed` accepts a frame at line `0`, and `emit` then drops the whole `written.json` map; this is recorded in docs/PLAN.md 03.14; fix: the `find` accepts a line above `0` only; checked: read.
- packages/javascript/zirbana/src/definition.ts:6 — the file has no `[CONSTANTS]` (`own`), `[OPERATIONS]` (`placed`, `failed`), or `[COMPOSITION]` divider; fix: add those three; checked: read.

### [03.6]-[ZIRBANA_TSCONFIG_JSON]

`packages/javascript/zirbana/tsconfig.json`:
- packages/javascript/zirbana/tsconfig.json:16 — the package's own sources are checked without `noUncheckedIndexedAccess` and `noUnusedLocals`, which tests/fixtures/tsconfig.json:10-11 applies to consumer definitions; fix: add both options; checked: read of both files.

### [03.7]-[ZIRBANA_PACKAGE_JSON]

`packages/javascript/zirbana/package.json`:
- packages/javascript/zirbana/package.json:6 — the manifest states no `engines`, where BRIEF 09 and ARCHITECTURE 07 say a manifest states the runtime its package is built for (Node 26); the `engines` exemption at ARCHITECTURE 04.3 covers `@zirbana/worker` alone; fix: `"engines": { "node": ">=26" }`; checked: read of package.json and docs/ARCHITECTURE.md:352 and 634.

### [03.8]-[TESTS_TEST_FIXTURES_PY]

`packages/python/zirbana/tests/test_fixtures.py`:
- packages/python/zirbana/tests/test_fixtures.py:23 — `_defined` reads `document.json` and `written.json` before anything checks the status, so a failing runner raises `FileNotFoundError` and its stderr never shows; fix: `assert run.returncode == 0, run.stderr` before the reads; checked: read.
- packages/python/zirbana/tests/test_fixtures.py:166 — each refused case passes on any error on line 2 whose rule is not `unresolved-*`, so an unrelated diagnostic (for example a different `invalid-argument-type`) satisfies it; fix: have each `REFUSED` entry state the rule ty names for it, and compare the set of `(line, rule)` pairs; checked: read of :140-167.
- packages/python/zirbana/tests/test_fixtures.py:164 — the refusal test parses ty's concise text by splitting on `:`, where ty writes structured output; fix: `--output-format gitlab`, then read `location.path`, `location.positions.begin.line`, and `check_name` with `json.loads`; checked: `ty check --output-format gitlab` on a probe file printed those fields.
- packages/python/zirbana/tests/test_fixtures.py:12 — the module has no section divider, and the constant `REFUSED` sits at :140 between test functions, where CLAUDE.md [05] puts constants under `[CONSTANTS]` ahead of operations; fix: `[CONSTANTS]` holding `ROOT` through `REFUSED`, then `[OPERATIONS]` for the helpers and tests; checked: read.

### [03.9]-[ZIRBANA_PYPROJECT_TOML]

`packages/python/zirbana/pyproject.toml`:
- packages/python/zirbana/pyproject.toml:1 — no table has a divider, where CLAUDE.md [05] names configuration sections by their tool, as Cargo.toml:1-36 and deny.toml do; fix: `[BUILD]`, `[PROJECT]`, `[MATURIN]`, `[UV]`, `[PYTEST]`, and `[RUFF]` dividers; checked: rg for dividers across the repository's TOML files.

### [03.10]-[ZIRBANA_KERNEL_PY]

`packages/python/zirbana/python/zirbana/_kernel.py`:
- packages/python/zirbana/python/zirbana/_kernel.py:48 — `named` matches by `is`, and the generated `secret()` returns the interned literal `"secret"` (_generated/__init__.py:971-973), so two `secret()` settings make an env print `"secret"`, and one declared secret captures every inline `secret()`; a text equal to a key also passes as that reference; fix: have the generated `secret` return a fresh `str` subclass instance per call, so `is` holds per call and `json` still prints `"secret"`, and have `named` match records alone; checked: probe printed `{'env': {'X': 'secret'}}`, `{'env': {'X': 'only'}}`, and `{'env': {'X': 'a'}}`.
- packages/python/zirbana/python/zirbana/_kernel.py:139 — `among` returns any value it did not match, so `place({"entry": ["x"]})` accepts a row no `app` returned and `among("container:x", …)` accepts identity text, where DESIGN 03.3 says a row no `app` returned is refused at run time in Python; fix: as in kernel.ts, the generator passes the union's plain members and `among` raises `_refused` for anything else, a `Mapping` that is not a `Row` included; checked: probe of the generated `place` accepted the plain dict.
- packages/python/zirbana/python/zirbana/_kernel.py:21 — `Row` copies a `_Written` record into a plain `dict` subclass with no `site`, so a refusal names no line of a process row; this is recorded in docs/PLAN.md 03.14; fix: `Row` keeps the row's `site`; checked: probe showed `hasattr(Row(w, "ref"), "site")` is `False`.
- packages/python/zirbana/python/zirbana/_kernel.py:33 — the site is the first frame outside the package whatever its file, so a builder called from `exec` of a string or from `python -c` records `('<string>', n)` in `written.json`, where the contract is a file of the writer's source and the TypeScript kernel skips frames naming no path (DESIGN 03.4); fix: take the first frame whose `co_filename` is an absolute path, `next(…, None)` when there is none, and have `placed` skip a record with no site; checked: probe printed `('<string>', 2)` for an exec'd builder.
- packages/python/zirbana/python/zirbana/_kernel.py:86 — `stated` recurses without bound, so a cyclic definition (`tools["apps"] = [tools]`) ends in a `RecursionError` traceback from `_kernel.py` with status 1, instead of the runner's "declares a backend JSON cannot hold" (definition.py:29-30); fix: have `stated` carry the ids of the containers on its path and raise `ValueError` on a repeat, which the runner's existing `except` reports; checked: probe run of `python -m zirbana.definition` on that file.
- packages/python/zirbana/python/zirbana/_kernel.py:48 — `named` builds a list over every key for each leaf, a linear search per value; fix: one dict from `id(value)` to its keys, built once per `keyed` call; checked: read of :45-69.
- packages/python/zirbana/python/zirbana/_kernel.py:9 — `__all__` opens the module ahead of every declaration, and no section divider exists, where CLAUDE.md [05] puts `__all__` under `[EXPORTS]` closing the module; fix: `[CONSTANTS]`, `[MODELS]`, and `[OPERATIONS]` dividers, with `__all__` moved under `[EXPORTS]` at the end; checked: read.

### [03.11]-[ZIRBANA_DEFINITION_PY]

`packages/python/zirbana/python/zirbana/definition.py`:
- packages/python/zirbana/python/zirbana/definition.py:13 — `sys.argv[1]` is read unguarded, so a run naming no file raises `IndexError`; this is recorded in docs/PLAN.md 03.14; fix: exit with a sentence naming the missing definition, as definition.ts:30 does; checked: probe run without an argument ended in `IndexError: list index out of range`.
- packages/python/zirbana/python/zirbana/definition.py:9 — the entry point sits under no `[COMPOSITION]` divider; fix: add it; checked: read.
