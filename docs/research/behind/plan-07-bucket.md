# Bucket client, signer, and `age` under the bans

Read on 2026-11-24. `R:` is `~/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/`. `W:` is this folder. Deny runs: `W:scripts/probe.sh`, one copy of the HEAD export per candidate under `W:ws/<name>`, output in `W:deny/<name>.txt`. The baseline copy (`W:base`) printed `advisories ok, bans ok, licenses ok, sources ok`.

## 1. Newest releases (crates.io API, read 2026-11-24; no prerelease above any of these)

1. `object_store` 0.14.2, 2026-09-15. Non-optional `chrono` 0.4.34 (`R:object_store-0.14.2/Cargo.toml`), `quick-xml` 0.41 under `cloud-base`, `hyper` 1.2 under `cloud-base`, `reqwest` 0.13 only under `aws`/`http`; `aws-base` is the S3 form with no reqwest. Hashes: `md-5` 0.11, `crc-fast`, `ring` or `aws-lc-rs` optional.
2. `opendal` / `opendal-core` / `opendal-service-s3` 0.59.5, 2026-10-18. `opendal-core` needs `anyhow` 1 and `jiff` 0.2.28 non-optional; default transport `http-transport-reqwest`; `opendal-service-s3` signs through `reqsign-aws-v4` 3.3 and `reqsign-core` (`R:opendal-core-0.59.5/Cargo.toml`, `R:opendal-service-s3-0.59.5/Cargo.toml`).
3. `reqsign` 0.20.9, `reqsign-core` 3.3.4, `reqsign-aws-v4` 3.5.0, `reqsign-aws-core` 3.4.0, all 2026-11-23. `reqsign-core` needs `anyhow` 1 non-optional, plus `jiff` 1.0.1, `sha2` 0.11, `hmac` 0.13, `sha1` 0.11, `base64` 0.23 (`R:reqsign-core-3.3.4/Cargo.toml`). `reqsign-aws-v4` needs `quick-xml` 0.42 with `serialize` (`R:reqsign-aws-v4-3.5.0/Cargo.toml`). `reqsign`'s default `default-context` pulls `reqsign-http-send-reqwest` 4.0.9.
4. `aws-sigv4` 1.6.6, 2026-11-17: `time` 0.3.35 non-optional, `sha2` 0.11, `hmac` 0.13, `aws-smithy-*` (`R:aws-sigv4-1.6.6/Cargo.toml`).
5. `rusty-s3` 0.12.0, 2026-11-18, BSD-2-Clause: `jiff` 1.0 at `std` alone, `url` 2, `percent-encoding`, `zeroize`; crypto by feature, `rustcrypto` (`sha2` 0.11, `hmac` 0.13) or `aws-lc-rs` 1.17 or `graviola`; XML by `xml` (`instant-xml` 0.7.7); `full` adds `base64` 0.23, `md-5` 0.11, `serde_json`. No HTTP client: it presigns (`R:rusty-s3-0.12.0/Cargo.toml`, `R:rusty-s3-0.12.0/src/lib.rs:1-8`).
6. `s3s` 0.17.0, 2026-09-24: an S3 server framework, not a client; needs `chrono`, `time` 0.3.53, `jiff` 0.2.35, `hyper` 1.10 server (`R:s3s-0.17.0/Cargo.toml`).
7. `minio` 0.4.0, 2026-04-23: `chrono`, `reqwest` 0.12, `async-std`, `xmltree`, `sha2` 0.10, `hmac` 0.12 (`R:minio-0.4.0/Cargo.toml`).
8. `rust-s3` 0.38.0, 2026-10-04: `time` 0.3, `quick-xml` 0.41, `sha2` 0.10, `hmac` 0.12, transport `reqwest` 0.12, `surf`, or `attohttpc` (`R:rust-s3-0.38.0/Cargo.toml`).
9. Searched crates.io (`sigv4`, `aws signature`, `s3`, `reqsign`): no other maintained client or signer over `hyper` 1 found. `s3-signer` 0.3.2 (2023), `aws-sign-v4` 0.3.0 (2024), `sigv4` 0.1.0 (2019) are stale. `reqsign-b2`, `reqsign-cloudflare`, `reqsign-crypto-rustcrypto` are empty 0.0.0 name holds of 2026-11-23.

## 2. Bans (`cargo deny check`, cargo-deny 0.21.0, each with `default-features = false`)

