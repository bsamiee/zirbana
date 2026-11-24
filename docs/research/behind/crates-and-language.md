# Crates and language audit

Every `.rs` file of `crates/*/src`, `xtask/src`, and the manifests and tool configs were read at `HEAD` (`b9c39e9`) from an export, never from the checkout other agents edit. Test files (`tests/src`, `crates/*/tests`, `xtask/tests`) were read by a second agent under the same brief; its findings are in `scratchpad/agents/behind-crates/tests-audit.md` and are ranked here by reference. The logging question was researched by a third agent; its sources are in `scratchpad/agents/behind-crates/logging-research.md`. Toolchain is `nightly-2026-11-23` (1.102.0-nightly). Crate members cite `<crate>-<version>/<path>:<line>` under `~/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/`. Versions were read from the crates.io API on 2026-11-24. Nothing in `docs/research/crates.md` or `versions.md` is repeated: a site those files already name is cited as `crates.md <section> row <n>` and stays open where the code still holds it.

Trials ran in private exports under `scratchpad/agents/behind-crates/` (`trial/`, `probe/`, `tests-audit-build/`), each with its own `CARGO_TARGET_DIR`. A finding marked **Built** compiled and passed `cargo clippy` with the workspace lints there; **Ran** adds the tests named; **Read** is from source alone.

## 0. Counts

| [KIND]                         | [DOCUMENT] | [CODEGEN] | [PLANNER] | [DRIVERS] | [TYPES] | [RESOLVER] | [BINARY] | [XTASK] | [WORKER] | [TESTS] | [ALL] |
| :----------------------------- | :--------: | :-------: | :-------: | :-------: | :-----: | :--------: | :------: | :-----: | :------: | :-----: | :---: |
| 1 Language feature             |     3      |     0     |     2     |     0     |    0    |     0      |    0     |    2    |    0     |    5    |  12   |
| 2 Std member                   |     0      |     0     |     0     |     2     |    0    |     0      |    0     |    0    |    0     |    3    |   5   |
| 3 Member of a crate in use     |     1      |     1     |     1     |     3     |    0    |     0      |    0     |    0    |    0     |    6    |  12   |
| 4 Crate the workspace lacks    |     0      |     0     |     1     |     1     |    1    |     0      |    0     |    0    |    0     |    0    |   3   |
| 5 Logging (owner)              |     -      |     -     |     -     |     1     |    -    |     -      |    1     |    -    |    -     |    -    |   1   |
| 6 Pin behind                   |     -      |     -     |     -     |     -     |    -    |     -      |    -     |    -    |    -     |    -    |   2   |
| 7 Type or function             |     3      |     1     |     1     |     3     |    0    |     1      |    0     |    0    |    0     |   15    |  24   |

Counts take each finding once, at the crate whose rebuilder lands it. Kind 5 is one finding for the owner across the binary and `drivers`.

## 1. Ranked by what a rebuild removes

| [RANK] | [ID] | [FINDING]                                                                                                      | [REMOVES]                                       | [STATE]                           |
| :----: | :--- | :------------------------------------------------------------------------------------------------------------- | :---------------------------------------------- | :-------------------------------- |
|   1    | D1   | Account slots decode by serde's derive, as `Base` already does                                                 | ~100 lines, 5 enums, 1 fn, 5 impls              | Built, Ran: 856 pass, 9 path deltas |
|   2    | D2   | `default_field_values` on `Environment`, `Document`, `App`, `Process`, `Account`, `Container`, `Daemon`         | ~45 lines of test literals                      | Built for `Environment`, schema unchanged |
|   3    | C1   | `derive_more::TryUnwrap` on `Shape`, `Role`, `ParameterKind` in place of one-variant projections                | ~30 lines at 11 sites                           | Built for 2 sites, Ran 152 cases  |
|   4    | V10  | Seven error types in `drivers`, three of which only forward                                                     | ~30 lines, 3 types                              | Read                              |
|   5    | D3   | Seven hand group-by folds become one std function                                                              | ~18 net lines                                   | Read                              |
|   6    | T-02 | `tests/src/probe.rs` restates `docker.rs`'s `Failure` and `resolved_of`                                         | ~17 lines                                       | Read (tests audit)                |
|   7    | R1   | `resolver::Keep` restates `zirbana_types::Keep` with two fields narrowed                                        | ~16 lines, 1 type, 1 closure                    | Read                              |
|   8    | T-03 | `crates/codegen/tests/builders.rs` `Unran` is `Box<dyn Error>`                                                  | ~16 lines, 1 type                               | Built (tests audit)               |
|   9    | T-04 | `tests/src/local.rs` `broken` and four sorts                                                                    | ~12 lines                                       | Read (tests audit)                |
|   10   | D5   | Four copies of "decode one JSON record by path, refuse trailing input"                                          | ~10 lines                                       | Read                              |
|   11   | T-05 | `tests/src/docker.rs` writes one `HealthConfig` three times                                                     | ~10 lines                                       | Read (tests audit)                |
|   12   | T-07 | `tests/src/environments.rs` `Failure` is `Box<dyn Error>`                                                       | 8 lines, 1 type                                 | Built (tests audit)               |
|   13   | T-08 | `crates/worker/tests/memory.rs` proptest loop and two configs                                                   | ~8 lines                                        | Read (tests audit)                |
|   14   | T-06 | `crates/codegen/tests/builders.rs` closures and 63 inline builder objects                                       | ~8 lines                                        | Read (tests audit)                |
|   15   | V1   | Colima's start lock polls `try_lock` each second where `fs_err::File::lock` blocks                              | 7 lines, a 1 s wake                              | Read                              |
|   16   | V6   | `drivers::supervisor::Step` restates four variants of `planner::supervisor::Change`                             | ~8 lines, 1 type                                | Read                              |
|   17   | P1   | Hand single-quoting of `sg -c`'s line, where `shlex` is in the lockfile                                         | ~5 net lines, hand escaping                     | Read                              |
|   18   | T-09 | Five decoders of a `local` document in five test files                                                          | ~6 lines                                        | Read (tests audit)                |
|   19   | V2   | `removal.rs` restates `docker.rs`'s `gone`                                                                      | 4 lines                                         | Read                              |
|   20   | P5   | Four `collect::<Vec<_>>().join(..)` in the unit writer                                                          | 4 buffers                                       | Probe compiled                    |

