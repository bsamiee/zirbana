BASE: `a014a774` (HEAD)

**Files**
- `crates/drivers/src/secrets.rs`: one Doppler download. **change**
- `crates/resolver/src/secrets.rs`: what a named environment wants from the store. **change**
- `crates/planner/src/secrets.rs`: what the answer lacks. **keep**. Moving it into the resolver breaks STANDARD [02].08, and it holds no hand-rolled step.
- `crates/types/src/refusal.rs` (`Secret`, `Subject::Config`): **keep**. `Itertools::format_with` would add a dependency row to `types` for two separators.
- `crates/cli/src/commands/plan.rs`: **keep**.
- `crates/cli/src/main.rs`: **change**
- `crates/providers/src/{backblaze,cloudflare,digitalocean,github,tailscale}.rs`: credential sets. **change** for cloudflare only.
- `tests/src/secrets.rs`: **keep**, after the F2 rows change.
- `crates/cli/tests/plan.rs`: **change**
- `live-tests/tests/plan_reads_the_secret_store.rs`: **change**

**Findings**

F1 `fault`, at `resolver/src/secrets.rs:28-42` and `document/src/app.rs:313,330-357`.
- An app setting `rootKey: secret()` turns into `ZIRBANA_ROOT_KEY` through `variable` (heck), and `machineWebKey` turns into `ZIRBANA_MACHINE_WEB_KEY`. Those are the store entries for the engine's root key and machine `web`'s SSH key.
- Nothing refuses this. The fold names the app as the first reader, and S13 would hand that app the root key.
- SHAPE 03.6 says "two names that yield one variable fail at check", but the check at `app.rs:336` looks within one app only.
- Change:
  - Move the engine's names into `document` beside `variable`: `pub fn machine_key(name: &Name) -> String { format!("ZIRBANA_MACHINE_{}_KEY", AsShoutySnakeCase(name.as_ref())) }` and `pub const ROOT_KEY: &str = "ZIRBANA_ROOT_KEY";`. The resolver reads both.
  - The document check refuses each `Setting::Secret` whose `variable(key)` equals `ROOT_KEY` or `machine_key` of any `Capacity::Ssh` machine. It raises `Refusal::Duplicate { subject: Subject::Variable { app, name }, by: {owner(key), machine or Subject::Account} }`.

F2 `fault` + `decision`, at `providers/src/cloudflare.rs` (`CREDENTIAL`) and `resolver/src/secrets.rs:25,47`.
- An R2 store or R2 form is satisfied by `CLOUDFLARE_API_KEY` with `CLOUDFLARE_EMAIL`, or by `CLOUDFLARE_API_USER_SERVICE_KEY`.
- But `store::bucket::r2` (working tree `crates/store/src/bucket.rs:141-172`) derives its S3 key from "Cloudflare's API token alone", and decision [187] reads the account "their token reaches".
- So the plan passes and the store can never be reached, which breaks [577]'s reason ("a plan refuses what apply would lack").
- Change: `pub const CREDENTIAL: &[&[&str]] = &[&["CLOUDFLARE_API_TOKEN"]];`. The Cloudflare strings in rows `every_vendor_with_nothing_held`, `every_vendor_by_its_second_set`, `sets_each_short_of_one` and `a_form_an_instance_takes` change with it.
- Text to append to [192]: "Cloudflare's credential is `CLOUDFLARE_API_TOKEN` alone, since an R2 key derives from a token and decision [187] reads the account a token reaches."
- Caveat: `bucket.rs` is uncommitted (S1 in flight).

F3 `fault`, at `drivers/src/secrets.rs:57` and `main.rs:280`.
- A `DOPPLER_TOKEN` holding a byte `HeaderValue` refuses goes through `hyper::http::Error` into `Http` and exits 70 (`Software`), without naming the variable. It is the user's config, not internal software.
- Change:
  - Add the variant `#[error("`DOPPLER_TOKEN` is no header value, where it reads the config `{config}` of Doppler's project `{project}`")] Header { project: String, config: Name, source: InvalidHeaderValue }`.
  - Use `.map_err(|source| Unread::Header { .. })` and map it to `Self::Config`.

