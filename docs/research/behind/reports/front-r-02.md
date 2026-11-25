BASE: `e45d588` at my start. `own.patch` is built on `1552391`, which already holds the writers' rebuild `87590ca`.

The slice is done and everything passed on a fresh export of `1552391` with `own.patch` applied: `cargo metadata --locked` 0, `cargo xtask check` 0, fmt 0, workspace clippy 0, workspace dylint 0, doc 0, nextest over tests, codegen, catalog, drivers and cli (2540 passed, 0 failed, 1 skipped), `tsc --build tests/fixtures` 0, pytest 0. The patch is `/private/tmp/claude-501/-Users-bardiasamiee-Developer-zirbana/886614f8-167d-45a6-86c0-14852d122e40/scratchpad/agents/front-r-02/own.patch`. It holds my hunks only, rebuilt from HEAD by `mine.py` in the same folder, and applies cleanly to a fresh export. Before you land it, delete `crates/catalog/src/stream.rs` and `stream/valkey.rs` in the checkout: the patch removes them, but I don't delete files I didn't create.

**What a consumer now gets**
- **TLS on every record ([628]).** Every property list ends in `TLS`, read as a boolean in each language, and anything but `true` or `false` is refused in the one failure (`flag_neither_true_nor_false`).
- **`READ_URL` ([628]).** A database's record holds it, hidden like every URL.
- **C# connection strings.** `Keywords(url, tls)` writes `SSL Mode=VerifyFull` or `Disable`, a cache's `Configuration` adds `ssl=`, and a database gains `ReadConnectionString`. A trial with Npgsql 11.0.0, StackExchange.Redis 3.4.35 and Valkey.Glide 1.2.0 compiled the golden and parsed each string.
- **Stream on PostgreSQL ([572], stale-forms F1).** A stream now sits on PostgreSQL's instance: the stream row is gone from the Valkey forms, kept key-value data's form moved to `key_value/valkey.rs`, and the store word is `postgres` in all four goldens. C#'s stream record gains its connection string and link tuple.
- **Identity and mail categories, for slice [01]'s `given`.**
  - `Category::Identity` sits on `Member::Zitadel`, pinned at v4.20.6 by index digest (read with `regctl`), port 8080 from its `cmd/defaults.yaml`. Its list is `ISSUER`, `DISCOVERY_URL`, `JWKS_URL`, `AUDIENCE`, `TLS`.
  - `Category::Mail` is a private queue on PostgreSQL with `STORE`, `URL`, `NAME`, `FROM`, `TLS`.
  - `ClientId`, `ClientSecret` and `Callback` exist for `identity({ callback })`; `given` must add them per request, `CLIENT_SECRET` only on an app with a process.

**Choices no decision stated, and pushback**
- `TLS` is a boolean rather than a mode, because every client's own switch is one and the URL already carries PostgreSQL's full mode. Decision text to add to [628]: "`TLS` is `true` or `false`."
- `SENDERS` is refused: [564] has the URL name the home database, and the mover carries sends between databases.
- `FROM` comes from `research/integrations.md` 02.2 row [05], not from any decision.

**Not built, open for you or a later slice**
- [568]: `kv()` keeps a fixed `1gb` `maxmemory` and one server for every request. Drawing it from the machine needs memory from recorded placement (slice [04]) and a fraction no decision states.
- Mail's and identity's `events` queues are nested records a flat property list can't express.
- The Zitadel login UI image is not pinned.

**Breaks** are in `breaks.tsv`: 8 production breaks turned tests red, and the ninth (TLS read as text) was refused at compile. Removing `parameterizable_body` from the golden module's lint expectation in `tests/src/resources.rs` was needed: it is unfulfilled now that only one store-word type is generated.

**Spec lines the code now contradicts**
- `docs/SHAPE.md:452`: identity's list varies per request.
- `docs/SHAPE.md:453-454`: lists lack `READ_URL` and `TLS`.
- `docs/DESIGN.md:239`: identity's member is still "None".

**Proposed `[FRONT]` text for phase [R]:** "Open: decisions [620] to [638] written; slice [02] landed: every list ends in `TLS`, read as a boolean, a database's holds `READ_URL`, a stream sits on PostgreSQL's instance, and identity and mail hold their lists; owed: slices [01], [03], [04], and [568]'s `maxmemory`."

Unverified: TLS against a hosted vendor; it needs a live case against Neon with `sslmode=verify-full`.
