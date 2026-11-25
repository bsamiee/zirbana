BASE: 59572a0. Target: `SCRATCH/agents/ahead-06-s2/gaps.md` with `tests/ahead/s2/spellings.rs`.

## 1. Verdict

`fix`. The draft's facts hold where it cites them, but it misses that decision [302] fails at apply for every hyphenated queue and for a queue at pgmq's 47-character limit, it under-scopes the pgmq collision, and it keeps refusals at planning that a later growth step turns into a forced rename.

## 2. Faults by harm

**F1 `decision`, `wrong-fact`, decisions [302] and [271], `ARCHITECTURE.md:656` trial [35].** `pgmq.convert_archive_partitioned` fails on every queue whose spelling holds `-`, which covers every queue of an app like `photo-desk` and named queue `uploads-in`. `pgmq@v1.13.2:pgmq.sql:1736` and `:1747` build the rename by unquoted concatenation, and `main` still does. In the trial, both `uploads-in` and `photo-desk_uploadqueue` failed with `ERROR: syntax error at or near "-"`. Trial [35] is owed before S9, and this result fails it. There are two fixes:
- `research/work-model.md` [new-1] takes pgmq and pg_partman out entirely, which removes the cause. Text if adopted: "replaces [302]; a queue table is made by the engine's own SQL, every identifier through `format('%I')`".
- If [282] stands, the draft text for [302] reads: "…its archive is made partitioned by the SQL of `postgres.sql`, every identifier through `format('%I')`, and `partman.create_parent` called on it, in place of `pgmq.convert_archive_partitioned`".

**F2 `fault`, `wrong-fact`, `crates/catalog/src/lib.rs:73` `Some(47)`, gap [04.2][06], decision [111].** A queue of exactly 47 characters passes `pgmq.create` but fails the convert. PostgreSQL cuts `archived_at_idx_<q>_old` to 63 bytes, which equals `archived_at_idx_<q>`, and the run gave `ERROR: relation "archived_at_idx_qqq…" already exists`. A 46-character queue passed and a 48-character one was refused by pgmq. Change: the limit becomes 46, or 45 under F3. The test at `spellings.rs:265` then uses `"q".repeat(40)` and `By::Limit(46)`.

**F3 `decision`, `naive-scope`, draft F3, decisions [302] and [271].** The `_old` collision is only one of three. pg_partman names its children `a_<q>_default` and `a_<q>_p<YYYYMMDD>`, and any of them equals the archive of app `<q>`'s private queue under key `default` or `p20261126`. The trial showed what happens:
- `a_w_default` was made first and then attached as `a_w`'s default partition
- `y_default` was made after `y` and took `a_y_default`, so `pgmq.archive` on it failed `violates partition constraint` at run time
- `y_p20261126` took a child that retention drops

A collision needs a named spelling (no `_`) and an unnamed one (one `_`). Writing the `.` as `__` makes the two shapes disjoint under any `_<suffix>`, and in the trial `v__old` and `v__default` stayed apart from `v`'s children. Drafted text: "A private queue's spelling writes `.` as `__`, the queue category's data of decision [446], and every queue's owner text is at most 45 characters".

**F4 `structure`, `coupling`, decisions [274] and [447], `crates/types/src/identity.rs:21-29`.** Refusing `--` per request at planning means a name that passes once can be refused at a later growth step. For example, app `photo--desk` holds a database, then adds `queue()`. It must be renamed, the database's spelling changes, and its data is orphaned, which decision [70] calls a gap of a form. A `Name` also becomes a route's host name (`identity.rs:15`), and Boulder refuses any label with `--` in positions 3–4 that is not valid punycode (`letsencrypt/boulder@b55a1ef652ac:policy/pa.go:392-400`), so a certificate fails at apply anyway. Change: `named` refuses `--`, leaving `labelled` alone so IDN `Domain`s still pass, and `Rule::Name` reads "…and inner hyphens, never two in a row…". This deletes decision [274], the queue use of `By::Spelling`, and most of the test's `REFUSED`/proptest rows. A `--` owner then becomes `Value` at the decode path.

**F5 `decision`, `wrong-fact`, draft F2 and decision [446].** `-s3alias` is SeaweedFS's rule alone. RustFS 1.0.6 accepted `a-s3alias` and refused `xn--abc` (the trial's table below). `spelled(owner, category)` reads data keyed by category, while [446] says "of its member". Text that settles both: "A category's spelling data refuses what any of its members refuses, so a change of member refuses no share: a bucket ending `-s3alias`". Vendor buckets of decision [389] end in a hash, so they are unaffected.

**F6 `decision`, `tame-landing`, draft F1, decisions [365] and [448].** The facts are right, but the draft keeps dead rules. No database or role name can equal one of the six words or another name, so the six words, [448]'s `Duplicate`, and their catalog data should go. App `pg` is the only spelling that starts with `pg_`. The counterexample to refusing it at planning: an app `pg` that holds `kv()` later adds `postgres()`, the forced rename changes the `pg_state:` prefix, and its sessions are lost. Text: "`Id<App>` refuses `pg` at check, as `Id<Environment>` refuses `local` (`identity.rs:126`), since PostgreSQL reserves roles beginning `pg_` (`catalog.c:319-325`, `user.c:358-363`); amends [365] and [448], dropping the six words and the reserved `By` word".