10. `rusty-s3` at `rustcrypto`, `xml`: **passes** all four checks. Lockfile gains `rusty-s3`, `hmac`, `cmov`, `ctutils`, `instant-xml`, `instant-xml-macros`, `xmlparser` (`W:deny/rusty-s3.txt`).
11. `rusty-s3` at `aws-lc-rs`, `xml`: **passes**. Lockfile gains `rusty-s3`, `instant-xml`, `instant-xml-macros`, `xmlparser`, with the workspace's `aws-lc-rs` 1.19.0 doing SHA-256 and HMAC (`W:deny/rusty-s3-awslc.txt`; `R:rusty-s3-0.12.0/src/crypto.rs:7-55`). Without `xml`, `ListObjectsV2` and its `parse_response` do not exist (`R:rusty-s3-0.12.0/src/actions/mod.rs:20-22`), so `instant-xml` is a second XML reader beside `quick-xml`, or the engine parses the list body with `quick-xml` and drops `xml`.
12. `object_store` at `aws-base`: fails, `chrono` 0.4.45 banned; `quick-xml` 0.41.0/0.42.0, `base64` 0.22.1/0.23.1, `digest` 0.10.7/0.11.3, `crypto-common` 0.1.7/0.2.2; advisories: `chrono` and `humantime` unmaintained.
13. `opendal` at `services-s3`: fails, `anyhow` 1.0.105 banned; `jiff` 0.2.46/1.0.2 (with `jiff-core`, `jiff-tzdb`, `jiff-tzdb-platform`), `asyncband` 0.7.4/0.8.0, `base64` 0.22.1/0.23.1, `digest` 0.10.7/0.11.3, `crypto-common` 0.1.7/0.2.2.
14. `reqsign` at `aws-v4`, and `reqsign-aws-v4` with `reqsign-core` alone: each fails, `anyhow` 1.0.105 banned (through `reqsign-core`); `base64` 0.23.1 (reqsign-core) beside 0.22.1 (bollard 0.21.1).
15. `aws-sigv4` at `sign-http`, `http1`: fails, `time` 0.3.55 banned; no second version.
16. `minio` at `rustls-tls`, `default-crypto`: fails, `chrono` and `reqwest` 0.12.28 banned, license `CDLA-Permissive-2.0` (`webpki-roots` 1.0.12) refused, `async-std` and `pin-utils` unmaintained, twelve second versions (`sha2` 0.10.9/0.11.1, `digest`, `getrandom` 0.2.17/0.4.3, `hashbrown`, `windows-sys`, `syn` 1).
17. `rust-s3` at `tokio-rustls-tls`: fails, `reqwest` 0.12.28 and `time` 0.3.55 banned, `CDLA-Permissive-2.0` refused, `quick-xml` 0.41.0/0.42.0, `sha2` 0.10.9/0.11.1, `sysinfo` 0.37.2/0.40.4, and ten `windows*` pairs.
18. `s3s` with no feature: fails, `chrono` and `time` banned, `jiff` 0.2.46/1.0.2, `digest`, `crypto-common`.

## 3. Members of `rusty-s3` 0.12.0 the store would call

19. `Bucket::new(endpoint, UrlStyle::Path | VirtualHost, name, region)` (`R:rusty-s3-0.12.0/src/bucket.rs:137`, `:71-98`); actions `create_bucket` `:250`, `head_object` `:282`, `get_object` `:302`, `list_objects_v2` `:315`, `put_object` `:326`, `delete_object` `:338`.
20. `S3Action::sign(expires_in) -> Url` (`src/actions/mod.rs:70`), `headers_mut` signs a header the request must then carry (`:82-109`), `query_mut` (`:80`). Requests are presigned in the query (`X-Amz-*`), payload unsigned (`src/signing/mod.rs:17-36`), expiry 1 s to 7 days.
21. `rusty_s3::signing::sign(date, method, url, key, secret, token, region, expires, query, headers)` presigns a request for an action it lacks (`src/signing/mod.rs:51-67`), with the service fixed to `s3` (`src/signing/mod.rs:79`, `src/signing/signature.rs:23`).
22. `ListObjectsV2::with_prefix` (`src/actions/list_objects_v2.rs:149`), `parse_response(&str)` over `instant_xml` (`:229`).

## 4. `age`

