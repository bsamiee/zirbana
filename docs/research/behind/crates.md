Waiting for the isolated per-package feature audit (`task-203`) in the scratch copy to finish before running the final verification trials and writing the report.
BASE: fcb727a

# Crates Audit (`MODE: crates`)

Read-only audit at `fcb727a` across all workspace, npm, and PyPI manifests, `Cargo.lock`, `deny.toml`, `clippy.toml`, `tests/src/snapshots/metrics.snap`, and every production module of about 100 lines. Crate versions were checked on crates.io, npm, and PyPI on 2026-11-24; sources were read under `~/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/` or downloaded into `$SCRATCH/agents/investigate-crates/sources/`. Trials ran in private exports of `fcb727a` (`base/`, `trial/`, `trial2/`, `trial3/`). **Built** passed `cargo clippy --workspace --all-targets`; **Isolated** passed per-package `cargo check -p <pkg> --all-targets` plus `RUSTFLAGS= cargo +stable check -p zirbana-worker --tests`; **Deny** passed `cargo deny check -A unused-wrapper -A license-not-encountered`; **Ran** adds executed checks.

## 0. Prior Audit Status (`docs/research/behind/crates-and-language.md`)

Evaluated against `fcb727a` (prior report read `b9c39e9`). Landed since `b9c39e9`: `D1`, `D2`, `D3`, `D4` (`local.rs`, `document::read`), `D5`, `P1`, `P2` (`next_chunk`), `V1`, `V2`, `V3`, `V5`, `V6`, `V10` (`AccessError`, `Closed`), `T1` (`ok_or_else`, `if let` guard), `R1` (`crates/resolver/src/lib.rs:36`), `xtask` `try_collect`, `shlex`, `http-body-util`, `itertools`, and section 10 logging (`tracing`, `tracing-subscriber`, `clap-verbosity-flag`).

Standing unlanded at `fcb727a` (bodies not repeated):
- `C1`: `derive_more::TryUnwrap` on `Shape`, `Role`, `ParameterKind` (`crates/codegen/src/description.rs`, `crates/codegen/src/python/builders.rs`).
- `C2`: `genco` `js::Config::with_module_path` and `Tokens::format_file` (`crates/codegen/src/typescript/builders.rs:37-40,120-133`).
- `D4`: `crates/document/src/document.rs:71-75` (`DocumentError::Rules` manual join).
- `P2`: `crates/planner/src/probe.rs:39` (manual nanosecond arithmetic; moved from `docker.rs:104`).
- `P5`: `crates/planner/src/supervisor/systemd.rs:53,74,75` (`collect::<Vec<_>>().join`; `itertools` is now in `crates/planner/Cargo.toml:12`).
- `T1`: `crates/types/src/refusal.rs:17-19` (`Duplicate.by` manual join).
- `V8`: `crates/drivers/src/docker/install.rs:30,49` and `crates/planner/src/access.rs:63-68,89-92` (`/etc/passwd`, `/etc/group`; owner choice on `sysinfo/user`).
- `V9`: `crates/drivers/src/docker/probe.rs:68-76` (1 s `inspect_container` poll vs `Docker::events`).
- `V10`: `crates/drivers/src/docker/guest.rs:29` (`Unmet`) and `crates/planner/src/deadline.rs:19` (`RenewalError`) remain separate error enums.
- Section 11: `Cargo.toml:75` pins `jiff = "1.0.2"` (newest `1.0.3`, 2026-11-24; no code change); `bollard-stubs =1.53.1-rc.29.3.1` stays blocked by `bollard =0.21.1`.
- Section 14 Unverified #6 (`crates/worker/src/decisions.rs:212-221` vs `jiff::fmt::serde::unsigned_duration`): settled below at `F10`.

Whole-crate dependency sweep: `cargo shear --expand` reports zero unused dependencies across all 15 manifests, and `Cargo.lock` holds zero orphaned packages. npm (`typescript 7.1.0-beta`, `@types/node 26.6.7`) and PyPI (`maturin 1.16.0`, `pytest 9.2.0`, `ty 0.0.109`) are at their newest releases.

## 1. Findings (Ranked by What Each Removes)

### F1 — `reduction`, `decision` — `Cargo.toml:63`, `crates/types/Cargo.toml:13`, `crates/document/Cargo.toml:12`, `deny.toml:17-18`, `crates/types/src/{lib.rs,identity.rs,keep.rs}`, `crates/document/src/{app.rs,document.rs,environment.rs}`, `crates/catalog/src/bases.rs`

