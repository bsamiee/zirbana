BASE `33af3bb` — target `3519fc5` (phase [03] shapes rebuild), mode `landed`, adversary.

## Verdict: `fix`

Keep the rebuild's basic form. The new declarations are not whole at their readers: `kv` cannot be explicitly placed, bucket options disappear during resolution, and the repeated-`serves` guarantee is narrower in code than in its decision.

These are model and integration faults, not reasons to return to handwritten account decoders or a second `Keep` type.

## Findings, ranked by harm

### F1 — `fault` / `missing-join`

`crates/document/src/environment.rs:160`, `crates/resolver/src/parts.rs:134`, decisions [173], [371], [484].

`kv()` is its own request and category but cannot be the part of a writer's instance. The fresh decoder test returned:

```text
environments[0].instances[0].part:
unknown variant kv, expected one of postgres, bucket, cache, stream
```

This confirms product audit F1 and adds a worse consequence: both generated builders end their selection with an unconditional `stream` branch.

Executing the Python declaration source from the uninstalled archive returned the following. The only shim supplied package-version metadata, not builder logic.

```python
kv()                       # 'kv'
instance(kv, 'sessions')   # {'part': 'stream', 'id': 'instance:sessions', ...}
```

The Python type checker would reject that call, but an ordinary Python run silently writes another part. TypeScript has the same conditional in `src/generated/zirbana.ts:789`. The generated schema's `Part` also lacks `kv`.

Change the existing owners:

```rust
// document/src/environment.rs, Part
/// Kept key-value data.
Kv,

// resolver/src/parts.rs, category selection
Part::Kv => Category::KeyValue,
```

Regenerate with `cargo xtask write`.

I tried exactly those production edits in the private archive:

- All five instance decoder cases passed.
- A named KV instance and a derived stream resolved to separate categories.
- `cargo xtask write` exited 0.
- The regenerated Python builder returned `part: 'kv'`.

Also make the generator refuse an unrecognized callable instead of using the last member as a catch-all. That separate generator change was not tried.

**Amend [371]:** "`instance` takes `postgres`, `bucket`, `cache`, `kv`, or `stream`; `queue` is refused at `part`, and a writer places a queue by naming it in `serves` of a PostgreSQL instance."

No new consumer word or builder is needed.

### F2 — `fault` / `missing-join`

`crates/resolver/src/parts.rs:35–43`, `:190`, decisions [386], [464]–[468], [531].

The decoded bucket's four wanted properties are discarded:

```rust
Request::Bucket(_) => (ShareKind::Bucket, owner, None),
```

I resolved two otherwise identical local media applications, one with an empty bucket record and the other with all four fields stated. Both returned exactly the same resources, containing `kind: Bucket`. The independent inequality test failed.

Carry the existing `Objects` value in:

```rust
ShareKind::Bucket(Objects)
```

Give `Objects`, `Origin`, and `Days` the ordering and clone traits needed by the existing ordered share collection. Construct `ShareKind::Bucket(objects.clone())` at the request join and adapt the existing readers.

No second option record belongs beside `document::Objects`. The planner's form-specific refusals and provisioning should consume that value.

Test four independent field-level observations. A negative hosted-form case must name the actual form and option, not merely return an error.

The downstream provisioning belongs to its planned phase; this loss at the model boundary is already real.

