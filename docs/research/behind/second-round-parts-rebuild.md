BASE: `cfe6a82690fdf8c8b37cddc2ede99cd905f9861d` — TARGET: `cc3ce7b098bb43d0ea5fc8e2a8427f2832d352ea`.

**Verdict: `fix`.** The shared generated-secret vocabulary, secret-bearing types, member split, partial-record refusal, and alternate-registry pins stand. The record format change breaks upgrades, and the tests do not establish the complete refusal or durability contracts. No architectural overturn is warranted.

## 1. Findings ranked by harm

### F1 — `fault` / `self-contradiction`

`crates/types/src/identity.rs:100–110`, `crates/store/src/record.rs:34–36`, decisions [286], [455].

The rebuild renames the persisted `kek` key to `key-encryption-key`, making records written by the preceding engine unreadable. The same commit changes the golden instead of testing whether the decoder still reads its previous form.

I extracted `cc3ce7b^:tests/fixtures/store-unstarted.json` and compared its decoded value with the current golden. It failed at `instances.seaweedfs.secrets.?` with `unknown variant kek`.

Change the variant to:

```rust
/// SeaweedFS's key-encryption key.
#[serde(alias = "kek")]
KeyEncryptionKey,
```

Keep one canonical write spelling. Preserve the previous fixture and test that:

- It reads as the current record and serializes using the canonical spelling.
- A record containing both spellings is refused.

Both tests passed with the temporary alias. `serde_with` 3.25.0, `src/de/duplicates.rs:121–150`, checks duplicates **after deserializing the keys**, so the alias cannot introduce two independent entries.

Keeping `kek` as the canonical wire spelling is another viable alternative, but contradicts the drafted vocabulary. Neither regenerating the key nor rewriting its value is necessary.

This is an upgrade regression, not evidence of existing user data loss. SeaweedFS 4.55's [key initialization](https://github.com/seaweedfs/seaweedfs/blob/4.55/weed/s3api/s3_sse_s3.go#L486-L492) establishes why the actual key must be retained.

### F2 — `fault` / `omitted-caveat`

`crates/store/src/file.rs:42–57`, STANDARD [188].

Synchronizing the staged file and then `store/` covers replacement within an existing directory. It does not cover the first creation of `store/`, whose directory entry belongs to the engine folder.