All seven `#[nutype]` newtypes (`Name`, `Domain`, `Host`, `Origin`, `Key`, `HttpPath`, `Reference`) bypass `nutype`'s serde via `derive_unchecked(DeserializeFromStr)` and cannot use `nutype`'s `JsonSchema` because `nutype-0.8.0/Cargo.toml:49` supports `schemars08` alone and `nutype_macros-0.8.0/src/common/parse/meta.rs:178-181` rejects `#[schemars(...)]`, forcing 14 `#[schemars(with = ...)]` overrides and dragging 6 lockfile crates (`nutype`, `nutype_macros`, `kinded`, `kinded_macros`, `convert_case 0.11.0`, `urlencoding 2.1.3`) plus the sole reason for `deny.toml:18`'s `convert_case@0.10` skip row (`trial3`: **Built, Doc, Xtask exit 0, Deny, Ran 2232/2232 `zirbana-tests` pass**).

- **Structural cost**: 0 files moved; 9 files edited (`Cargo.toml`, `deny.toml`, `crates/{types,document}/Cargo.toml`, `types/src/{lib,identity,keep}.rs`, `document/src/{app,document,environment}.rs`, `catalog/src/bases.rs`) plus `metrics.snap` (`zirbana-types` deps 9→8, `zirbana-document` deps 13→12); removes 2 proc-macro crates and 6 `Cargo.lock` entries, lowering cold compile time.
- **Change**: Delete `[NEWTYPES]` / `nutype` from `Cargo.toml:61-63`, `nutype.workspace = true` from `crates/types/Cargo.toml:13` and `crates/document/Cargo.toml:12`, the `convert_case@0.10` skip row from `deny.toml:18`, and `nutype`/`kinded` from `deny.toml:17`'s reason. Add to `crates/types/src/lib.rs`:

```rust
/// Declares a checked string newtype whose constructor enforces `check` and whose JSON Schema sits inline as a string.
#[macro_export]
macro_rules! checked_string {
    ($(#[doc = $doc:literal])* $vis:vis struct $name:ident($check:path); $($derive:path),* $(,)?) => {
        $(#[doc = $doc])*
        #[derive(Debug, PartialEq, Eq, $($derive,)* serde_with::DeserializeFromStr)]
        $vis struct $name(String);

        impl $name {
            /// Constructs a checked value from `text`, refusing input `check` rejects.
            $vis fn try_new(text: impl Into<String>) -> Result<Self, $crate::Refusal> {
                let text = text.into();
                $check(&text)?;
                Ok(Self(text))
            }
        }

        impl AsRef<str> for $name {
            fn as_ref(&self) -> &str { &self.0 }
        }

        impl core::str::FromStr for $name {
            type Err = $crate::Refusal;

            fn from_str(s: &str) -> Result<Self, Self::Err> { Self::try_new(s) }
        }

        impl schemars::JsonSchema for $name {
            fn inline_schema() -> bool { true }

            fn schema_name() -> std::borrow::Cow<'static, str> { std::borrow::Cow::Borrowed("string") }

            fn json_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema { String::json_schema(generator) }
        }
    };
}
```