23. Newest release `age` 0.12.1 and `age-core` 0.12.0, 2026-07-14 and 2026-07-13; no prerelease on crates.io (API). 0.12.1 needs `rand` 0.8, `sha2` 0.10, `hmac` 0.12, `hkdf` 0.12, `scrypt` 0.11, `chacha20poly1305` 0.10, `p256` 0.13, `hpke` 0.12, `i18n-embed` 0.16, `rust-embed` 8, all non-optional (`R:age-0.12.1/Cargo.toml`).
24. Deny of `age` 0.12.1 beside `rand` 0.10.4 and the workspace's `sha2` 0.11.1: fails, `rand` 0.8.8/0.10.4, `rand_core` 0.6.4/0.10.1, `sha2` 0.10.9/0.11.1, `digest`, `block-buffer`, `crypto-common`, `cpufeatures`, `hybrid-array`, `chacha20` 0.9.1/0.10.2, `const-oid`, `getrandom` 0.2.17/0.4.3, `thiserror` 1.0.69/2.0.21; advisories RUSTSEC-2026-0387 (`crypto-bigint` 0.5.5 timing, through `p256` 0.13) and RUSTSEC-2026-0374 (`basic-toml` unmaintained, through `i18n-config`) (`W:deny/age.txt`).
25. `str4d/rage` `main` moved to the newer RustCrypto stack on 2026-07-13 (PR #631, commit `f7c95f4c06` "Migrate to latest Rust Crypto crate stack"), unreleased: workspace `rand` 0.10, `sha2` 0.11, `hmac` 0.13, `hkdf` 0.13, `scrypt` 0.12, `chacha20poly1305` 0.11, `x25519-dalek` 3, `hpke` 0.14 (`str4d/rage@eaa85530ba:Cargo.toml:26-58`). Its newest commit is `eaa85530ba` of 2026-11-24.
26. Deny of `age` at `eaa85530ba` (git) beside `rand` 0.10.4 and `sha2` 0.11.1: the only second version is `thiserror` 1.0.69/2.0.21 through `i18n-config` 0.4.8; sources fail on the git source; RUSTSEC-2026-0374 (`basic-toml`, through `i18n-config`) stays; the lockfile gains 92 rows (`W:deny/age-main.txt`).
27. Routes that would pass, not chosen: wait for an `age` 0.13 release of `main` and add `skip` rows for `thiserror@1` and an advisory ignore for RUSTSEC-2026-0374; or a git row under `[sources] allow-git` at that commit with the same two exceptions. `iota-crypto` 0.23.2 (2024-08-14) holds an age module on RustCrypto 0.10 (`iotaledger/crypto.rs:Cargo.toml:81-109`), so it fails the same way. No other crate of the age format was found (crates.io search "age encryption", GitHub code search for `age-encryption.org/v1` in Rust).
28. Members (0.12.1, same names at `eaa85530ba`): `Encryptor::with_recipients(impl Iterator<Item = &dyn Recipient>)` (`R:age-0.12.1/src/protocol.rs:73`), `Encryptor::with_user_passphrase(SecretString)` over scrypt (`:66`), `Encryptor::wrap_output(W) -> StreamWriter<W>` (`:134`) whose `finish` must be called (`src/primitives/stream.rs:237`), `Decryptor::new(R)` (`src/protocol.rs:226`), `Decryptor::is_scrypt` (`:194`), `Decryptor::decrypt(identities)` (`:241`), `x25519::Identity::generate` (`src/native/x25519.rs:69`), `to_public` (`:88`), `to_string -> SecretString` (`:75`), `scrypt::Recipient::set_work_factor` (`src/native/scrypt.rs:131`), `scrypt::Identity::set_max_work_factor` (`:211`); one-shot `age::encrypt` and `age::decrypt` (`src/simple.rs:18`, `:61`).
29. The root key's text form is Bech32 with prefix `AGE-SECRET-KEY-` (upper case), and its recipient is Bech32 with prefix `age` (`R:age-0.12.1/src/native/x25519.rs:24-25`).

## 5. Trial [04] on SeaweedFS (run 2026-11-24)

30. Container `zirbana-trial-bucket-seaweed` from the pin `chrislusf/seaweedfs:4.55@sha256:7ca46aeae2f2…42b9` (`crates/catalog/src/seaweedfs.pin:1` at HEAD) under decision [265]'s flags and [266]'s variables, published on `127.0.0.1:18333`. Client: `W:trial/src/main.rs`, `rusty-s3` 0.12.0 at `aws-lc-rs`, `xml` over `hyper` 1.13 `client::conn::http1`, path style.
31. `CreateBucket` 200.
32. Race: twenty rounds of two concurrent `PUT` of one key, each with `If-None-Match: *` signed: every round answered one 200 and one 412 `PreconditionFailed`, and `GET` returned the winner's body (writer A 16, writer B 4). A later third `PUT` with `If-None-Match: *` answered 412. The same `PUT` with the header sent unsigned also answered 412.
33. `PUT` v1 200 (ETag `"6654c7…"`), `PUT` v2 200 (`"1b2676…"`), then `PUT` with `If-Match` of v1's ETag 412, with v2's ETag 200; `GET` returned the last body.
34. `DELETE` with a stale `If-Match` 412 (`HEAD` after 200), with the current ETag 204 (`HEAD` after 404), and with an unknown ETag on an existing key 412.
35. `ListObjectsV2` with prefix `units/u1` 200, parsed by `parse_response`: eleven keys `units/u1.lock`, `units/u10.lock` … `units/u19.lock`, size 8 each.
36. IAM through `rusty_s3::signing::sign` (scope service `s3`), a presigned `POST /` with a form body: `CreateUser` 200, `ListUsers` 200, `DeleteUser` 200; a changed signature answered 403 `SignatureDoesNotMatch`; no signature answered 400 `InvalidParameterValue` (`W:trial/src/bin/iamurl.rs`). SeaweedFS 4.55 thus accepts IAM calls signed with the `s3` service; AWS IAM proper would not.

## 6. Vendors (their own pages, read 2026-11-24)

37. Cloudflare R2: `PutObject` and `CompleteMultipartUpload` accept `If-Match`, `If-None-Match`, `If-Modified-Since`, `If-Unmodified-Since`, "evaluated atomically against the committed bucket state", at most one `If-None-Match: *` create succeeds, failure is 412 `PreconditionFailed` (409 under a bucket lock rule). `DeleteObject` lists no conditional header (https://developers.cloudflare.com/r2/api/s3/api/, https://developers.cloudflare.com/r2/api/s3/conditional-operations/).
38. Backblaze B2: the `PutObject` reference lists fifteen request headers and neither `If-None-Match` nor `If-Match` (https://www.backblaze.com/apidocs/s3-put-object); `DeleteObject` lists no request header (https://www.backblaze.com/apidocs/s3-delete-object, marked stale); the compatibility page names no conditional write (https://www.backblaze.com/docs/cloud-storage-s3-compatible-api, dated 2025-12-10). Third parties report 501 `NotImplemented` to `If-None-Match: *` (ClickHouse issue #127483).
39. Hetzner Object Storage: "Notable exceptions" lists "Conditional PUT/DELETE operations on versioned Buckets" as not supported, and states nothing on unversioned buckets (https://docs.hetzner.com/storage/object-storage/supported-actions/, last change 2024-09-23).

## 7. pgBackRest to an S3 repository on SeaweedFS

40. Newest release 2.60.1, 2026-11-16 (GitHub releases). Options: `repo1-type=s3` (`build/config.yaml:1678-1688` at `release/2.60.1`), `repo1-s3-bucket`, `repo1-s3-endpoint`, `repo1-s3-region`, `repo1-s3-key`, `repo1-s3-key-secret` (`:2388-2448`), `repo1-s3-uri-style=path` (`:2495-2506`, default `host`), `repo1-storage-verify-tls` (`:2146-2162`, default true), `repo1-storage-host`/`-port` (`:2184-2210`).
41. The endpoint's scheme picks the transport: `repo1-s3-endpoint=http://host:port` connects in plain HTTP, `https` is the default (`src/storage/s3/helper.c:34-38`, `src/storage/s3/storage.c:1418-1423`), so no TLS or `verify-tls` is needed for a local SeaweedFS.
42. Run: `postgres:19` with PGDG's `pgbackrest` 2.60.1-1.pgdg13+1 installed in the container (the image already holds the `trixie-pgdg main 19` source), `archive_mode=on`, and the options of rows 40-41 with `repo1-s3-endpoint=http://seaweed:8333`, `repo1-s3-uri-style=path`, `repo1-s3-region=us-east-1`: `stanza-create`, `check` (WAL archived), a full backup, `expire`, and `verify` completed, `info` showed status ok, and `ListObjectsV2` showed `main/backup/main/20261124-235347F/…` in the bucket.

## 8. Unverified

43. B2's live answer to `If-None-Match: *` and `If-Match` today: settled by two `PUT`s with `--if-none-match '*'` against a B2 bucket.
44. Hetzner's live answer on an unversioned bucket, and R2's to `DELETE` with `If-Match`: one run each.
45. The four bucket option calls of decision [464] (`?policy`, `?cors`, `?lifecycle`, `?versioning`) through `rusty_s3::signing::sign`: not run; AWS asks a `Content-MD5` or checksum header on `PutBucketCors` and `PutBucketLifecycleConfiguration`, which would be a signed header.
46. A presigned `PUT` with a signed `if-none-match` against R2 or AWS: run against SeaweedFS alone.
47. Every container, network, and anonymous volume named `zirbana-trial-bucket-*` was removed; the images used (`chrislusf/seaweedfs:4.55`, `postgres:19`) were held before and stay.