[Cloudflare's S3 compatibility table](https://developers.cloudflare.com/r2/api/s3/api/) independently confirms the support for CORS and lifecycle writes and the absence of bucket policy and versioning writes.

[Backblaze's version documentation](https://www.backblaze.com/docs/cloud-storage-s3-compatible-api-bucket-versions) and [lifecycle API](https://www.backblaze.com/apidocs/s3-put-lifecycle-configuration) confirm its versioned behavior and paired expiration rules. The researched alternative in `open-rows-8.md` is not identical to absent versioning: a one-day noncurrent expiration still leaves old versions for a time.

Decision [468] must distinguish whether `false` means *do not request enabling*, consistent with never suspending, or imposes cleanup. Silently treating those as equivalent changes retention.

No vendor calls were made.

### F3 — `fault` / `self-contradiction`

`crates/document/src/environment.rs:364–373`, decision [160].

`serves` entries are collected into a set only for checking unresolved references. A second valid `app:portfolio` or valid named queue `uploads` is accepted.

Both independent regression cases failed, observing `Ok(Ok(Document …))`.

The existing tests at `tests/src/environments.rs:813` and `:830` cover repeated **unresolved** entries, not repeated valid ones.

If [160]'s literal guarantee that a repeated entry is refused once is intended:

- Group entries by `Serve`.
- Validate once per group.
- Return the existing `Unresolved` once when invalid.
- Otherwise, return `Duplicate` naming the app or queue owner and the instance when the group contains repeated entries.

Keep both valid and invalid repeated cases, asserting the exact refusal kind and subject.

If the intent was solely to deduplicate diagnostics, amend [160] instead:

> A repeated unresolved `serves` reference produces one `Unresolved`; repeated valid references are idempotent.

Do not claim the broader guarantee with the current implementation.

### F4 — `fault` / `naive-scope`

`crates/document/src/app.rs:94–112`, `:186–192`, `crates/document/src/account.rs:19–32`, product audit F8, decisions [470], [533], BRIEF [70].

Three shape joins remain open:

- `Stream` is a unit variant rather than a record with default seven-day `retention`. This is already row [189].
- `Request` cannot hold a `ProcessReference`, although that type exists for `place` and `route`.
- `Account` lacks the `registry` field of the eventual cluster form.

Add the existing reference form to `Request`, a typed endpoint share at resolution, and generated builders and accessors. Do not introduce a second consumer reference syntax.

Stream needs its retention-bearing record, using the existing duration owner, and preservation into the sending path. Registry and cluster execution remain scheduled work.

F8's growth barrier also stands. Placement and app declarations split `replicas` such that an explicitly too-small count forces an app declaration edit when adding machines. The proposed default of one replica per placed machine in `open-rows-8.md` improves omitted counts but cannot solve explicitly stated ones.

An environment's placement policy should own escalation of capacity.

The catalog's `DATABASE` vocabulary at `crates/catalog/src/lib.rs:65–76` has no stable read endpoint. Add one when replicas are introduced. Do not mechanically add `TLS` to every output where the endpoint itself already expresses transport.

The design still needs one connection contract that survives hosted and self-hosted forms.

### F5 — `tooling` / `tame-landing`

`crates/document/src/document.rs:83–91`, STANDARD [113].

The package-only Dylint check exited 1:

```text
error: `read` has one reader, `decoded`
```

This is the known lint-scope fault, not evidence that `read<T>` should be nested.

Actual cross-crate readers are:

- `xtask/src/lib.rs:110`
- `crates/planner/src/guest.rs:138`
- `crates/drivers/src/docker/deadline.rs:23`
- `tests/src/deadline.rs:98`

The tests-package Dylint check passed.

Keep one decoder of a complete record and its error path. Repair lint scope rather than duplicate the decoder. Row [113] already records this; retain it with the reproduced command and exact diagnostic.

## Ten-company consequences

| Company | Consequence |
|---|---|
| Marketplace | Explicit placement of kept session data fails. |
| Tenant SaaS | Regional databases require stable read endpoints and identifiable restore boundaries. |
| AI product | Vector and object data lifecycle must survive a form change. |
| Ledger | Independently movable databases need explicit restore and failure domains. |
| Device fleet | Stream retention and independent capacity limits remain incomplete. |
| Media pipeline | All four bucket options disappear before planning. |
| Analytics product | A shared stream server's memory limit still couples independent consumers. |
| Mobile backend | Object lifecycle and kept session placement require preservation. |
| Shop | Session placement and bucket configuration encounter F1 and F2. |
| Developer platform | Stable process references and regional endpoint changes require the missing joins. |

The queue research explicitly finds disk, WAL, and restore points shared by databases in one instance.

These cases favor retaining one declaration while exposing distinct instance, failure, and restore domains in the plan. They do not establish that the unbuilt categories or growth drivers work.

## What stands

- **Derived account enums.** Returning to separate tag decoders loses the reduction and the variant's own error location. Pinned `serde_json` 1.0.154, `src/de.rs:1869–1900`, consumes one externally tagged enum and its closing delimiter. `Object` still supplies the record-only constraint.
- **Generic `Keep`.** A separate resolved type repeats a field set. `Keep<Start, Restart>` keeps the one owner.
- **Nonempty refusal subjects.** `nonempty-collections` 1.4.0, `src/btree_set.rs:165–170`, refuses an empty set. The type correctly owns that invariant.
- **Ordered grouping.** `itertools` 0.15.0, `src/lib.rs:4042–4047`, groups into a hash map rather than the ordered map and set needed here. Replacing `grouped` with it adds conversion and ordering work.
- **Whole-day measurement.** Jiff 1.0.2, `src/span.rs:2408–2431`, supplies duration conversion with fixed 24-hour days. The positive whole-day check remains necessary.

These alternatives do not overturn the landed form.

## Trials and checks

The supplied archive was the immediate parent of BASE. Four store-related files differed. All production areas reviewed and targeted test files matched BASE.

I refreshed those four files and checked every tracked file against `git archive 33af3bb`. No mismatch remained. The final checks ran with snapshot updates disabled.

| Command | Exit | Last result |
|---|---:|---|
| `cargo fmt --all --check` | 0 | No output |
| `cargo clippy --locked --offline -p zirbana-document -p zirbana-types -p zirbana-tests --all-targets` | 0 | Finished, 3.89 s |
| `cargo dylint --all -p zirbana-document --fail-on-no-libraries -- --all-targets --offline` | 1 | F5: single-reader diagnostic |
| `cargo dylint --all -p zirbana-types --fail-on-no-libraries -- --all-targets --offline` | 0 | Finished, 0.32 s |
| `cargo dylint --all -p zirbana-tests --fail-on-no-libraries -- --all-targets --offline` | 0 | Finished, 7.28 s |
| `cargo doc --locked --offline -p zirbana-document -p zirbana-types -p zirbana-tests --no-deps --document-private-items` | 0 | Documentation generated, 0.41 s |
| `cargo nextest run --locked --offline -p zirbana-document -p zirbana-types -p zirbana-tests --no-tests pass` | 0 | **2,231 passed, 0 skipped**, 4.624 s; metrics passed |
| `cargo xtask check` | 0 | Completed |

Document- and type-only Dylint ran before the four unrelated store files were corrected. Their sources and lint configuration were byte-identical to BASE.

## Breaks before and after

Each break was isolated, caught by the original test, and restored.

| Break | Test | Failures under break |
|---|---|---:|
| KV decodes as stream | `stated_request_decodes_as_written` | 1 |
| Default bucket behavior changed | `stated_request_decodes_as_written` | 1 |
| Remove unresolved `serves` deduplication | `app_the_backend_does_not_declare_is_refused_once_by_what_names_it` | 1 |
| Reverse uploaded basename comparison | `bare_program_other_than_its_uploaded_files_name_is_refused` | 2 |
| Omit trailing-input check | `refused_document_names_the_path_of_its_fault` | 1 |

All four new regression cases failed against the unmodified shape implementation. The named-KV alternative passed. The final unmodified BASE suite passed, including the metrics snapshot.

The commit's historical 198-break accounting was not independently reproduced by this focused set. Its existing tests can fail for the targeted behaviors but do not detect F1–F3.

No permanent repository code, documentation, or generated file changed. The private build folder was moved to Trash after the direct recursive deletion command was rejected; it is no longer in the private copy. No images were pulled or removed.

## Decisions and open rows

- **[371]** — Replace with the exact text in F1.
- **[160]** — Enforce the literal repeated-entry refusal or adopt the narrower wording in F3.
- **[386], [464]–[468]** — Retain the existing type owners. Preserve request fields through resolution and settle the B2 interpretation before asserting equivalent behavior.
- **STANDARD [189]** — Retain; add the joined retention test through the sender.
- **STANDARD [191]–[192]** — Append: "`ShareKind::Bucket` loses every `Objects` field in `requested`; carry `Objects` into resolved shares before provider capability checks and their generated annotations."
- **STANDARD [194]** — Append: "A `kv()` request derives a separate instance but `instance(kv, ...)` cannot name it; generated untyped execution prints `stream`. Add `Part::Kv` and resolve its category; retain process-reference and stable endpoint gaps."
- **STANDARD [113]** — Add the reproduced Dylint diagnostic.

None of these rows is closed by this read-only review.

Contradicted specifications: `docs/SHAPE.md:149–151,215,221–227`; `docs/DESIGN.md:1391,1695–1699,1715,1762,1764`; `docs/BRIEF.md:304`. `docs/SHAPE.md:112` is an explicitly unbuilt cluster join rather than a claim of runtime readiness.

## Artifacts

- [Complete report](../report.md)
- [Independent regression tests](../regression-tests.rs)
- [Break ledger](../breaks.tsv)
- [Exact BASE check ledger](../base-checks.tsv)

**Unverified:** full workspace gate and original 198-mutation ledger; real hosted bucket provisioning; TypeScript runtime execution and the generator's unrecognized-callable refusal; live placement and failover. These require their respective gate, original mutation cases, generated builder tests, and isolated provisioning trials rather than another declaration-only test.