The Linux [fsync(2) contract](https://man7.org/linux/man-pages/man2/fsync.2.html) distinguishes file synchronization from persistence of its containing directory entry. `tempfile` 3.27.0, `src/file/mod.rs:734–741`, leaves both synchronizations to the caller.

Retain the existing calls and synchronize the engine folder after creating the store directory. For example, move an owned `folder` into the blocking closure and add:

```rust
fs_err::File::open(&folder)?.sync_all()?;
```

If `create_dir_all` can also create the engine folder, its initialization must synchronize the corresponding parent.

On this Mac, the pinned Rust standard library uses `F_FULLFSYNC` at `sys/fs/unix.rs:1268–1278`. I independently opened a temporary directory; both `fsync` and `F_FULLFSYNC` succeeded. This establishes support for the operations, not power-loss durability.

STANDARD [188]'s assertion that no test can hold the synchronization order is too strong. A syscall trace can verify the ordering and detect removal of a synchronization call. A crash-consistency experiment establishes a separate property that ordinary read-back tests cannot.

### F3 — `fault` / `tame-landing`

`tests/src/store.rs:309–345`, `:461ff`, amended decision [456].

The implementation refuses before drawing, but the existing suite does not establish the promise that nothing is drawn.

The earlier audit at `1bea4d8`, `docs/research/behind/mutation-store.md:127–135`, documented this gap. I independently reproduced it against BASE. Consuming one random word before checking refusals left every existing store test green.

This additional test passed on the original behavior and failed under the break:

```rust
#[test]
fn refused_draw_does_not_consume_randomness() -> Result<(), Refusal> {
    use rand::RngExt as _;
    let mut actual = StdRng::seed_from_u64(456);
    let mut control = StdRng::seed_from_u64(456);
    let wanted = [
        Part {
            instance: Name::try_new("new")?,
            volume: "new-volume",
            secrets: PASSWORD,
        },
        Part {
            instance: Name::try_new("lost")?,
            volume: "lost-volume",
            secrets: PASSWORD,
        },
    ];

    let result = drawn(
        &Record::default(),
        &wanted,
        &BTreeSet::from(["lost-volume".to_owned()]),
        &mut actual,
    );

    assert_matches!(result, Err(_));
    assert_eq!(actual.random::<u64>(), control.random::<u64>());
    Ok(())
}
```

Retain the earlier report's separate kept-values test as well.

`rand` 0.10.4, `src/distr/other.rs:168ff`, supplies the actual alphanumeric sampling. `NEVec::try_from_vec` in nonempty-collections 1.4.0, `src/vector.rs:531`, correctly selects the refusal before the generating branch.

No production repair is needed for this finding. The test establishes generator consumption, not entropy quality.

### F4 — `fault` / `tame-landing`

`tests/src/members.rs:345–350`, `tests/src/store.rs:203–208`, `docs/research/behind/decisions-to-write.md:30`.

The redaction assertions compare substrings and require incidental Debug labels. They do not establish redaction of arbitrary byte representations in uploaded files. The store example also omits the SeaweedFS record.

Replace these assertions with a relation: construct otherwise identical forms or records with different synthetic secret values across every generated slot and share credential, and require their Debug output to be identical. Do not constrain incidental formatting.

The production shapes stand. `secrecy` 0.10.3, `src/lib.rs:141–145`, supplies redaction for both `SecretString` and `SecretSlice`. Its serialization implementation at `:315–325` excludes `SecretString`, making the private `Exposed` serializer purposeful at the intentional record-write boundary.

The later S5 slice converts `Server.env` into ordinary Docker create-body strings at `crates/planner/src/docker.rs:206–218`. The S3/S4 guarantee is therefore not an end-to-end guarantee about subsequent planner or driver diagnostics.

The proposed relational test was not run.

### F5 — `fault` / `self-contradiction`

`crates/store/src/file.rs:20–22`, `crates/store/src/record.rs:103–105`, amended decision [456].

`drawn` now refuses a partially present instance missing a required generated slot. `StoreError::Lost` still claims that no record exists and that a password is written in the volume.

The existing test at `tests/src/store.rs:309–316` expressly describes a held SeaweedFS instance whose key-encryption key is missing.

Replace the diagnostic with:

```rust
writeln!(
    formatter,
    "the store lacks a required secret of `{instance}`, whose volume `{volume}` may depend on it"
)
```

Keep the typed `Lost` shape. Test its displayed message for the partial-record case. The live case at `live-tests/tests/store_keeps_a_record.rs:141ff` presently checks the typed payload alone.

### F6 — `decision` / `wrong-fact`

Decision [524].

The registry selection stands, but Docker Hub's official [pull usage terms](https://docs.docker.com/docker-hub/usage/pulls/) specify 100 unauthenticated pulls per IPv4 address or IPv6 `/64` per **six hours**, not one hour. Authenticated Personal accounts have 200 pulls in that interval.

Replace the reason with:

> A consumer's machine pulls anonymously. Docker Hub limits anonymous pulls to 100 per IPv4 address or IPv6 /64 per six hours. Public GHCR and Quay.io pulls are available anonymously; no comparable published pull-count window was established. A digest is accepted only where the project's two registries agree.

Retain the registry preference and the pending pin-bump tool. The justification for preferring alternate registries is stronger than the original estimate.

## 2. What stands

- **Decision [265].** SeaweedFS 4.55's [entrypoint](https://github.com/seaweedfs/seaweedfs/blob/4.55/docker/entrypoint.sh#L116-L122) supplies all three omitted flags. Repeating those defaults buys nothing for this pinned digest. The separate lifecycle pass remains necessary.
- **Decision [494].** [PgBouncer 1.26.1](https://github.com/pgbouncer/pgbouncer/blob/pgbouncer_1_26_1/doc/config.md#L1643) confirms doubled quotation marks. Its documentation at `1673–1681` also establishes why a stored SCRAM secret cannot independently authenticate the outgoing connection in the general case. The fallback needs no per-database configuration file.
- The data-driven `FORMS` table and `Generated` remove duplicated public secret-name structures. The required-key list and the renderer's reads still have a join, constrained by the omission and store-to-machine tests.
- An absent form and a form missing required secrets presently return the same `None` (`crates/catalog/src/lib.rs:161–171`). S6 should resolve the form before drawing. If its next consumer must repeatedly identify the category/member pair, a form handle grouping required inputs and rendering is stronger than separate lookup calls.
- No consumer declaration word was added. A second generated-secret vocabulary is unnecessary.
- The alternate registry indexes are identical. A registry cache or additional per-machine configuration is a poorer default when the same published digest is already available directly.

### 2.1 Ten-company coverage

Marketplace and shop trace PostgreSQL, cache and object-storage credentials through the record to the member. Tenant SaaS and ledger require the same record alongside their restored data. AI, device fleet, media, analytics and mobile converge on the object-store case where F1 and F2 matter. All ten, including the developer platform, depend on image availability during cold starts.

The media pipeline is the strongest counterexample: an existing retained object-store volume and the preceding record cannot start under the rebuilt decoder, even without changing app code.

The ledger is the strongest durability counterexample: copying a volume without its corresponding record does not constitute a complete restore.

Queue-model §05's existing cross-app disk, WAL and restore-point coupling is not removed by credential naming. Cluster, hosted and cross-region store forms remain separate phase obligations.

## 3. Trials and checks

All 35 paths changed by TARGET were verified byte-for-byte against BASE after restoring the trials.

The checks ran in the BASE archive rather than through `check.sh`, which exports the repository's moving HEAD.

| Check | Exit | Result | Wall time |
|---|---:|---|---:|
| Nextest, all three specified packages | 0 | 2,233 passed, 0 skipped, including metrics | 25.40 s |
| Legacy record on BASE | 100 | Unknown variant `kek` | 5.05 s |
| Legacy alias, duplicate spelling, RNG control | 0 | Three passed | 8.69 s |
| RNG-consumption break | 100 | 56 existing tests passed; new test failed | 12.09 s |
| `cargo fmt --all --check` | 0 | Clean | 1.48 s |
| Clippy, three packages, all targets | 0 | Finished dev profile | 26.76 s |
| Dylint, three packages, all targets | 1 | Three `single_reader` diagnostics | 12.16 s |
| Rustdoc, three packages | 0 | Generated documentation | 9.99 s |
| `cargo xtask check` | 0 | Generated-file check passed | 24.73 s |
| `cargo deny check -A unused-wrapper -A license-not-encountered` | 0 | Advisories, bans, licenses and sources passed | 2.41 s |

The Dylint command was:

```sh
cargo dylint --all \
  -p zirbana-catalog \
  -p zirbana-store \
  -p zirbana-tests \
  --fail-on-no-libraries -- --all-targets
```

It reports:

- `crates/store/src/file.rs:32`: `files`
- `crates/catalog/src/lib.rs:82`: `image`
- `crates/catalog/src/lib.rs:111`: `MAX_IDENTIFIER_LENGTH`

`image` also has a reader in planner `docker.rs:204`; `MAX_IDENTIFIER_LENGTH` has readers in resolver `parts.rs:200–201`; `files` has external suite and live-test readers.

The scoped test-target diagnostic is not evidence to inline those public items. STANDARD [113] and [153] already distinguish these checks from the workspace gate. **I do not claim a passing Dylint or project gate.**

### 3.1 Registry trials

`regctl image digest` returned exit 0 for each of eight references.

| Member | Alternate registry | Matching SHA-256 digest prefix |
|---|---|---|
| Valkey 9.2.0 | GHCR | `1c2b25b09f354c66` |
| SeaweedFS 4.55 | GHCR | `7ca46aeae2f223b37` |
| RustFS 1.0.6 | GHCR | `ee717072290bec9b` |
| curl 8.23.0 | Quay | `3fb7e13e5d179a84` |

The complete digests match the pinned values. No images were pulled or removed, and no guest was started.

## 4. Decision amendments

Amend the new generated-secret decision in `decisions-to-write.md` §08:

> The serializer writes the canonical generated-secret words. The decoder accepts `kek` as the earlier spelling of `key-encryption-key`; both spellings together are refused. A valid earlier record retains its exact key value.

Keep [286] and [455]. Amend [456] with the drafted partial-record wording, correcting the refusal diagnostic. Amend [524]'s reason as given in F6. The [265] and [494] amendments stand.

Replace STANDARD [188] with:

> The staged record is synchronized before rename and its containing directory after. First creation of the store directory must also synchronize the engine folder; syscall ordering can be tested, while crash durability has not been established. A pin-bump tool must compare both registries under [524]. `postgres.pin` stays on Docker Hub until the S1 image is integrated, and RustFS has no container form until phase [10].

Follow-up: S4 durability and tests, S1 image integration, phase [08] pin bump, phase [10] RustFS. No open row is closed by this audit alone.

## 5. Changes and remaining proof

No repository files, public shapes, generated artifacts, TypeScript, or Python were changed.

The alias, additional tests and mutation were tried in the private copy only. All trial changes were restored. The build directory was moved to Trash after permanent removal was rejected by command review; it is no longer in the private copy.

The reported eighteen catalog, fifty-one store and four live breaks of `cc3ce7b` were not supplied as a reproducible ledger. The independently confirmed surviving mutation establishes that those counts are not exhaustive proof.

**Unverified:**

- Exact original break set and Docker live cases.
- Physical durable-write behavior. Run the store write in an isolated Linux environment, trace `fsync`, `rename`, `renameat` and `renameat2`, then perform a crash/recovery trial.
- Live record cases:

  ```sh
  cargo nextest run -p zirbana-live-tests \
    --ignore-default-filter \
    -E 'binary_id(zirbana-live-tests::store_keeps_a_record)'
  ```

- Workspace Dylint:

  ```sh
  cargo dylint --all --workspace \
    --fail-on-no-libraries -- --all-features
  ```

[Full report](../report.md) · [Breaks ledger](../breaks.tsv)