Replace the seven `#[nutype]` declarations with `checked_string!` (keeping each type's existing derives: `Clone, PartialOrd, Ord, derive_more::Display` on `Name`/`Domain`/`Key`; `Clone` on `Host`/`Origin`; `Clone, PartialOrd, Ord` on `HttpPath`; none on `Reference`), drop `use nutype::nutype;` in `identity.rs:8`, `keep.rs:12`, `app.rs:11` and `DeserializeFromStr` in `app.rs:16`, and delete the 14 now-redundant `#[schemars(with = ...)]` overrides at `types/src/identity.rs:161`, `document/src/document.rs:44`, `document/src/app.rs:37,42,47,71,144`, `document/src/environment.rs:104,239,242,280`, and `catalog/src/bases.rs:45,65,87` (keeping `extend(...)` at `app.rs:47` and `bases.rs:45,65,87`). `cargo xtask check` verified `zirbana.schema.json` and all generated TypeScript/Python files remain byte-identical.
- **Caveat**: If the owner prefers keeping `nutype`, remove only its dead `"serde"` feature at `Cargo.toml:63` (`Isolated` pass).

### F2 — `fault`, `reduction` — `crates/drivers/src/fetch.rs:20,59,101`, `crates/drivers/src/docker/install.rs:14,36`, `crates/drivers/Cargo.toml:26`, `live-tests/Cargo.toml:39`, `live-tests/tests/{docker_installs_on_linux.rs:24,42,51, lima_alone_runs_docker.rs:130}`, `clippy.toml:158-162`

`fetch::fetched` accepts `&mut tokio::fs::File`, forcing callers to construct raw `tokio::fs::File::from_std(file.reopen()?)` handles that omit file paths from `io::Error` (bypassing `clippy.toml:139-162` and `docs/STANDARD.md` row [06]) and serving as the sole consumer of `tokio/fs` in both `drivers` and `live-tests` (`trial2`: **Built, Isolated `-p zirbana-drivers` & `-p zirbana-live-tests`, Deny**).

- **Change**: In `crates/drivers/src/fetch.rs`, remove `use tokio::fs::File;` (`:20`), import `tokio::io::{AsyncWrite, AsyncWriteExt as _}`, widen `:59` to:

```rust
pub async fn fetched(url: &'static str, sha256: &'static str, file: &mut (impl AsyncWrite + Unpin)) -> Result<(), Unfetched>
```

At `fetch.rs:101`, `install.rs:36`, `docker_installs_on_linux.rs:42`, and `lima_alone_runs_docker.rs:130`, pass `&mut fs_err::tokio::File::from_std(fs_err::File::from_parts(file.reopen()?, file.path()))` (`fs-err-3.3.2/src/tokio/file.rs:70`, `src/file.rs:227`), and at `docker_installs_on_linux.rs:51` pass `&mut Vec::new()` (no temporary file needed for hash-mismatch rejection). Drop `"fs"` from `tokio` in `crates/drivers/Cargo.toml:26` and `live-tests/Cargo.toml:39`, and add to `clippy.toml` after `:160`:

```toml
    { path = "tokio::fs::File::from_std", allow-invalid = true, replacement = "fs_err::tokio::File::from_std", reason = "`io::Error` names no path" },
```

### F3 — `reduction` — `Cargo.toml:32,63,73,137`, `crates/drivers/Cargo.toml:26`

Five enabled features have zero readers in any workspace member (`trial` + `trial2`: **Built, Isolated across every member, Stable worker exit 0, Deny**):
- `Cargo.toml:32` `thiserror`: `"std"` enables `AsDisplay` on `Path` (`thiserror-2.0.21/src/display.rs:2`) and `Backtrace` (`private.rs:12`); every error calls `.display()` and none stores a backtrace.
- `Cargo.toml:73` `bytesize`: `"std"` enables `std::error::Error` (`bytesize-2.7.0/src/parse.rs:289`) and `display.rs`; `types/src/measure.rs:76-79` calls `.as_u64()` alone.
- `Cargo.toml:137` `tracing`: `"std"` is unread in `drivers` and `cli` (`tracing-subscriber` activates `tracing-core/std` independently).
- `crates/drivers/Cargo.toml:26` `tokio`: `"io-std"` has zero matches for `tokio::io::(stdin|stdout|stderr|sink)` in `crates/drivers/src`.
- `Cargo.toml:63` `nutype`: `"serde"` has zero readers (moot if F1 lands).

- **Change**:

```toml
# Cargo.toml
thiserror = { version = "2.0.21", default-features = false }
bytesize  = { version = "2.7.0", default-features = false }
tracing   = { version = "0.1.44", default-features = false }
# crates/drivers/Cargo.toml:26 (combined with F2)
tokio = { workspace = true, features = ["io-util", "net", "process", "rt", "time"] }
```

### F4 — `structure`, `reduction` — `Cargo.toml:42,69,75,126`, `crates/{types,document,cli,executor,drivers}/Cargo.toml`, `live-tests/Cargo.toml`

Four workspace dependency rows violate `docs/STANDARD.md:111` (and `Cargo.toml:14`) by enabling member-specific features workspace-wide or omitting a shared feature that `drivers/src/tend.rs:70,205` silently inherits from `bollard` (`trial` + `trial2`: **Built, Isolated across every member, Stable worker exit 0, Deny**):
- `jiff` (`Cargo.toml:75`): only `crates/cli/src/commands/{plan.rs:141,tend.rs:32}` and `live-tests` call `Timestamp::now()` (the sole reader of `jiff/std`); narrowing workspace `jiff` to `features = ["alloc"]` enforces `docs/STANDARD.md` section 02 rule [07] ("pure crates read no clock") at compile time for `jiff::Timestamp::now`.
- `derive_more` (`Cargo.toml:42`): only `crates/types/src/identity.rs:86` (`Kind`) derives `FromStr`; six other dependents use `display` alone.
- `nonempty-collections` (`Cargo.toml:69`): only `crates/types` and `crates/document` deserialize `NEVec`; ten other dependents never read its `serde` impl.
- `futures` (`Cargo.toml:126`): `cli`, `executor`, and `drivers` (`tend.rs:70,205` `buffer_unordered`) all require `futures/alloc`, yet `crates/drivers/Cargo.toml:12` omits it and relies on `bollard`→`futures-util`'s default `alloc`.

- **Structural cost**: 0 files moved; 7 manifests edited; no public API or test edits; neutral-to-lower compile time.
- **Change**:

```toml
# Cargo.toml
derive_more          = { version = "2.1.1", default-features = false, features = ["display"] }
nonempty-collections = { version = "1.4.0", default-features = false }
jiff                 = { version = "1.0.2", default-features = false, features = ["alloc"] } # 1.0.3 with Section 11 bump
futures              = { version = "0.3.34", default-features = false, features = ["alloc"] }

# crates/types/Cargo.toml
derive_more          = { workspace = true, features = ["as_ref", "from_str"] }
nonempty-collections = { workspace = true, features = ["serde"] }

# crates/document/Cargo.toml
nonempty-collections = { workspace = true, features = ["serde"] }

# crates/cli/Cargo.toml
futures = { workspace = true }
jiff    = { workspace = true, features = ["std"] }

# crates/executor/Cargo.toml
futures = { workspace = true }

# live-tests/Cargo.toml
jiff = { workspace = true, features = ["std"] }
```

### F5 — `reduction` — `crates/drivers/src/supervisor.rs:9,155-165`, `crates/planner/src/supervisor/launchd.rs:81-101`, `crates/planner/src/supervisor.rs:261`

`drivers/src/supervisor.rs:157` spawns `plutil -extract ExitTimeOut raw -o -` on every macOS reload or remove, even though `planner/src/supervisor/launchd.rs:81-101` already parses top-level `<key>...</key><integer>...</integer>` pairs with `quick-xml 0.42.0` (`Read`).

- **Change**: In `crates/planner/src/supervisor/launchd.rs`, split `limit` into `integer(bytes: &[u8], key: &str) -> Option<u64>`:

```rust
#[cfg_attr(dylint_lib = "rasm_lints", expect(discarded_error, reason = "Decision 485: a file holding no integer for the key states none"))]
pub(super) fn integer(bytes: &[u8], target: &str) -> Option<u64> {
    let mut reader = Reader::from_reader(bytes);
    reader.config_mut().trim_text(true);
    let mut opened = 0_u8;
    let elements = iter::from_fn(|| loop {
        match reader.read_event().ok()? {
            Event::Start(_) if opened < 2 => opened += 1,
            Event::Start(start) => return Some((start.name().as_ref().to_owned(), Some(reader.read_text(start.name()).ok()?))),
            Event::Empty(empty) => return Some((empty.name().as_ref().to_owned(), None)),
            Event::End(_) | Event::Eof => return None,
            Event::Text(_) | Event::CData(_) | Event::Comment(_) | Event::Decl(_) | Event::PI(_) | Event::DocType(_) | Event::GeneralRef(_) => (),
        }
    });
    elements.tuple_windows().find_map(|((tag, key), (kind, value))| match (tag.as_str(), key.as_deref(), kind.as_str(), value) {
        ("key", Some(found), "integer", Some(value)) if found == target => value.parse().ok(),
        _ => None,
    })
}

pub(super) fn limit(bytes: &[u8]) -> Option<Size> { integer(bytes, LIMIT).and_then(NonZero::new).map(Size) }
```

Re-export `pub fn exit_timeout(bytes: &[u8]) -> Option<u64> { launchd::integer(bytes, "ExitTimeOut") }` in `crates/planner/src/supervisor.rs`, remove `use core::num::ParseIntError;` at `drivers/src/supervisor.rs:9`, and replace `:155-165` with reading `file` via `fs_err::tokio::read` (falling back to `sudo -n cat` on `PermissionDenied`, as `:58-61` does, and defaulting to `10` on `NotFound` or `None`).
- **Caveat**: `quick-xml` reads XML1 plists (every plist zirbana writes per decision [230]); if an operator converted a plist to binary (`bplist00`), `exit_timeout` returns `None` and defaults to `10` (`Homebrew/brew@6973e0be90cd:Library/Homebrew/services/formula_wrapper.rb:45` checks the `"bplist00"` magic prefix before falling back to `plutil`).

### F6 — `depth`, `owner` — `crates/drivers/src/fetch.rs:60-76`

`fetch::fetched` sets no connect or read timeout (unbounded hang on stalled TCP/TLS, noted in `behind/crates-and-language.md:368`) and rejects relative `Location` redirect URIs because `Uri::try_from(location.as_bytes())` (`:65`) resolves against no base URL (`Read`). Named precedents: `astral-sh/uv@e3e7c1eacb98:crates/uv-client/Cargo.toml:66-74` enforces a 30 s read timeout and full URL resolution via `reqwest`; `cargo-bins/cargo-binstall@65cbc95a382d:crates/binstalk-downloader/src/download.rs:296-343` wraps streaming fetches in per-stage timeouts and base-URL join.

- **Owner options and costs**:
  - **Option A (0 new lockfile crates)**: Add `url = { version = "2.5.9", default-features = false }` to `[workspace.dependencies]` and `crates/drivers/Cargo.toml` (already locked via `bollard`, 0 new `Cargo.lock` rows) to resolve redirects via `current.join(location.to_str()?)` and wrap `client.get(...)` and each `body.frame()` await in `tokio::time::timeout(Duration::from_secs(30), ...)` (`Unfetched::TimedOut`).
  - **Option B (1 new lockfile crate)**: Same `url 2.5.9` (0 rows) plus `hyper-timeout 0.5.2` (1 new `Cargo.lock` row; `hyper-timeout-0.5.2/Cargo.toml:41-59` depends exclusively on `hyper`, `hyper-util`, `pin-project-lite`, `tokio`, `tower-service`, all already locked; `MIT OR Apache-2.0`), wrapping `HttpsConnector` with distinct connect/read/write timeouts (`TimeoutConnector::set_connect_timeout` / `set_read_timeout`).

### F7 — `reduction` — `crates/drivers/src/supervisor.rs:267`, `crates/drivers/src/docker/install.rs:40`, `crates/drivers/Cargo.toml`

`drivers/src/supervisor.rs:267` allocates one `String` per argument plus a `Vec<String>` to `.join(" ")` unquoted argv text, and `install.rs:40` uses `{:?}` on `std::process::Command`, while workspace `shlex 2.0.1` (`Cargo.toml:141`) is already locked and produces copy-pasteable POSIX-quoted command strings (`Read`).

- **Change**: Add `shlex.workspace = true` to `crates/drivers/Cargo.toml`, and write a shared formatter in `crates/drivers` (`shlex::bytes::try_join` over `iter::once(std.get_program()).chain(std.get_args()).map(OsStr::as_bytes)` formatted via `String::from_utf8_lossy`) for both `supervisor.rs:267` and `install.rs:40`.

### F8 — `fault`, `tooling` — `tests/src/metrics.rs:122-144`

`EFFECTS` lists two crates that will never enter (`"object_store"`, refused in `docs/STANDARD.md` row [24] for `rusty-s3`; `"assert_cmd"`, refused in row [33]) while omitting seven active/named I/O ledger crates (`"clap-verbosity-flag"`, `"flate2"`, `"hyper-rustls"`, `"rusty-s3"`, `"tar"`, `"tracing"`, `"tracing-subscriber"`), leaving gaps in the pure-crate I/O isolation check (`Read`).

- **Change**: Replace `EFFECTS` in `tests/src/metrics.rs:122-144`:

```rust
    const EFFECTS: [&str; 26] = [
        "bollard", "cargo_metadata", "clap", "clap-verbosity-flag", "flate2", "fs-err", "gix", "hyper", "hyper-rustls", "hyper-util",
        "ignore", "kube", "redis", "rmcp", "russh", "russh-sftp", "rustix", "rusty-s3", "sqlx", "sysinfo", "tar", "tempfile", "tokio",
        "tokio-util", "tracing", "tracing-subscriber",
    ];
```

### F9 — `cost`, `tooling` — `Cargo.toml:37`

`clap` is pinned at `4.6.9` (`Cargo.lock` resolves `clap_builder 4.6.7`) while `4.6.10` shipped 2026-11-24 reducing per-argument parse overhead; no newer release of any other pinned crate adds a member the code hand-writes (`Read`).

- **Change**: Bump `Cargo.toml:37` from `version = "4.6.9"` to `version = "4.6.10"` (alongside `jiff 1.0.2 -> 1.0.3` from prior section 11).

### Refusals (Hand-Written Modules vs Best 2 Crates & 2 Named Projects)

- **F10 — `refused`** (`crates/worker/src/decisions.rs:212-221`, settles `behind/crates-and-language.md:428`): `jiff::fmt::serde::unsigned_duration` cannot replace `duration`: `jiff-1.0.2/src/fmt/util.rs:580` rejects `"2d"` (`max > Unit::Hour` → `NotAllowedCalendarUnit`), and `jiff-1.0.2/src/fmt/temporal/parser.rs:1376` accepts `"PT0s"` (zero), contradicting both rules of `decisions.rs:215-216`.
- **F11 — `refused`** (`crates/worker/src/decisions.rs:187-196`): 400-year cron shift stays. `croner-5.0.0/src/lib.rs:194` hardcodes `YEAR_UPPER_LIMIT = 5000`; `cronexpr 1.7.2` (`cronexpr-1.7.2/Cargo.toml:45`) pins `jiff = "0.2.46"` (fails `deny.toml:14` `multiple-versions`); `cron 0.17.0` (`cron-0.17.0/Cargo.toml`) requires `chrono` (banned at `deny.toml:45`).
- **F12 — `refused`** (`crates/store/src/file.rs:53-57`, `crates/drivers/src/{fetch,tend,docker/deadline}.rs`): Atomic writes stay on `tempfile 3.27.0` + `fs-err`. `atomic-write-file 0.3.1` pulls `nix 0.31.3` beside `rustix`. Both `astral-sh/uv@e3e7c1eacb98:crates/uv-fs/src/lib.rs:491-583` and `rust-lang/cargo@df742db36461:crates/cargo-util/src/paths.rs:194-237` build atomic writes directly over `tempfile::NamedTempFile::persist`.
- **F13 — `refused`** (`crates/drivers/src/tend.rs:125-170`): Hand-written `copytruncate` rotation and streaming byte diff stay. `file-rotate 0.9.0` (2026-11-23, migrated to `jiff 1.0.1`) is an in-process `Write` wrapper that closes/renames/reopens (`file-rotate-0.9.0/src/lib.rs:562-578`) and does not support external `copytruncate` for launchd/systemd `O_APPEND` descriptors; `logrotate 1.0.1` (`logrotate-1.0.1/Cargo.toml`) pulls banned `anyhow` and `chrono`. `file_diff 1.0.0` (`file_diff-1.0.0/src/lib.rs:47-72`) swallows I/O errors as `false` and treats mismatched partial `read()` lengths as unequal; `same-file 1.0.6` tests inode identity, not byte equality across copied binaries.
- **F14 — `refused`** (`crates/planner/src/supervisor/{launchd,systemd}.rs`, `crates/drivers/src/supervisor.rs`): Custom XML1 plist/unit writers and CLI drivers stay. `plist 1.10.4` (`plist-1.10.4/Cargo.toml:57`) requires banned `time 0.3.47`; `xmlwriter 0.1.0` lacks a reader and `xmltree 0.12.0` duplicates `quick-xml 0.42.0`; `service-manager 0.11.0` is banned (`deny.toml:54`, legacy `launchctl load` at `service-manager-0.11.0/src/launchd.rs:134`); `zbus_systemd 0.26201.0` adds `zbus 6`, is Linux-only, and cannot write unit files; `rust-ini 0.21.3` and `serde_ini 0.2.0` lack systemd `%`/`$` escaping and repeated `After=`/`Wants=` keys. Precedents: `chipsenkbeil/service-manager-rs@91a85f078c47:src/systemd.rs:13,256-290` writes unit text directly and shells to `systemctl`; `coreos/butane@cb34e120e526:vendor/github.com/coreos/go-systemd/v22/unit/serialize.go:25,63` uses a dedicated unit serializer; `Homebrew/brew@6973e0be90cd:Library/Homebrew/services/system.rb:133-149` shells to `launchctl`/`systemctl`.
- **F15 — `refused`** (`crates/codegen/src/{description,typescript/builders,python/builders}.rs`): Schema reader and keyword tables stay. `typify-impl 0.10.1` (`oxidecomputer/typify@8a854e3184cf:typify-impl/src/lib.rs:12`) emits Rust from `schemars 0.8`; `typeshare-core 1.13.4` (`1Password/typeshare@7d3189c9cbca:core/src/language/typescript.rs:38`) parses Rust `syn` AST, emits types without builders, and pulls `convert_case 0.8` + `itertools 0.14` (failing `deny.toml:14`); `oxc_syntax 0.160.0` pulls 7 `oxc_*` crates + `phf` and omits strict-mode `"arguments"`/`"eval"` (`oxc_syntax-0.160.0/src/keyword.rs:42` vs `description.rs:549,563`); `ruff_python_ast 0.0.23` exposes no `kwlist`.
- **F16 — `refused`** (`crates/cli/src/commands/{session.rs,apply.rs:66}`): Session UDS JSON-RPC server and `sysinfo 0.40.4` stay. `jsonrpsee-server 0.26.2` has no Unix-socket transport; `tarpc 0.38.0` is not JSON-RPC 2.0 (decision [242]); `yerpc 0.7.1` has no UDS server and adds 4 runtime crates; `interprocess 2.4.9` is redundant over Unix-only `tokio::net::UnixListener` (matching `rust-lang/rust-analyzer@9c74e78e01d7:crates/proc-macro-api/src/transport/json.rs:6-43`). Replacing `sysinfo` (which pulls `objc2-core-foundation` + `objc2-io-kit` on macOS for two queries) with `rustix 1.1.6` fails because `rustix::system::sysinfo()` is Linux-only (`rustix-1.1.6/src/system.rs:150`) and `Cargo.toml:172` sets `unsafe_code = "deny"`, barring macOS `sysctl`/`proc_pidinfo` FFI without an `unsafe` crate or subprocesses.
- **F17 — `refused`** (`crates/drivers/src/docker.rs:110-126`): Custom `bollard` transport stays. `bollard 0.21.1`'s `connect_with_unix` (`testcontainers/testcontainers-rs@86982cd11e59:testcontainers/src/core/client/bollard_client.rs:27`) pools connections (violating decision [395]) and drops `/v1.53` on custom transports (decision [202]); `hyperlocal 0.9.1` adds a crate for no gain; `bollard-next 0.22.1` is an unofficial fork (`0xle0ne/bollard`). Upstream `fussybeaver/bollard@b12ebd0a92ad:src/docker.rs:2684-2720` (unreleased 0.22) prepends `/v1.53`, already tracked in `docs/STANDARD.md` row [14].
- **F18 — `refused`** (`crates/types/src/identity.rs:43-72`, `crates/document/src/app.rs:82-88`, `Cargo.toml:55`): `Origin`/`Host`/`Domain` and `Reference` validators stay hand-written, and `serde_with/schemars_1` stays off. `url 2.5.9` accepts paths/queries/userinfo that `Origin` (decision [466]) rejects and drags `idna` into pure `zirbana-types`; `http::Uri` is an HTTP crate; `oci-spec 0.10.0` pulls `regex`/`strum 0.27`/`derive_builder` and `oci-distribution 0.11.0` pulls banned `chrono`, while `app.rs:82-88` intentionally admits placeholders like `<registry>@sha256:...`. Enabling `serde_with/schemars_1` is unnecessary once F1 lands and would require `JsonSchemaAs` impls on `Object`, `Word`, and `ExternallyTagged`.
- **F19 — `refused`** (`crates/worker/src/{decisions,memory}.rs`): Pure synchronous worker state machine stays. `apalis 1.2.0` (`geofmureithi/apalis@81dd4e2d4a88:apalis-core/src/worker/mod.rs:145`) and `awa 0.6.18` require async runtimes and SQLx, incompatible with zero-I/O bindings (`temporalio/sdk-core@b233e9f8f16f:crates/sdk-core/src/retry_logic.rs:108-109` similarly hand-writes retry arithmetic without `backon`).
- **F20 — `refused`** (`crates/drivers/src/fetch.rs:63-66`): `tower-http 0.7.1` (`follow-redirect`) adds 3 crates (`tower 0.5`, `tower-layer 0.3`, `tower-http 0.7`) for a 4-line redirect loop that already-locked `url 2.5.9` solves in 2 lines (F6).

## 2. Findings Grouped by Consumer Set

1. **Checked-string newtypes & schema (`zirbana-types`, `zirbana-document`, `zirbana-catalog`, `deny.toml`, `Cargo.toml`, `metrics.snap`)**: `F1` (or `nutype/serde` subset of `F3`).
2. **Manifest features & pins (`Cargo.toml`, member `Cargo.toml`s, `tests/src/metrics.rs`)**: `F3`, `F4`, `F8`, `F9` (plus prior `jiff 1.0.2 -> 1.0.3`).
3. **Fetch & supervisor drivers (`zirbana-drivers`, `zirbana-planner`, `live-tests`, `clippy.toml`)**: `F2`, `F5`, `F6`, `F7`.

---

## Closing

- **What changed and why**: Read-only audit; no repository file was altered. Prototype trials in scratch exports verified `nutype` removal with byte-identical schema and builder output, `fetch::fetched` widened to `AsyncWrite + Unpin` with `fs-err`, workspace/member feature pruning and placement, and `jiff::fmt::serde::unsigned_duration` refusal. Alternatives evaluated and rejected for every hand-written module are listed in `F10`–`F20` with the source lines and bans that stop them.
- **Breaks before and after**: None (read-only audit).
- **Decisions and `docs/STANDARD.md` rows amended**:
  - `docs/STANDARD.md:68` (section 03 row [08], if `F1` lands): `| [08] | Checked names and identifiers | None: checked_string! and Id<KIND> in types | In use: nutype 0.8.0 supports schemars 0.8 alone and pulls six crates including a second convert_case; newtype-uuid wraps a UUID alone |`
  - `docs/STANDARD.md:69` (section 03 row [09], with `F4`): append `; workspace jiff enables alloc alone, cli and live-tests adding std for Timestamp::now`.
  - `docs/STANDARD.md:76` (section 03 row [16], if `F5` lands): `quick-xml`'s writer and reader (reading `ZirbanaLogsMaxSize` and `ExitTimeOut` without spawning `plutil`).
  - `docs/STANDARD.md:78` (section 03 row [18], with `F2` and `F4`): drop `fs` from `drivers`'s `tokio` feature list and state `futures` 0.3.34 with `alloc` at workspace level.
  - `docs/STANDARD.md:105` (section 03 row [45], with `F3`): `tracing` 0.1.44 with no feature (`std` dropped).
  - `docs/STANDARD.md` section 08: no open row closed (rows [161], [164], [165] remain open; `resolver::Keep` noted in row [165] already landed at `crates/resolver/src/lib.rs:36`).
- **Spec lines contradicted**:
  - `docs/STANDARD.md:111` (and `Cargo.toml:14`): contradicted by `Cargo.toml:42,69,75,126` and `crates/drivers/Cargo.toml:12` (`F4`).
  - `docs/STANDARD.md:66` (row [06], `fs-err` path-bearing errors): bypassed by `tokio::fs::File::from_std` at `crates/drivers/src/fetch.rs:101`, `crates/drivers/src/docker/install.rs:36`, `live-tests/tests/docker_installs_on_linux.rs:42,51`, and `live-tests/tests/lima_alone_runs_docker.rs:130` (`F2`).
- **Unverified**:
  - `F1` under Rasm's dylint library (specifically `checked_string!` macro expansion): `cargo dylint --all --workspace --fail-on-no-libraries` after applying `F1`.
  - `F5` (`plutil` removal via `launchd::integer`) under clippy, dylint, and macOS live supervisor tests: `cargo clippy --workspace --all-targets && cargo nextest run -p zirbana-tests -- supervisor tend && cargo nextest run -p zirbana-live-tests --test launchd_keeps_a_job` after applying `F5`.
  - `F6` Option B (`hyper-timeout 0.5.2`) against `cargo deny check` and live fetch tests: `cargo add -p zirbana-drivers hyper-timeout@0.5.2 --no-default-features && cargo deny check -A unused-wrapper -A license-not-encountered` in an export.
  - `F7` (`shlex` formatting in `drivers/src/supervisor.rs` and `docker/install.rs`) against error-text assertions in tests: `cargo clippy -p zirbana-drivers --all-targets && cargo nextest run -p zirbana-tests` after applying `F7`.
  - `F8` (`EFFECTS` update) and `F9` (`clap 4.6.10` + `jiff 1.0.3` bump) under `cargo deny` and `metrics`: `cargo update -p clap -p jiff && cargo deny check -A unused-wrapper -A license-not-encountered && cargo nextest run -p zirbana-tests -- metrics` in an export.