## 2. `crates/document`

### D1. Account slots decode by serde's derive (kind 7, then kind 3)

- Site: `crates/document/src/account.rs:126-162` (five `*Tag` enums), `:165-171` (`tag`), `:173-228` (five `Tagged` impls), and the `ExternallyTagged` rows at `account.rs:24`, `:27`, `:34`, `:37` and `environment.rs:53`, `:94`.
- What stands: each slot reads its key into a private tag enum, then calls `next_value_seed(Object(PhantomData))` per variant. That is serde's externally tagged enum, with `Object` on each variant's field.
- Precedent in the tree: `crates/catalog/src/bases.rs:11-27` derives `Deserialize` for `Base` with `#[serde_as(deserialize_as = "Object<..>")]` on each variant field.
- Replacement, for each of `Capacity`, `Repository`, `Zone`, `Secrets`, `Bucket`, with the five tag enums, `tag`, the five `Tagged` impls, and the six `ExternallyTagged` attributes deleted:

```rust
#[serde_as]
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
pub enum Capacity {
    /// A machine reached over SSH.
    #[serde(rename = "ssh")]
    #[schemars(extend("x-zirbana" = { "builder": { "name": "ssh", "module": "zirbana", "positional": [] } }))]
    Ssh(#[serde_as(deserialize_as = "Object<Ssh>")] Ssh),
    /// A server Hetzner rents.
    #[serde(rename = "hetzner.server")]
    #[schemars(extend("x-zirbana" = { "builder": { "name": "server", "module": "zirbana/hetzner", "positional": [] } }))]
    Hetzner(#[serde_as(deserialize_as = "Object<hetzner::Server>")] hetzner::Server),
}
```

```rust
pub struct Account {
    pub repository: Option<Repository>,
    #[serde(default)]
    pub zones: Vec<Zone>,
    #[serde_as(deserialize_as = "Option<Word<Network>>")]
    pub network: Option<Network>,
    pub secrets: Option<Secrets>,
    pub store: Option<Bucket>,
}
```

- Removes about 100 lines, 5 enums, 1 function, 5 trait impls, and the `PhantomData`, `MapAccess`, `IntoDeserializer`, `ExternallyTagged`, and `Tagged` imports of `account.rs`.
- Trial in `trial/`: `cargo clippy -p zirbana-document` was clean, and `cargo xtask write` changed only the enum-level `description` lines the trial script dropped, so the schema is otherwise identical. `cargo test -p zirbana-tests -- vendors environments document apps` gave 856 passed and 9 failed.
- The 9 failures are each the "builder's text as a bare word" case (`"capacity": "hetzner.server"`): the derived enum refuses it one segment deeper, at `…capacity.hetzner.server` with `invalid type: unit variant, expected newtype variant`, where the hand form refuses at `…capacity`. The rows are `tests/src/vendors.rs:254`, `:277`, `:303`, `:324` (two slots, two vendors), `:346`, and `tests/src/environments.rs:573`.
- `Network`, `Form`, and `Member` already derive, and stay.

### D2. Field defaults on document records (kind 1)

`default_field_values` is on in `crates/document/src/lib.rs:2`. Each optional field of `Environment` (`environment.rs:25-82`), `Document` (`document.rs:43-64`), `App`, `Process`, `Account`, and the non-generic fields of `Container` and `Daemon` (`local.rs:62-136`) takes `= None`, `= Vec::new()`, or `= BTreeMap::new()`. Test literals then state only the fields they decide (`Environment { id, .. }`).

- The tests agent built this for `Environment`, and `cargo xtask check` exited 0, so neither `zirbana.schema.json` nor the builders changed.
- It removes about 45 lines of test literals. `crates.md` 11.1 rows 13 and 14 name `Keep` and `local.rs`, and the other records are new. Details are in `tests-audit.md` under `tests/src/environments.rs` item 1.

### D3. One group-by in place of seven folds (kind 7, std)

Seven sites fold pairs into a `BTreeMap` of collections: `document/src/app.rs:300-303`, `:308-311`, `:339-342`, `document/src/environment.rs:307-310`, `:408-411`, `resolver/src/lib.rs:187-190`, and `planner/src/supervisor.rs:361-364`. `itertools` 0.15.0 cannot serve them, because every grouping member returns a `HashMap` (`itertools-0.15.0/src/grouping_map.rs:115-613`, `src/lib.rs:4042`, `:4107`) and rule 11 of `STANDARD.md` section 02 needs key order. One function in `crates/types/src/lib.rs`, a crate all three callers name:

```rust
/// Each key with every value paired with it, keys in order.
#[must_use]
pub fn grouped<K, V, C>(pairs: impl IntoIterator<Item = (K, V)>) -> BTreeMap<K, C>
where
    K: Ord,
    V: IntoIterator,
    C: Default + Extend<V::Item>,
{
    pairs.into_iter().fold(BTreeMap::new(), |mut groups, (key, values)| {
        groups.entry(key).or_default().extend(values);
        groups
    })
}
```