F4 `reduction`, at `main.rs:66-67,309`.
- clap_builder 4.6.10 `value_parser.rs:2531` accepts any `From<String> + Clone + Send + Sync` type, and `SecretString` is all of these (secrecy `lib.rs:216,228`).
- Change: declare the field as `doppler_token: Option<SecretString>` and pass `doppler_token.as_ref()`. `.map(SecretString::from)` goes, and the token never lives as a plain `String`.

F5 `reduction`, at `resolver/src/secrets.rs:23-26,45-50`.
- The `bucket` closure repeats `parts.rs:83-86` (Bucket → `zirbana_types::Form`), and the `forms` match restates the same vendor-to-credential map.
- Change: lift parts' closure into `impl From<&Bucket> for zirbana_types::Form` in `document`. Then one closure `|form| match form { Form::Backblaze => backblaze::CREDENTIAL, Form::Cloudflare => cloudflare::CREDENTIAL }` serves store, backup and instances, and parts reads the `From` impl.

F6 `reduction`, at `drivers/src/secrets.rs:65-68`.
- `serde_path_to_error` decodes the refusal body, then the error is discarded, path included.
- Change: `serde_json::from_slice::<Reasons>(&body).map_or_else(|_| String::from_utf8_lossy(&body).into_owned(), |Reasons { messages }| messages.join("; "))`.

F7 `structure`, at `drivers/src/secrets.rs:30-39`.
- `Request`, `Body` and `Io` are transparent, so a failed connect prints "client error (Connect)" with no Doppler, project or config.
- Change: give each of them `project` and `config`, mapped by `map_err` as the skill's boundary rule states.
- `Query` cannot fail for `&str` pairs. `form_urlencoded` 1.2.3, already in the lockfile, has an infallible `Serializer::finish`, so the variant and its exit arm can go for one dependency row.

F8 `cost`/`reduction`, at `drivers/src/secrets.rs:59-60` against `fetch.rs:59-60`. The same client is built twice in one crate. Change: one `pub(crate) fn https()` in `fetch.rs` returning the `Client`, used by both.

F9 `fault` (tests), at `crates/cli/tests/plan.rs`.
- The JSON case of decision [490] now asserts the token refusal, so no test renders `Plan::Placed` as JSON.
- Change: the live case also runs `plan production --json` while every secret is held, expecting `{"placed":[{"thing":"container","name":"search","on":"web"}]}`.
- In the same case, `lacking` should assert the whole stderr rather than `starts_with` and `ends_with`.

**Depth, decision by decision**
- [191]: whole.
- [192]: sets whole; passing a set to `tofu` is absent (S4's); F2 is partial.
- [335]: absent. No `up` or `exec` exists, though S2's row lists it.
- [577]: whole except "first reader", which F1 breaks. No test catches a change to "an empty value counts as held".

**Change plan for F1**
1. Add `ROOT_KEY` and `machine_key` to `document/src/app.rs`.
2. The resolver calls them.
3. Add the cross-app and environment check in `document`.
4. Add one row in `tests/src/document.rs`. Without the check it shows no refusal; with it, it refuses `portfolio.rootKey`.

**Consumer sets**
- {document app check, `resolver::secrets`, tests}: F1, F5.
- {providers cloudflare, `tests/src/secrets.rs`}: F2.
- {drivers secrets and fetch, cli `main`, cli tests, live case}: F3, F4, F6, F7, F8, F9.

**What changed:** no file; this was a review. **Breaks:** none run.

**Decisions:**
- [192] amended as F2 states.
- New text for SHAPE 03.6: "A `secret()` whose variable is the root key or an owned machine's key fails at check."

**Spec lines the code contradicts:**
- `resolver/src/secrets.rs:24,46`, together with the B2 stores in the test fixtures (`tests/src/secrets.rs:50,94`, live `:72`), hold a B2 store and form that [556] refuses.
- `docs/STANDARD.md:113` (row [49]) says `serde_urlencoded` is used only in `live-tests`, but `drivers` uses it (`docker.rs:154`, `secrets.rs:56`).
- `docs/STANDARD.md:103` (row [39]) names helper fetches alone, and now also covers the Doppler read.

Unverified:
- F1: no refusal occurs. Settle it with `tests/src/secrets.rs` `OWNED` plus `"rootKey": "secret"`, run through `check.sh review-07-secrets -p zirbana-tests`.
- F2: Cloudflare's global key cannot sign R2 SigV4. This rests on Cloudflare's R2 token docs, not a run.