**F7 `structure`, `coupling`, `KEY_VALUE`, the full golden.** The pick holds: `Category`'s kebab display (`crates/catalog/src/lib.rs:27-33`) derives `valkey-key-value` with no new string, while `valkey-kv` would need a second word table. But `work-model.md` [new-10] makes one `kv()` instance and one stream instance per app, which plan section 01.5 row [04] sends to S2, so one fixed name stops being unique. [new-1] also removes pgmq. The draft names neither, and both change S2's goldens.

**F8 `reduction`, open behavior 1.** `Instance.name` stores what [270] derives from `(category, member)`. Derive it with one method, so it returns `Placed.id`'s name where a writer stated one and [270]'s word otherwise, with no stored field.

**F9 `fault`, the test's imports.** `spellings.rs:24` imports `Os` from `zirbana_resolver`, but in the working tree `Os` sits in `zirbana_types` (`crates/resolver/src/local.rs:9`). Separately, `By::Spelling`'s noun phrase breaks the clause form of every other `By` word (`refusal.rs:160-200`): "which its member refuses as a spelling".

**F10 `fault`, `missing-join`, SeaweedFS's admin identity.** The admin identity is `"admin-" + accessKeyId[:8]` (`seaweedfs@4.55:weed/s3api/auth_credentials.go:565-570`). The key id is 32 mixed-case `Alphanumeric` characters (`crates/store/src/record.rs:114`), and a bucket user is its lowercase spelling (decision [281]). App `admin` can therefore meet it, if rarely. Draw the key id from `A-Z0-9`. The name then holds an uppercase letter or is all digits, and neither can equal a lowercase spelling that starts with a letter.

Confirmed as written: draft F4 (`DESIGN.md:246`, `:361`, `:371`, `parts.md:53`; BASE's plan S2 row also stated it, and the working tree has corrected it), and draft F5 (`tests/src/document.rs:139-141`, `tests/src/catalog.rs:261-263`).

Open behaviors settled:
- An owner past its limit that also holds `--` gets two refusals under decision [387] at BASE, since they differ by `by`. Under F4 it gets one at check, then the limit at planning.
- An extension listed twice is refused once and created once: `Vec` (`postgres.rs:25`) is collected into a `BTreeSet` (`parts.rs:189`).

## 3. Trials

On image `zq:19` (PostgreSQL 19.0, pgmq 1.13.2, pg_partman 5.5.0):

| Case | Result |
| :--- | :--- |
| Convert of `uploads-in` and `photo-desk_uploadqueue` | syntax error |
| `x_old` made before `x`, then `x` converted | `a_x_old` already exists |
| `w_default` made before `w`, then `w` converted | `a_w_default` attached to `a_w` |
| `y_default` made after `y` was converted | archive fails on the partition constraint |
| Queue of 47 characters | convert fails on the cut index name |
| Queue of 46 characters | passes |
| Queue of 48 characters | refused by pgmq |
| `v__old` and `v__default` beside `v` | stay apart |

A bucket made with signed `PUT` on each local member:

| Bucket name | RustFS 1.0.6 | SeaweedFS 4.55 |
| :--- | :--- | :--- |
| `xn--abc` | 400 | 400 |
| `a-s3alias` | 200 | 400 |
| `a--ol-s3`, `a--x-s3`, `a--table-s3`, `sthree-a`, `amzn-s3-demo-a`, `a--b` | 200 | 200 |

Each container, and the one anonymous volume I made, is removed. No images were pulled.

## 4. Closing

- What changed: no file of the repository. The ranked faults above give the text to land, and the alternatives `valkey-kv` and planning-time `pg_` and `--` were refused for the reasons stated in F4, F6, and F7.
- Breaks: none, since `draft` mode has none.
- Decisions amended: [302] by F1 and F3, [111] and [273] by F2, [274] and [447] by F4, [446] by F3 and F5, [365] and [448] by F6. Open row [136] changes with F4 and F6. This round closes no row.
- Spec lines the code contradicts: `DESIGN.md:246`, `:361`, `:371` and `parts.md:53` against [484] as amended, and `crates/catalog/src/lib.rs:73` against trial [35].
- Unverified: the self-hosted case passes `checked`. Settle with `ZIRBANA_SCRATCH=SCRATCH .claude/tools/check.sh second-draft-s2-gaps -p zirbana-tests -- tests/src/spellings.rs`.
- Unverified: SeaweedFS compares identity names by case. Settle with `gh api 'repos/seaweedfs/seaweedfs/contents/weed/s3api/auth_credentials.go?ref=4.55'`, reading the lookup by name.
- Unverified: B2 reserves the `b2-` prefix, which a backend named `b2` would meet under decision [389]. Settle by reading Backblaze's bucket-name rules.