The callers then read:
- `app.rs:300`: `grouped::<_, _, BTreeSet<_>>(yielded.map(|(name, key)| (name, [key])))`
- `environment.rs:307`: `grouped::<_, _, BTreeSet<_>>(daemons.iter().map(|daemon| (&daemon.id, &daemon.after)))`
- `supervisor.rs:361`: `grouped::<String, _, BTreeSet<PathBuf>>(listed.chain(carrying))`, since the `Option<PathBuf>` is already `IntoIterator`

This removes 28 lines and adds 10. Dylint's duplicate-bodies lint reads none of these as duplicates, since each fold differs by its collection.

### D4. Doc of decode: covered rows still open

- `document.rs:73-77` joins `DocumentError::Rules` with `split_first` and a loop. `crates.md` 02 row 04 names `NonEmptyIterator::intersperse`, and the site moved here from `refusal.rs`.
- `document.rs:90` holds an `.and_then(|decoded| json.end().map(|()| decoded))`. `crates.md` 11.1 row 02 covers it, and D5 removes it.
- `local.rs:186`: `.collect::<Result<_, _>>()?` becomes `.try_collect()?` (`crates.md` 11.1 row 05 form), which needs `iterator_try_collect` added to `lib.rs:2`.

### D5. One decoder of a JSON record (kind 7)

Four bodies decode one record through `serde_path_to_error` and refuse trailing input: `document/src/document.rs:87-91`, `planner/src/colima.rs:89-93`, `xtask/src/lib.rs:109-112`, and `drivers/src/docker/deadline.rs:27-32`. The deadline copy also accepts a list in place of the record, which `Object` refuses. All four crates name `zirbana-document`. In `document.rs`, with `try_blocks` added to `lib.rs:2`:

```rust
/// Decodes one JSON object of `T`, a list in its place and input after it refused, each failure at its field.
///
/// # Errors
/// The path of the first field refused, or the root for a missing key and for input after the object.
pub fn read<T>(bytes: &[u8]) -> Result<T, Error<serde_json::Error>>
where T: for<'de> Deserialize<'de> {
    let (mut json, mut track) = (Deserializer::from_slice(bytes), Track::new());
    let read = try {
        let value = Object::<T>(PhantomData).deserialize(serde_path_to_error::Deserializer::new(&mut json, &mut track))?;
        json.end()?;
        value
    };
    read.map_err(|source| Error::new(track.path(), source))
}
```

The callers become:
- `decoded`: `let document = read::<Document>(text)?;`
- `colima::guest`: `let Reported { cpu, memory: reported } = zirbana_document::read(status)?;`
- `xtask`: `zirbana_document::read::<Manifest>(stated.as_bytes()).map_err(|source| XtaskError::Manifest { path: PathBuf::from(manifest), source })?`
- `deadline.rs`: `zirbana_document::read::<Record>(&bytes).map_err(|source| failed(io::Error::new(io::ErrorKind::InvalidData, source)))`

This removes about 10 lines and the `Track` import in three crates.

## 3. `crates/codegen`

### C1. `TryUnwrap` in place of one-variant projections (kind 3, `derive_more` 2.1.1)

`derive_more-impl-2.1.1/src/try_unwrap.rs:34-110` generates `try_unwrap_<variant>_ref(&self) -> Result<&T, TryUnwrapError<&Self>>` under `#[try_unwrap(ref)]`, and `#[try_unwrap(ignore)]` skips a variant with named fields, which the derive refuses (`:139`). The feature is `try_unwrap` (`derive_more-2.1.1/Cargo.toml:126`). Add `derive_more = { workspace = true, features = ["try_unwrap"] }` to `crates/codegen/Cargo.toml`, then:

```rust
#[derive(Debug, Clone, derive_more::TryUnwrap)]
#[try_unwrap(ref)]
pub(crate) enum Shape<'description> {
    Null,
    String,
    Integer,
    Word(&'description str),
    #[try_unwrap(ignore)]
    List { item: Box<Node<'description>>, non_empty: bool },
    Map(Box<Node<'description>>),
    Record(Fields<'description>),
    Union(Vec<Node<'description>>),
    Named(&'description str),
}
```

`Role` takes the same derive with `#[try_unwrap(ignore)]` on `Builder { .. }`, and `ParameterKind` takes it whole. The sites, each a match listing every other variant into `None`:

| [SITE]                                  | [BECOMES]                                                                                                                                                                          |
| :-------------------------------------- | :--------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `description.rs:359-364` `valued`       | `node.role.as_ref()?.try_unwrap_key_ref().ok().and_then(\|by\| read.keys.get(*by))` — Built                                                                                         |
| `description.rs:504-509` `values`       | `record.get(by).and_then(\|field\| field.node.shape.try_unwrap_map_ref().ok()).map(\|item\| &**item)` — Built                                                                        |
| `description.rs:339-342` `stand`        | `member.try_unwrap_named_ref().ok().and_then(\|name\| read.attached.get_key_value(*name).map(\|(row, _)\| Stand::Row(row)).or_else(\|\| read.identities.get(*name).map(Stand::Thing)))` |
| `description.rs:401-405` `naming`       | `placing(made).iter().find_map(\|(field, placed, place)\| place.try_unwrap_name_ref().ok().map(\|word\| (*field, placed, *word)))`                                                 |
| `description.rs:594-598` kinds          | `.filter_map(\|(name, node)\| node.role.as_ref()?.try_unwrap_kind_ref().ok().map(\|word\| (*name, *word)))`                                                                        |
| `description.rs:604-607` variants       | `let variants = node.shape.try_unwrap_union_ref().map_or(&[][..], Vec::as_slice);`                                                                                                 |
| `description.rs:627-630` makers         | `place.try_unwrap_name_ref().ok().map(\|word\| (*word, (*shape, *field, tagged)))`                                                                                                 |
| `python/builders.rs:123-126` alias      | `node.shape.try_unwrap_record_ref().is_err().then(\|\| ..)`                                                                                                                        |
| `python/builders.rs:192-193` `variant`  | `member.shape.try_unwrap_record_ref().map_or_else(\|_\| name.to_owned(), \|fields\| format!(..))`                                                                                  |
| `python/builders.rs:234-237` `spoken`   | `member.shape.try_unwrap_word_ref().ok().copied()`                                                                                                                                 |
| `python/builders.rs:274-277` members    | `read.shapes.get(shape).map_or(&[][..], \|(_, node)\| node.shape.try_unwrap_union_ref().map_or(&[][..], Vec::as_slice))`                                                           |

- This removes about 30 lines. A new variant still fails no projection, since each site wants one variant and every other case is absence.
- Trial in `trial/`: the derive on `Shape` and `Role` plus the first two rows passed `cargo clippy -p zirbana-codegen --all-targets` with the workspace lints, and the unused generated `pub fn`s raised no `dead_code` or `unreachable_pub`.
- `cargo test -p zirbana-codegen` passed all 152 Python cases. The 13 TypeScript cases failed in the export because `crates/codegen/tests/builders.rs:58` runs `../../../node_modules/.bin/tsc`, and the export has no `node_modules`.

### C2. Covered rows still open

`crates.md` 02 rows 01 and 02 (`genco`'s `js::Config::with_module_path` and `Tokens::format_file`) still apply, at `typescript/builders.rs:39`, `:122-127`, and `:130`. `python/builders.rs:16-55` lists Python's keywords by hand, and `genco` 0.20.1 holds no such list (`rg -i keyword genco-0.20.1/src` finds none), so the list stays.

## 4. `crates/planner`

### P1. `sg -c`'s line through `shlex` (kind 4, a crate already in the lockfile)

- Site: `access.rs:92-98` quotes each word in single quotes and writes `'\''` for a quote.
- `shlex` 2.0.1 (2026-05-17, newest, `MIT OR Apache-2.0`) is in `Cargo.lock` through `cc` (`cargo tree -i shlex`), so a normal dependency adds no lockfile row and no second version.
- `shlex::bytes::try_join` (`shlex-2.0.1/src/bytes.rs:451`, `Quoter::join` at `:191`) quotes each word by POSIX rules and refuses a NUL byte.

```rust
Some(_) => {
    let words = invocation.into_iter().collect::<Vec<_>>();
    let line = shlex::bytes::try_join(iter::once(b"exec".as_slice()).chain(words.iter().map(|word| word.as_ref().as_bytes())))?;
    Ok([OsString::from("sg"), OsString::from(GROUP), OsString::from("-c"), OsString::from_vec(line)])
}
```

- `Unregrouped` gains `#[error("an argument holds a NUL byte, which no shell word holds")] Nul(#[from] shlex::QuoteError)`.
- This removes the fold, the `slice` import, and the hand escape. A word like `apply` is then written bare.
- `tests/src/access.rs:78` compares the exact single-quoted text that decision 204 states, so that row changes. The round trip through `/bin/sh` at `:101` is the oracle and stays.

### P2. Smaller sites

- `colima.rs:117`: `split_ascii_whitespace().collect::<Vec<_>>()[..]` allocates where `iter_next_chunk`, already on at `lib.rs:2` and used at `access.rs:59`, reads three words. Write `match row.split_ascii_whitespace().next_chunk().ok()? { [named, url, sha256] if named == arch => Some((url, sha256)), [_, _, _] => None }`. A pin row with a fourth word then passes, since the pin files hold three words.
- `docker.rs:104`: `as_secs().saturating_mul(1_000_000_000).saturating_add(..subsec_nanos())` is `i64::try_from(within.as_ref().as_nanos()).unwrap_or(i64::MAX)` (`jiff-1.0.2/src/signed_duration.rs:990` returns `i128`).
- P5, `supervisor.rs:273`, `:297`, `:298`, `:300`: `.collect::<Vec<_>>().join(sep)` becomes `.intersperse(sep.to_owned()).collect::<String>()` under `iter_intersperse` (issue 79524, final comment period finished per `crates.md` 11.1 row 15). It compiled in `probe/p.rs`. It removes four `Vec` buffers, and `itertools::Itertools::join` is the stable form (section 9).
- `session.rs:36` and `docker.rs:162` keep `hex`: `hybrid-array` 0.4.15, the output type of `sha2` 0.11, implements no `LowerHex` (`rg LowerHex hybrid-array-0.4.15/src` finds none), and `digest` 0.11.3 has no hex member.

## 5. `crates/drivers`

### V1. Colima's start lock blocks in place of polling (kind 2, `fs-err` member)

`docker/colima.rs:52-58` loops `try_lock` with a 1 s sleep. `fs_err::File::lock` (`fs-err-3.3.2/src/file.rs:185`, over std's `File::lock`, stable since 1.89) blocks until the lock is free, and its error names the path:

```rust
pub async fn locked(folder: &Path) -> io::Result<fs_err::File> {
    fs_err::tokio::create_dir_all(folder.join("colima")).await?;
    let file = fs_err::tokio::OpenOptions::new().write(true).create(true).truncate(false).open(folder.join("colima/start.lock")).await?.into_std().await;
    tokio::task::spawn_blocking(move || file.lock().map(|()| file)).await?
}
```

This removes 7 lines and the `TryLockError` and `tokio::time` imports. The waiter now wakes when the lock is released, where it woke up to a second later.

### V2. `removal.rs` restates `gone` (kind 7)

`docker/removal.rs:21-24` copies `docker.rs:136-141`; replace it with `use super::gone;` and remove 4 lines. `STANDARD.md` open row 159 names this.

### V3. `Result::flatten` (kind 2)

At `docker/deadline.rs:48`, `.and_then(|renamed| renamed)` becomes `.flatten()`. `Result::flatten` has been stable since 1.89, as `probe/p.rs` showed with "the feature `result_flattening` has been stable since 1.89.0".

### V5. `http_body_util::BodyExt::frame` (kind 4, a crate already in the lockfile)

At `fetch.rs:73`, `future::poll_fn(|context| Pin::new(&mut body).poll_frame(context))` is `BodyExt::frame` (`http-body-util-0.1.5/src/lib.rs:41`). `http-body-util` 0.1.5 (2026-08-12, newest, MIT) is in the lockfile through `bollard` (`cargo tree -i http-body-util`), so it adds no row:

```rust
while let Some(frame) = body.frame().await {
```

This removes the `core::future`, `core::pin::Pin`, and `hyper::body::Body as _` imports. The drivers manifest gains `http-body-util.workspace = true`, and the workspace gains one row with `default-features = false`.

### V6. `Step` restates `Change` (kind 7)

`supervisor.rs:203-209` declares `Step { Load, Reload, Write, Remove }`, the variants of `planner::supervisor::Change` (`planner/src/supervisor.rs:67-92`) less `Unchanged`. `:111-118` builds it with an empty `none` tuple to borrow. Two forms remove it:
- Match `change` itself where `step` is read (`:152`, `:167`, `:178`, `:196`), binding `files` in each arm. This removes the type (8 lines) and the `none` tuple.
- Derive `strum::EnumDiscriminants` on the planner's `Change` (`#[strum_discriminants(name(Step), derive(Clone, Copy, PartialEq, Eq))]`). It removes the same lines, at the cost of a crate (section 9).

### V8. Users and groups from the host (kind 3, `sysinfo` member)

`docker/install.rs:57` and `:77` read `/etc/passwd` and `/etc/group`, and `planner/src/access.rs:57-63` and `:83-87` parse them. A group a directory service holds is missed.
- `sysinfo` 0.40.4 under its `user` feature, which on Unix adds no crate (`sysinfo-0.40.4/Cargo.toml:156`, Windows rows only), offers `Users::get_user_by_id` (`src/common/user.rs:319`) and `User::groups` (`:112`). `groups` calls `getgrouplist` (`src/unix/users.rs:96`), which reads the same source as `sg`.
- `sysinfo` reads the user list from `/etc/passwd` itself (`src/unix/users.rs:139`), so the user's name gains nothing; the gain is the group.
- It removes `access::user` (7 lines) and the group parse (5 lines), and moves `sysinfo` from the binary into `drivers` (ledger row 36). This is a choice for the owner.

### V9. Readiness by Docker's events (kind 3, `bollard` member; depth)

`docker/probe.rs:71-76` inspects each second until `healthy`. `Docker::events` with filters `container=<name>` and `event=health_status` (`bollard-0.21.1/src/system.rs:128`, filter type at `bollard-stubs-1.53.1-rc.29.3.1/src/query_parameters.rs:4981`) yields the change when it happens. This removes the sleep loop and the second of latency, and adds the filter map. See Unverified.

### V10. One error enum for `drivers` (kind 7)

The workspace row of `thiserror` states "One error enum per crate" (`Cargo.toml:31`), and `drivers` declares seven: `DriverError` (`docker.rs:37`), `GuestError` (`colima.rs:28`), `AccessError` and `Closed` (`install.rs:24`, `:40`), `Unfetched` (`fetch.rs:28`), `JobError` (`supervisor.rs:26`), and `Unready` (`probe.rs:21`, a reason enum, which stays).
- `GuestError::{Fetch, Docker, Io}`, `AccessError::{Fetch, Io}`, and `Closed::{Regrouped, Io}` only forward another error.
- Folding `GuestError`, `AccessError`, and `Closed` into `DriverError`, with their own variants (`Unpinned`, `Ended`, `Path`, `Unreached`, `Nameless`, `Stopped`), removes about 30 lines and three types.
- `live-tests/tests/colima_starts_under_its_home.rs` and `docker_installs_on_linux.rs` name their variants and change with them.
- `planner` holds four error types (`HeldError`, `ParseStatusError`, `Unregrouped`, `RenewalError`). No caller branches on `RenewalError`'s two transparent variants (`rg 'RenewalError::'` finds none).

## 6. `crates/types`

- T1, `refusal.rs:15-17`: `Duplicate`'s `by` joins through `enumerate` and an index test. `Itertools::format` (`itertools-0.15.0/src/lib.rs:2803`) writes it as `#[error("{subject} is stated more than once, by {}", by.iter().format(", "))]`, which removes 2 lines and the `fmt::from_fn` closure. It needs `itertools` (section 9).
- `identity.rs:39` and `keep.rs:200-202` still write `.then_some(()).ok_or_else(..)`, which `crates.md` 11.4 row 07 covers as `bool::ok_or_else`. `identity.rs:39` is a site that row does not name.
- `keep.rs:182-185` still matches a tuple that parses before it tests the digits, which `crates.md` 11.4 row 02 covers with an `if let` guard.
- D3's `grouped` enters here.

## 7. `crates/resolver`

### R1. `Keep` as a stage of `zirbana_types::Keep` (kind 7)

`resolver/src/lib.rs:33-41` restates `zirbana_types::Keep` (`types/src/keep.rs:28-44`) with `start` and `restart` made required, and the closure `kept` (`:108-114`) copies the other three fields. `STANDARD.md` rule 02 of section 02 and open row 113 name this shape. `Daemon<K, S>` (`document/src/local.rs:92-95`) already shows the form: a generic field with a `serde_as` bound.

```rust
#[serde_as]
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields, bound(deserialize = "S: Default, R: Default, Option<Word<Start>>: serde_with::DeserializeAs<'de, S>, Option<Word<Restart>>: serde_with::DeserializeAs<'de, R>"))]
#[schemars(rename = "Keep", bound = "S: JsonSchema + Default, R: JsonSchema + Default")]
pub struct Keep<S = Option<Start>, R = Option<Restart>> {
    #[serde_as(deserialize_as = "Option<Word<Start>>")]
    pub start: S,
    #[serde_as(deserialize_as = "Option<Word<Restart>>")]
    pub restart: R,
    // attempts, ready, stop unchanged
}
```

With `type_changing_struct_update` already on at `resolver/src/lib.rs:3`, the resolver writes this, and `planner` and the tests name `zirbana_types::Keep<Start, Restart>`:

```rust
Container { keep: Keep { start: stated.keep.start.unwrap_or(start), restart: stated.keep.restart.unwrap_or(restart), ..stated.keep }, ..stated }
```

This removes the `resolver::Keep` type (9 lines) and `kept` (7). See Unverified for the schema check.

## 8. `crates/zirbana`, `xtask`, `crates/worker`

- `xtask/src/lib.rs:75`, `:93`, `:122`: `collect::<Result<..>>()?` becomes `try_collect()?` once `iterator_try_collect` is on. `crates.md` 11.1 row 06 named the old line. `:103` is `crates.md` 11.1 row 03, still open.
- `crates/zirbana/src/commands/session.rs:179-180` and `main.rs:78` write `error: {Report}` to stderr by hand. Section 10 covers them.
- `crates/worker/src/decisions.rs:206-215` restates the "span above zero, days of 24 hours" rule of `types/src/measure.rs:22-30`. The worker names no engine crate by `STANDARD.md` section 06, so the copy stays unless `jiff`'s serde helper states the rule (Unverified).
- `crates/executor` holds 21 lines with no finding. `catalog` and `providers` hold none beyond D1: their records are plain serde derives.

## 9. Crates the workspace lacks

Every row was read against `deny.toml` (bans on a second version and on `time` and `chrono`) and the lockfile.

| [CRATE]                | [NEWEST, DATE]       | [COST]                                                          | [SITES READ, WHAT IT REMOVES]                                                                                                                                                                                                                                                   | [VERDICT]                                           |
| :--------------------- | :------------------- | :-------------------------------------------------------------- | :------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | :-------------------------------------------------- |
| `shlex`                | 2.0.1, 2026-05-17    | 0 rows, in lockfile via `cc`                                    | P1; `drivers/supervisor.rs:222` could print a command a person can paste                                                                                                                                                                                                        | Add                                                 |
| `http-body-util`       | 0.1.5, 2026-08-12    | 0 rows, in lockfile via `bollard`                               | V5                                                                                                                                                                                                                                                                              | Add                                                 |
| `itertools`            | 0.15.0, 2026-06-16   | 2 rows (`itertools`, `either`); `either` is not in the lockfile | `format`: `refusal.rs:15`, `document.rs:73`. `join`: P5, `drivers/supervisor.rs:222`. `all_equal` (`lib.rs:2523`): `app.rs:343`. `duplicates` (`:1577`) needs `Hash` on `Subject` and its parts: `document.rs:99-106`. About 12 lines. Grouping cannot serve D3 (HashMap only) | Owner: `iter_intersperse` covers the joins without it |
| `strum`                | 0.28.0, 2026-02-22   | `strum_macros` reads `syn` 2, already skipped                   | V6 `EnumDiscriminants`; `[Scope::User, Scope::System]` at `drivers/supervisor.rs:59` as `VARIANTS`. About 9 lines                                                                                                                                                                | Not worth a crate: V6 is removable without it        |
| `camino`               | 1.2.6, 2026-09-15    | 0 rows, in lockfile via `cargo_metadata`                        | `.display()` of paths the engine writes into a unit or plist (`planner/supervisor.rs:274`, `:461`, `:462`) prints a non-UTF-8 home lossily; `Utf8PathBuf` for `home` refuses one at the argument. Removes no lines, adds a refusal                                               | Owner: depth, not reduction                          |
| `enum-map`             | 3.1.0, 2026-07-21    | 1 row                                                           | `resolver/src/lib.rs:83-102` tables are rules over subsets, not one value per variant; `planner/supervisor.rs:395-420` paths compute from `home`                                                                                                                                 | Nowhere                                             |
| `validated`            | 1.0.0, 2025-06-30    | 1 row                                                           | `resolver/src/lib.rs:185`, `executor/src/lib.rs:18`, `document.rs:95`, `planner/docker.rs:199`, `xtask/src/lib.rs:123` each turn a collected list into a `Result`; `collect::<Validated<..>>().ok()` is the same length                                                           | Nowhere                                             |
| `bounded-integer`      | 0.6.2, 2026-07-17    | 1 row                                                           | Every integer constraint is nonzero (`NonZero<u16>` ports and cpus, `NonZero<u32>` files)                                                                                                                                                                                      | Nowhere                                             |
| `derive-where`         | 1.7.0, 2026-09-15    | 1 row                                                           | `ExternallyTagged<T>`, `Object<T>`, `Word<T>` (`types/src/tagged.rs`) derive `Debug` alone and no caller needs another trait                                                                                                                                                    | Nowhere                                             |
| `indexmap`             | 2.14.2, 2026-09-05   | 1 row                                                           | Every map is a `BTreeMap` by rule 11                                                                                                                                                                                                                                          | Nowhere                                             |
| `auto_impl`, `dynosaur` | 1.4.0, 0.3.1        | 1 row each                                                      | One trait, `Tagged`, implemented by value; no async trait                                                                                                                                                                                                                      | Nowhere                                             |
| `arc-swap`             | 1.9.5, 2026-11-09    | 1 row                                                           | The session process keeps its state in one task (`session.rs:199`)                                                                                                                                                                                                              | Nowhere                                             |
| `o2o`                  | 0.5.5, 2026-07-04    | macro crate                                                     | `resolver/src/lib.rs:108-114` is better removed by R1                                                                                                                                                                                                                           | Nowhere                                             |
| `ordered-float`        | 5.5.1, 2026-10-25    | 1 row                                                           | No float in the engine                                                                                                                                                                                                                                                         | Nowhere                                             |
| `petgraph`             | 0.8.3, 2025-09-30    | 4 rows (`fixedbitset`, `hashbrown` 0.15, `indexmap`, itself)    | `environment.rs:307-322` finds cycles of `after` by a set closure; `tarjan_scc` would remove about 10 lines                                                                                                                                                                       | Not worth four crates for one site                   |
| `tracing`              | 0.1.44, 2025-12-18   | Section 10                                                      | Section 10                                                                                                                                                                                                                                                                     | Owner                                               |
| `plist`                | 1.10.4, 2026-11-16   | Pulls `time`                                                    | `planner/supervisor.rs:135-159`                                                                                                                                                                                                                                                | Refused by `deny.toml` row `time` (as `crates.md` 10.3 states) |
| `tracing-appender`     | 0.2.5, 2026-04-17    | Non-optional `time`                                             | A daemon log file                                                                                                                                                                                                                                                             | Refused by `deny.toml` row `time`                    |
| `oci-spec`, a reference parser | not read for this report | -                                           | `app.rs:81-88` admits a name and `@sha256:` digest alone, narrower than a reference grammar                                                                                                                                                                                    | Nowhere: the rule is narrower than any parser's input |
| systemd-unit and launchd writers, checksum-verified download, tar guard, process groups | - | - | `crates.md` 10.3 found no unit writer; a download crate brings `reqwest`, which `deny.toml` refuses; `tar`'s `unpack_in` already refuses `..` (`fetch.rs:105`); `process-wrap` (`crates.md` 08.1) has no site, since no command kills a group | Nowhere |

A refusal row repeats no research. It names the `deny.toml` row that refuses the crate.

## 10. Logging: a finding for the owner (kind 5)

The engine logs and traces nothing. A person running `plan` or `apply` who meets a failure or a hang sees one `error:` line built by hand (`main.rs:78`, `session.rs:180`), or nothing while the engine waits.

What each call would need to report:
- **Unbounded waits with no output**
  - `drivers/docker/colima.rs:52-58` waits on another engine's lock with no output.
  - `drivers/supervisor.rs:156-166` retries `launchctl bootout` with no bound (`STANDARD.md` open row 161).
  - `fetch.rs:66` sends an HTTPS request with no timeout on the client.
- **Long work with no progress**
  - `drivers/docker.rs:146` drains a pull's progress stream and discards it.
  - `colima start` (`colima.rs:105`) runs a VM start for minutes.
  - `probe.rs:72-76` waits up to `within`.
- **Silent retries**
  - `removal.rs:37` discards each failed try (`Err(_) if tried < TRIES`) and reports only the tenth.
- **What each subprocess and request needs to name:** the subprocess's argv, which `ran` already formats at `supervisor.rs:222`; its exit and elapsed time; the Docker socket and API version chosen (`docker.rs:82-97`); and each fetched URL with its bytes and hash (`fetch.rs:63-82`).

How named Rust programs do it, from `logging-research.md` section 1:
- **uv** (`astral-sh/uv@e3e7c1eacb98:crates/uv/src/logging.rs:40-70`): `tracing` plus `tracing-subscriber` `EnvFilter`. `-v` raises `uv=debug` and then `trace`, `RUST_LOG` overrides that, `indicatif` draws download bars, and a 30 s read timeout ends a hang.
- **cargo** (`rust-lang/cargo@08aa485f6fb5:src/bin/cargo/main.rs:62-104`): `Shell` status lines for people, and `tracing` under `CARGO_LOG` for developers, with `CARGO_LOG_PROFILE` writing a Chrome trace.
- **Pants** (`pantsbuild/pants@ca810f237586:src/rust/engine/src/session.rs:365-380`): `log` and workunits, logging "Long running tasks" every 30 s.
- **Turso** (`tursodatabase/turso@352c588210b7:cli/app.rs:1463-1498`): `tracing-subscriber` `fmt` over `EnvFilter`, `WARN` by default.
- **Omicron** (`oxidecomputer/omicron@b439b489210c:dev-tools/omdb/src/bin/omdb/main.rs:64-111`): `slog` at `--log-level`, and DTrace for stuck runtimes.

The smallest ledger row that would serve, `cargo deny check bans` passing on a scratch graph of these crates with this `deny.toml` (logging-research.md section 2.4):

| [CONCERN]             | [OWNER]                                                                                                                                    | [STANDING TO PROPOSE]                                                                                                                                                                                                                                       |
| :-------------------- | :----------------------------------------------------------------------------------------------------------------------------------------- | :---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Events, spans, levels | `tracing` 0.1.44 at `std`, `tracing-subscriber` 0.3.23 at `fmt` and `env-filter` to stderr, and `clap-verbosity-flag` 3.0.4 at `tracing` | 7 lockfile rows, no second version, no `time`. `tracing` is already built through `hyper-util`. `tracing-log` adds 1 row and shows `bollard`'s 36 `log` calls. `tracing-appender` and the `local-time` feature are refused by `deny.toml`'s `time` row |

Pure crates emit nothing, under the skill's `[05]-[TELEMETRY]` rule. `drivers` and the binary open a span per command and per driver call. `clippy.toml` already refuses `println!` and `eprintln!`, and refuses no `tracing` member at `HEAD`.

## 11. Pins behind (kind 6)

| [CRATE]         | [PIN]              | [NEWEST]                       | [CHANGE THAT BEARS ON THIS CODE]                                                                                                                                                                         |
| :-------------- | :----------------- | :----------------------------- | :------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `jiff`          | 1.0.2              | 1.0.3, 2026-11-24              | It fixes `Timestamp::from_millisecond` and `from_microsecond` refusing valid values (`CHANGELOG.md`, #723). The code calls neither, so the bump needs no code change                                     |
| `bollard-stubs` | =1.53.1-rc.29.3.1  | 1.53.2-rc.29.3.1, 2026-11-15   | `bollard` 0.21.1 pins `=1.53.1-rc.29.3.1`, so a bump is a second version that `deny.toml` refuses. It stays until `bollard` 0.22, which `versions.md` row 08.06 records as unreleased                     |

Every other crate a manifest names is at its newest release on 2026-11-24: `thiserror` 2.0.21, `sysexits` 0.13.0, `clap` 4.6.9, `derive_more` 2.1.1, `heck` 0.5.0, `serde` 1.0.229, `serde_json` 1.0.154, `serde_path_to_error` 0.1.20, `schemars` 1.2.3, `serde_with` 3.25.0, `genco` 0.20.1, `nutype` 0.8.0, `nonempty-collections` 1.4.0, `bytesize` 2.7.0, `croner` 5.0.0, `fs-err` 3.3.2, `ignore` 0.4.35, `cargo_metadata` 0.23.1, `proc-macro2` 1.0.107, `syn` 3.0.10, `bollard` 0.21.1, `hyper` 1.13.0, `hyper-util` 0.1.21, `hyper-rustls` 0.27.10, `flate2` 1.1.11, `tar` 0.4.46, `rustix` 1.1.6, `hex` 0.4.3, `serde_jcs` 0.4.0, `sha2` 0.11.1, `quick-xml` 0.42.0, `futures` 0.3.34, `tokio` 1.54.1, `tokio-util` 0.7.20, `jsonrpsee-types` 0.26.2, `sysinfo` 0.40.4, `insta` 1.49.0, `proptest` 1.12.0, `rstest` 0.29.0, and `tempfile` 3.27.0. No newer release adds a member that a file hand-writes. The toolchain moves with Rasm (`rust-toolchain.toml:2`).

## 12. Tests

`scratchpad/agents/behind-crates/tests-audit.md` holds 32 findings over 23 test files, grouped by file, with rows T-02 to T-09 of section 1 and its own `Unverified:` lines:
- **Language features:** 5
- **Std members:** 3
- **Crate members:** 6, one of them blocked: an `rstest` fixture trips `unused_braces`
- **Repeated helpers and test-only types:** 15
- **Tests that echo the code:** 3, chiefly `tests/src/catalog.rs:138`

A rebuilder of `zirbana-tests` lands that file. D1 changes nine rows it does not list, and P1 changes `tests/src/access.rs:78`.

## 13. What the owner decides

- D1: whether a slot's builder written as a bare word is refused at the slot (`capacity`, as today) or at the variant (`capacity.hetzner.server`, as serde's derive refuses it), which decides whether 100 lines go.
- P1: whether decision 204's single-quote-every-word form is the decision or a means, since `shlex` writes bare words bare.
- V8: whether `sysinfo` enters `drivers` for the group lookup.
- V10: whether "one error enum per crate" holds for `drivers` and `planner`.
- Section 9: whether `itertools` enters for `format`, `join`, and `all_equal`, or the nightly `iter_intersperse` stands in, and whether `camino` types the engine's paths.
- Section 10: a ledger row for logging, and the `-v`/`-q` and `RUST_LOG` contract of every command.

## 14. Unverified

- Unverified: whether D1's derived enums keep every other refusal text a test or golden reads, beyond the 856 cases run. It is settled by `cargo nextest run -p zirbana-tests` in a copy with D1 applied and the 9 rows changed.
- Unverified: whether R1's generic `Keep` leaves `zirbana.schema.json` unchanged, and whether `schemars`'s `rename = "Keep"` with a generic keeps one `$defs/Keep`. It is settled by `cargo xtask check` after applying R1 in an export.
- Unverified: C1 at the nine sites beyond the two built. It is settled by applying the table in `trial/crates/codegen` and running `cargo clippy -p zirbana-codegen --all-targets` and `cargo nextest run -p zirbana-codegen` in the checkout, where `node_modules` exists.
- Unverified: D5 under the repository's dylint library, since the trials ran clippy alone. It is settled by `cargo dylint --all` after applying D5.
- Unverified: V9, that Docker 29.10 emits `health_status: healthy` as an event `action` with a `container` filter. It is settled by one `live-tests` case reading `docker.events(Some(EventsOptions { filters: Some(HashMap::from([("event".into(), vec!["health_status".into()]), ("container".into(), vec![name])])), .. }))`.
- Unverified: whether `jiff::fmt::serde::unsigned_duration::friendly::compact::optional` refuses zero and a calendar unit as `worker/src/decisions.rs:206-215` does. It is settled by reading `jiff-1.0.3/src/fmt/serde.rs` near `:1589` and running one proptest over `"0s"`, `"1mo"`, and `"2d"`.
- Unverified: the lockfile change of section 10's row in this workspace, since it was measured in a scratch project. It is settled by `cargo add -p zirbana tracing-subscriber --no-default-features -F fmt,env-filter && cargo add -p zirbana clap-verbosity-flag --no-default-features -F tracing && git diff --stat Cargo.lock && cargo deny check bans` in an export.
- Unverified: `itertools` and `either` passing `cargo deny check` with this `deny.toml`. It is settled by `cargo add -p zirbana-types itertools --no-default-features -F use_alloc && cargo deny check bans licenses` in an export.
- Unverified: that `sysinfo`'s `user` feature resolves the group of a directory service on Linux. It is settled by a `live-tests` case on a host whose `docker` group sits in `sssd`, or by reading `sysinfo-0.40.4/src/unix/users.rs:80-110` against glibc's `getgrouplist`.
