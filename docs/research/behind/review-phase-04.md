BASE: a1067f4

> Note: `write_file` to `SCRATCH/agents/review-0344219/report.md` is blocked by the session's read-only deny rule, so the complete report is returned here.

## 1. Target Files (`0344219^..0344219`)

- `crates/catalog/src/lib.rs`: Category interfaces, member pins, ports, and `machine` form table — `change` (F1, F2, F5, F10).
- `crates/catalog/src/object_storage/seaweedfs.rs`: SeaweedFS `machine` form sharing `pub(crate) const S3 = 8333` with `ports` — `keep` (deriving ports by calling `seaweedfs::machine` with dummy secrets fails because `machine` is non-`const`, allocates a `Server`, and requires a populated secrets map).
- `crates/catalog/src/relational_database/postgres.rs`: PostgreSQL/PgBouncer `machine` form sharing `pub(crate) const PORTS = [5432, 6432]` with `ports` — `keep` (deriving ports from `postgres::machine` fails for the same non-`const`/secrets/INI-formatting counterfactual).
- `crates/catalog/src/traefik.pin`: Pinned Traefik v3.8.0 image digest — `change` (F9).
- `crates/catalog/src/valkey.rs`: Shared Valkey `machine` form and `pub(crate) const PORT = 6379` — `change` (`PORT` sharing holds under the same counterfactual as `seaweedfs.rs`, but line 1 doc omits `key-value`, F10).
- `crates/planner/src/plan.rs`: Text and JSON rendering of `Plan::Local` and `Plan::Placed` — `change` (F5).
- `crates/resolver/src/environment.rs`: Top-level placement orchestrator for a named environment — `change` (F1, F4, F10).
- `crates/resolver/src/lib.rs`: Public resolver surface and category/member/queue helpers — `change` (F7, F10).
- `crates/resolver/src/parts.rs`: Share derivation, instance landing, form choice, and host-port collision detection — `change` (F1, F4, F6, F7, F8, F10).
- `crates/resolver/src/processes.rs`: Process placement, replica spreading, route derivation, and reverse-proxy derivation — `change` (F3, F4, F7, F8, F10).
- `crates/types/src/refusal.rs`: Typed `Refusal`, `Subject`, `Field`, `By`, and `Rule` vocabulary — `change` (F6, F10).
- `docs/STANDARD.md`: Phase progress row `[04]` and open rows `[165]`, `[191]`, `[192]` — `change` (F1, F4, F6).
- `tests/src/catalog.rs`: Catalog pins, majors, ports, and `local` share resolution tests — `change` (F1, F2).
- `tests/src/placement.rs`: Named-environment placement, replicas, proxy, and port-collision tests — `change` (F1, F3, F4, F8).
- `tests/src/plan.rs`: `Plan::Local` and `Plan::Placed` formatting and JSON tests — `change` (F5).
- `tests/src/snapshots/metrics.snap`: Workspace syntax-tree census snapshot — `change` (F10; regenerate via `INSTA_UPDATE=always` after fixes).

## 2. Findings

### `F1` — `fault` — `crates/resolver/src/environment.rs:73-75`, `crates/resolver/src/parts.rs:124-139`, `crates/catalog/src/lib.rs:102-110`

`collided` runs before `proxies(...)` (`environment.rs:73,75`), gates every instance on `shares.iter().any(...)` (`parts.rs:131`), and yields an empty subject list when `id` is `None` and `shares` is empty (`parts.rs:132`), so Traefik's ports 80 and 443 (`catalog/src/lib.rs:108`) never enter the collision map against decision `[528]` (`docs/DESIGN.md:1759`, *"a proxy instance's 80 and 443 among them"*), leaving `ports(Member::Traefik)` dead in production, while `ports(Member::Rustfs)` returns `&[]` (`catalog/src/lib.rs:107`) despite `resolver` accepting `members: ["rustfs"]` (`parts.rs:154`), letting two cross-machine RustFS instances collide silently on port 9000 (`regctl image config ghcr.io/rustfs/rustfs:1.0.6@sha256:ee717072290bec9b11abfc0365f8310b00df1cd9b3639943edae47bdef05044a --platform linux/amd64` reports `ExposedPorts: {"9000/tcp": {}, "9001/tcp": {}}`).

- **Proof / break**: Add `members: ["rustfs"]` with two `bucket` instances on `machine:box` read from `machine:web` to `tests/src/placement.rs:459-515` -> returns `Ok` instead of `Duplicate(Port(9000))`; replacing `Member::Traefik => const { &[NonZero::new(80).unwrap(), NonZero::new(443).unwrap()] }` with `&[]` breaks zero resolver tests.
- **Removes / adds**: Removes the dead production arm for `Member::Traefik` and silent RustFS omission; registers reverse-proxy ports 80/443 (named by the routes landing on that machine, matching `DESIGN.md:303`) and RustFS's S3 port `9000`, keeping `unjoined` (`environment.rs:66-72`) ahead of `proxies` so isolated routed containers do not spuriously require a private network.

```rust
// crates/catalog/src/lib.rs:107
Member::Rustfs => const { &[NonZero::new(9000).unwrap()] },
```
```rust
// crates/resolver/src/environment.rs:73-75
let instances = iter::chain(instances, proxies(environment, &routes, &processes, &containers)).collect::<Vec<_>>();
let collided = collided(&instances, &processes, &here, &routes, &containers);
let refused = broken.chain(kept).chain(requested).chain(placing).chain(running).chain(unjoined).chain(collided).collect();
```
```rust
// crates/resolver/src/parts.rs:124-139 (import `Container, Route, Target` from `zirbana_document`;
// if landed without F4, replace `instance.placed.form.machine()?` with `match &instance.placed.form { Form::Machine { member, on, keep: _ } => (*member, on), Form::Vendor(_) => return None }`)
pub(crate) fn collided(
    instances: &[Instance<Placed>],
    processes: &[Run],
    here: &[&App],
    routes: &[Route],
    containers: &[Container<Keep, Id<{ Kind::Machine }>>],
) -> impl Iterator<Item = Refusal> {
    let reads = |owner: &Owner, run: &Run| match owner {
        Owner::App { app, key: _ } => run.process.app == *app,
        Owner::Backend { name } => here.iter().any(|app| app.id == run.process.app && passes(app, name)),
    };
    let held = instances.iter().filter_map(|instance| {
        let (member, on) = instance.placed.form.machine()?;
        let active = instance.category == Category::ReverseProxy
            || instance.shares.iter().any(|share| processes.iter().any(|run| reads(&share.owner, run) && run.on.iter().any(|(machine, _)| machine != on)));
        active.then(|| ports(member).iter().map(move |port| ((on, *port), [instance])))
    });
    let routed_on = |machine: &Id<{ Kind::Machine }>| {
        routes.iter().filter(move |route| match &route.target {
            Target::Process(target) => processes.iter().any(|run| run.process == *target && run.on.contains_key(machine)),
            Target::Container(target) => containers.iter().any(|container| container.id == *target && container.on == *machine),
        })
    };
    grouped::<_, _, Vec<_>>(held.flatten()).into_iter().filter(|(_, holders)| holders.len() > 1).filter_map(move |((on, port), holders)| {
        let by = holders
            .into_iter()
            .flat_map(|instance| match (&instance.placed.id, instance.category) {
                (Some(id), _) => vec![Subject::from(id)],
                (None, Category::ReverseProxy) => routed_on(on).map(Subject::from).collect(),
                (None, _) => instance.shares.iter().map(|share| Subject::Owner(share.owner.clone())).collect(),
            })
            .collect();
        NEBTreeSet::try_from_set(by).map(|by| Refusal::Duplicate { subject: Subject::Port(port), by })
    })
}
```
(Caveat: no second catalog member uses port 80/443 yet; once decision `[533]` adds cross-machine `Request::Process`, `collided` must also insert any cross-machine-read process's `(machine, port)` into the same map.)

### `F2` — `fault` — `crates/catalog/src/lib.rs:117-122`, `tests/src/catalog.rs:129-148`

`major(Member::Traefik)` fails with `Err(ParseIntError { kind: InvalidDigit })` because `traefik.pin` uses tag `v3.8.0` and `major` parses `"v3"` without stripping a leading `'v'`, forcing `tests/src/catalog.rs:140-148` to bypass `major` in a separate test instead of joining the parameterized table at `:129-138`.

- **Proof / break**: Add `#[case::traefik(Member::Traefik, "ghcr.io/traefik/traefik", 3)]` to `member_runs_its_projects_image_by_digest_at_the_major_its_tag_names` (`tests/src/catalog.rs:129-138`) -> fails with `Err(ParseIntError { kind: InvalidDigit })`.
- **Removes / adds**: Deletes `reverse_proxy_runs_traefiks_own_image_by_digest` (`tests/src/catalog.rs:140-148`) and makes `major` total over `v`-prefixed and bare semver tags alike.

```rust
// crates/catalog/src/lib.rs:117-122
pub fn major(member: Member) -> Result<NonZero<u16>, ParseIntError> {
    let pin = image(member);
    let reference = pin.split_once('@').map_or(pin, |(reference, _)| reference);
    let tag = reference.rsplit_once(':').map_or(reference, |(_, tag)| tag);
    let version = tag.strip_prefix('v').unwrap_or(tag);
    version.split_once('.').map_or(version, |(major, _)| major).parse()
}
```

### `F3` — `fault` — `crates/resolver/src/processes.rs:20-24,72-88`

When `replicas < placed.len()`, `processes.rs:87` drops the `Run` (`spread.flatten()` is `None`), whereas `By::Routed` and `By::Supervisor(Docker)` keep it; because `unjoined` (`environment.rs:70`) and `collided` (`environment.rs:73`) read `processes`, `By::Fewer` silently suppresses both `By::NoNetwork` and `Refusal::Duplicate(Subject::Port)` in the same pass, while `Run.on` uses `BTreeMap` instead of `nonempty_collections::NEBTreeMap` (`nonempty-collections-1.4.0/src/btree_map.rs:58`) and `processes.rs:79-81` divides by a plain `u16` (`rust:coding` `numerics.md:8`) and allocates partial map entries before failing at index `more`.

- **Proof / break**: Place `portfolio.work` (default `replicas: 1`) on `web` and `box` with no `account.network` -> `placed()` returns only `[By::Fewer]` and drops `By::NoNetwork`, whereas setting `"replicas": 2` on the same two machines returns `[By::NoNetwork]`.
- **Removes / adds**: Removes silent refusal suppression, empty-map representability on `Run.on`, plain-integer division panic path, and wasted partial allocations; uses `NEBTreeMap` (`FromNonEmptyIterator` at `nonempty-collections-1.4.0/src/btree_map.rs:440`, `NonEmptyIterator::enumerate` at `iter.rs:282`, `NEBTreeMap::iter` at `btree_map.rs:102`, `NEBTreeMap::keys` implementing `IntoIterator` at `btree_map.rs:532`) and O(1) `By::Fewer` detection.

```rust
// crates/resolver/src/processes.rs:20-24
// Import `IntoNonEmptyIterator as _, NEBTreeMap, NEBTreeSet, NonEmptyIterator as _` from `nonempty_collections`.
#[derive(Debug, PartialEq, Eq)]
pub struct Run {
    pub process: ProcessReference,
    pub on: NEBTreeMap<Id<{ Kind::Machine }>, NonZero<u16>>,
    pub keep: Keep,
}

// crates/resolver/src/processes.rs:73-88
let placed = NEBTreeSet::try_from_set(environment.place.iter().filter(|row| row.process == reference).map(|row| row.machine.clone()).collect());
let on = match placed {
    Some(placed) => Ok(placed),
    None => machine(None).map(NEBTreeSet::new),
};
let (on, unplaced) = on.map_or_else(|fault| (None, fault), |on| (Some(on), None));
let reached = on.as_ref().is_some_and(|on| on.len().get() > 1) && routes.iter().any(|route| matches!(&route.target, Target::Process(target) if *target == reference));
let (counts, fewer) = match on {
    None => (None, None),
    Some(on) => {
        let divided = u16::try_from(on.len().get()).ok().and_then(NonZero::new).and_then(|count| {
            let each = NonZero::new(replicas.get() / count)?;
            Some((each, usize::from(replicas.get() % count)))
        });
        match divided {
            Some((each, more)) => (Some(on.into_nonempty_iter().enumerate().map(|(index, at)| (at, each.saturating_add(u16::from(index < more)))).collect()), None),
            // Keep placed machines on `Run` so `unjoined` and `collided` still fire; `refused` is non-empty so `Placement` never returns.
            None => (Some(on.into_nonempty_iter().map(|at| (at, NonZero::<u16>::MIN)).collect()), Some((Field::Replicas, By::Fewer))),
        }
    }
};
let faults = unhonored_by(Docker, &keep, port).chain(reached.then_some((Field::Place, By::Routed))).chain(unplaced).chain(fewer);
let subject = Subject::Process(reference.clone());
let refused = faults.map(|(field, by)| Refusal::Unhonored { subject: subject.clone(), field, by }).collect();
(counts.map(|on| Run { process: reference, on, keep }), refused)
```

### `F4` — `fault` — `crates/resolver/src/processes.rs:95-105`, `crates/resolver/src/parts.rs:59-62`, `tests/src/placement.rs:443`

`proxies(...)` emits the exact same `Form::Machine { member: Member::Traefik, on, keep }` under `hosting: 'vendor'` as under `hosting: 'self'`, discarding the hosted-proxy state of decision `[530]` (`docs/DESIGN.md:1761`, *"changes each record and the instance's certificate source alone"*) because `Placement` carries no `hosting`, and hardcodes `interface(Category::ReverseProxy).instance` instead of reading `environment.members`, blocking `nginx` (decision `[13]`, `docs/BRIEF.md:247`).

- **Proof / break**: Compare `placed` output for `hosting: "self"` vs `hosting: "vendor"` in `tests/src/placement.rs:443` -> identical `Placement` values, leaving Phase 07's planner unable to choose proxied DNS records and hosted certificates without re-running form choice.
- **Removes / adds**: Replaces hardcoded member selection and lost hosted state with `Form::Proxied` (keeping `Form::Machine` free of a boolean every non-proxy part ignores, per `rust:coding` `[03.1]`) and `environment.members` lookup.

```rust
// crates/resolver/src/parts.rs:59-62
#[derive(Debug, PartialEq, Eq)]
pub enum Form {
    Machine { member: Member, on: Id<{ Kind::Machine }>, keep: Keep },
    /// Reverse proxy kept on its machine behind the account's DNS vendor proxying each route record (decision 530).
    Proxied { member: Member, on: Id<{ Kind::Machine }>, keep: Keep },
    Vendor(zirbana_document::Form),
}

impl Form {
    pub(crate) const fn machine(&self) -> Option<(Member, &Id<{ Kind::Machine }>)> {
        match self {
            Self::Machine { member, on, keep: _ } | Self::Proxied { member, on, keep: _ } => Some((*member, on)),
            Self::Vendor(_) => None,
        }
    }
}

// crates/resolver/src/processes.rs:95-105
pub(crate) fn proxies(
    environment: &Environment,
    routes: &[Route],
    processes: &[Run],
    containers: &[Container<Keep, Id<{ Kind::Machine }>>],
) -> impl Iterator<Item = Instance<Placed>> {
    let reached = processes.iter().filter(|run| routes.iter().any(|route| matches!(&route.target, Target::Process(target) if *target == run.process))).flat_map(|run| run.on.keys());
    let hosted = containers.iter().filter(|container| routes.iter().any(|route| matches!(&route.target, Target::Container(target) if *target == container.id))).map(|container| &container.on);
    let landed = reached.chain(hosted).cloned().collect::<BTreeSet<_>>();
    let (category, member) = environment
        .members
        .iter()
        .map(|stated| crate::membered(*stated))
        .find(|(of, _)| *of == Category::ReverseProxy)
        .unwrap_or_else(|| interface(Category::ReverseProxy).instance);
    let proxied = environment.hosting == Some(zirbana_document::Hosting::Vendor);
    landed.into_iter().map(move |on| {
        let keep = keep(zirbana_types::Keep::default(), Start::Boot, Restart::Always);
        let form = if proxied { Form::Proxied { member, on, keep } } else { Form::Machine { member, on, keep } };
        Instance { category, shares: Vec::new(), placed: Placed { id: None, form } }
    })
}
```
(Caveat: open row `[165]` leaves the certificate source behind a proxied record unsettled until a live `proxied: true` trial; `Form::Proxied` represents the resolved hosting state without prejudging ACME vs Origin CA.)

### `F5` — `fault` — `crates/planner/src/plan.rs:75,106-115,165-187`, `tests/src/plan.rs:231-269`

`Plan::Placed` has three faults exposed by `0344219`: (1) `:181` changed `on.iter()` to `on.keys()`, discarding `Run.on`'s replica counts so `replicas: 3` across `box` (2) and `web` (1) prints identically to `1, 1`; (2) `:185` sorts only by `(one.thing, &one.name)`, leaving multi-machine derived reverse proxies (`(Thing::Instance, "reverse-proxy")` on `box` and `web`) tied in unspecified resolver order against `:183` and `STANDARD.md` section 02 rule `[11]`; (3) `:171` prints category slugs (`reverse-proxy`, `object-storage`) instead of decision `[270]`'s derived names (`traefik`, `seaweedfs`), while `:165` discards `routes: _` (`product.md` F3/F7).

- **Proof / break**: Format `Plan::Placed` for `production_placed()` (`tests/src/placement.rs:146`, where `portfolio.work` has `replicas: 2` on `box` and routes land on both `box` and `web`) -> `portfolio.work: on box` hides `2` replicas, and reversing `instances` order swaps the two `instance reverse-proxy` lines.
- **Removes / adds**: Adds `PartialEq, Eq, PartialOrd, Ord` on `Act` (`plan.rs:75`) and `Said` (`:106`), renders non-unit replica counts per machine, and breaks equal-`(thing, name)` ties deterministically on `said` (see Plan B for `derived_name` and `Thing::Route`).

```rust
// crates/planner/src/plan.rs:75,106-115
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, derive_more::Display)]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
enum Act { /* unchanged */ }

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, derive_more::Display)]
#[serde(rename_all = "lowercase")]
enum Said<'plan> {
    #[display("{_0}")]
    Change(Act),
    #[display("on {}", _0.iter().format(", "))]
    On(Vec<Cow<'plan, str>>),
    #[display("at {_0}")]
    At(String),
}

// crates/planner/src/plan.rs:172-186 (within `Self::Placed`)
let said = match form {
    Form::Machine { member: _, on, keep: _ } | Form::Proxied { member: _, on, keep: _ } => Said::On(vec![Cow::Borrowed(on.name.as_ref())]),
    Form::Vendor(vendor) => Said::At(vendor.to_string()),
};
// Processes:
let spread = |(machine, count): (&Id<{ Kind::Machine }>, &NonZero<u16>)| match count.get() {
    1 => Cow::Borrowed(machine.name.as_ref()),
    many => Cow::Owned(format!("{} ({many})", machine.name)),
};
let processes = processes.iter().map(|Run { process, on, keep: _ }| Row {
    thing: Thing::Process,
    name: Cow::Owned(format!("{}.{}", process.app.name, process.process)),
    said: Said::On(on.iter().map(spread).collect()),
});
let mut placed = containers.chain(daemons).chain(instances).chain(processes).collect::<Vec<_>>();
placed.sort_by(|one, other| (one.thing, &one.name, &one.said).cmp(&(other.thing, &other.name, &other.said)));
```

### `F6` — `depth` — Decision `[531]` and Open Rows `[191]`–`[192]` Absent (`crates/resolver/src/parts.rs:42,102-105,211`, `crates/types/src/refusal.rs:89-207`, `crates/document/src/app.rs:127-137`)

`0344219` removed `replicas` from open row `[192]` while leaving decision `[531]` (`docs/DESIGN.md:1762`) absent: `ShareKind::Bucket` drops `Objects` (`parts.rs:42,211`), `Field` lacks `Public`/`Cors`/`Expire`/`Versions` (`refusal.rs:89-158`), `By::Hosted` names no form (`refusal.rs:195-196`, because `Form` lives in `document` rather than `types`), and `Objects` carries no `x-zirbana.forms` schema role (`app.rs:127-137`, open row `[191]`).

- **Proof / break**: Plan `forms: ["cloudflare.r2"]` with `bucket({ public: true, versions: true })` -> returns `Ok` instead of refusing `public` and `versions` by `cloudflare.r2`.
- **Removes / adds**: Replaces silent drop of `Objects` with exhaustive `const fn holds(form: Form)` driving both `x-zirbana.forms` and `resolver` refusals (`docs/research/behind/open-rows-8.md` §04), executed in Plan A.
- **Caveat (`open-rows-8.md:112-116`, `BRIEF.md` `[70]`)**: R2 exposes public buckets via Cloudflare's custom-domain API (not S3 `PutBucketPolicy`), and refusing `public`/`versions` on the app row forces app-file edits when moving a bucket to `cloudflare.r2()`.

### `F7` — `depth` — `product.md` F2 & F6 Contract Gaps Still Open in Edited Files (`crates/resolver/src/{lib,parts,processes}.rs`, `crates/resolver/Cargo.toml`)

Inside the files `0344219` edited, four join gaps from `docs/research/behind/product.md` F2 and F6 remain open: (1) `Run` (`processes.rs:20-24`) reads `process.port` at `:68` then discards both `port` and `entry`; (2) `ShareKind` (`parts.rs:37-47`) drops `Postgres.structure`, `Objects`, and `Queue.retention` and conflates `Cache`/`KeyValue` into `ShareKind::Prefix`; (3) `crates/resolver/src/lib.rs:50-62` hand-maps `membered()`/`offered()` while `crates/resolver/Cargo.toml` omits `zirbana-providers` against decision `[168]` (`docs/DESIGN.md:1399`) and `docs/ARCHITECTURE.md:470`; (4) `parts.rs:85-86` reads only 4 of 7 vendor slots (`store`, `zones`, `backup`, `forms`), omitting `account.repository`, `account.network`, `account.secrets`, and `environments[*].machines` against decision `[170]` (`docs/DESIGN.md:1401`), and `parts.rs:155-160` omits `Part::Kv` (`product.md` F1).

- **Proof / break**: `git grep zirbana-providers a1067f4 -- crates/resolver/Cargo.toml` is empty; `parts.rs:85-86` never reads `account.repository`, `account.network`, `account.secrets`, or `environments[*].machines`.
- **Change**: Executed in Plan B.

### `F8` — `decision` — `0344219` Creates Two `BRIEF.md` `[70]` Growth Walls Against `docs/research/coverage.md` (`crates/resolver/src/processes.rs:68,78-84`, `crates/resolver/src/parts.rs:124-139`)

Held against `docs/BRIEF.md` decisions `[69]`–`[72]` (`docs/BRIEF.md:303-306`) and the ten companies of `docs/research/coverage.md`, `0344219` hardens two growth walls where adding a second machine breaks valid definitions:
1. **Multi-Valkey host-port 6379 collision (`parts.rs:124-139`, decisions `[109]`, `[484]`, `[528]` vs `[70]`)**: Any app requesting two of `cache()`, `kv()`, `stream()` (as in `tests/fixtures/portfolio/document.json` and 9/10 companies of `coverage.md`) derives two or three `Member::Valkey` instances on fixed port `6379` (`catalog/src/lib.rs:105`). Splitting apps onto `machine:web` and stores onto `machine:box` fails planning on `Duplicate(Port(6379))` with no port field on `instance(...)` and no `Part::Kv` to relocate `kv`, forcing three separate machines for three Valkey servers.
2. **App-row `replicas` default 1 refused on two `place` rows (`processes.rs:68,78-84`, decision `[527]` vs `[70]`)**: Adding a second `place(work, box)` row in `production` fails `By::Fewer` until the consumer edits the shared app file to add `replicas: 2` — evidenced directly by `0344219`'s edit to `tests/src/placement.rs:353` — and raising `replicas: 3` on `app.ts` for `production` forces 3 copies onto `staging`'s single machine.

- **New decision text (amends `[527]` and `[528]`)**:
  - `[527]`: *"Move `replicas` from the app row to the environment (`place` / environment scale), or where unstated on an app row default it to one per placed machine so adding a second `place` row requires no app-file edit and refuses only an explicitly stated count below the machine count."*
  - `[528]`: *"Multiple self-hosted instances of one member on one machine reached from another machine either traverse a per-machine container subnet (`growth.md` §03.2) with no shared host port or receive distinct engine-allocated host ports, so a web/data two-machine split holding `cache`, `kv`, and `stream` Valkey instances on one data machine never collides on port 6379."*

### `F9` — `decision` — `crates/catalog/src/traefik.pin:1` vs Decision `[524]` (`docs/DESIGN.md:1755`)

`regctl image digest` on 2026-11-25 returns `sha256:cd3078e07dfe0c551b1df6fca2697c52f35da0a18c7bd81da4d3b1f012405098` for `ghcr.io/traefik/traefik:v3.8.0` (5 platforms, built 2026-11-23) against `sha256:00c9734983e74ae35a1fc18eaee9e9da13f3dde95c4e45b3b8c3b60e0dbd2d17` for both `docker.io/library/traefik:v3.8.0` and `public.ecr.aws/docker/library/traefik:v3.8.0` (`regctl manifest get` shows identical `linux/amd64` `2e288bd4...` and `linux/arm64` `080f52f1...`, plus `linux/riscv64` `45595d72...` built 2026-11-24T05:08:30Z), so an updater applying decision `[524]`'s exact index-digest rule (*"publishes the same index digest ... refuses a pin where they differ"*) refuses `traefik.pin`.

- **Change**: Either pin `public.ecr.aws/docker/library/traefik:v3.8.0@sha256:00c9734983e74ae35a1fc18eaee9e9da13f3dde95c4e45b3b8c3b60e0dbd2d17` (matches Docker Hub's index digest identically), or (recommended) amend decision `[524]` to compare `linux/amd64` and `linux/arm64` platform manifest digests rather than the outer index digest so GHCR stays first across async secondary-arch (`riscv64`) builds.

### `F10` — `cost` / `reduction` — `crates/resolver/src/{environment,parts,processes,lib}.rs`, `crates/catalog/src/{lib,valkey}.rs`, `crates/types/src/refusal.rs`, `tests/src/snapshots/metrics.snap`

Six allocations, dead passes, wide lines, and doc contradictions in the touched files:
1. `parts.rs:132-133` clones every `Subject` into a new `Vec` once per port (`2x` for Postgres) even with zero collisions and duplicates `parts.rs:98`; F1's rewrite groups `&Instance<Placed>` first and allocates `Subject`s only when `holders.len() > 1`.
2. `processes.rs:96-98` clones `run.process` and `container.id` inside `proxies` because `targeted` takes `Target` by value; F4's rewrite matches `&route.target` by reference (zero clones).
3. `processes.rs:46-63` allocates `ported: Vec<_>` per app when `zones.len() != 1`, and walks `derive(other)` + `grouped` for every other environment when `derived.is_empty()` (`clashes` is guaranteed empty).
4. `environment.rs:36-39` uses `&mut dyn Iterator<Item = Category>` instead of a nested generic `fn twice(mut categories: impl Iterator<Item = Category>) -> bool` (`rust:coding` `[01]`).
5. `0344219` increased `zirbana-resolver` `wide_lines` from `20` to `27` (`tests/src/snapshots/metrics.snap:150`, against `STANDARD.md:35,58`); wrapping the chains in F1/F3/F4/F10 brings `wide_lines` below `20`.
6. Stale doc comments: `catalog/src/lib.rs:25` calls `Category` *"a category an app requests a share of"* (contradicting `:36` `ReverseProxy`), `catalog/src/lib.rs:171` omits `Traefik` from members lacking a `machine` form, `catalog/src/valkey.rs:1` omits `key-value`, `resolver/src/parts.rs:43` (`ShareKind::Prefix`) omits `key-value`, and `types/src/refusal.rs:32` (`Subject`) omits `Port`.

```rust
// crates/resolver/src/processes.rs:46-64
let derive = |of: &Environment| {
    let [zone] = zones.as_slice() else { return Vec::new() };
    let derived = runs(apps, of).into_iter().filter_map(|app| {
        let mut ported = app.processes.iter().filter(|(_, process)| process.port.is_some());
        let (Some((name, _)), None) = (ported.next(), ported.next()) else { return None };
        Some(Route { zone: (*zone).clone(), target: Target::Process(ProcessReference { app: app.id.clone(), process: name.clone() }), subdomain: None, path: None })
    });
    derived.filter(|route| of.routes.iter().all(|stated| Subject::from(stated) != Subject::from(route))).collect::<Vec<_>>()
};
let derived = derive(environment);
let clashes = if derived.is_empty() {
    Vec::new()
} else {
    let record = |route: &Route| Subject::from(Row::Route { zone: route.zone.clone(), subdomain: route.subdomain.clone(), path: None });
    let others = environments.iter().filter(|other| other.id != environment.id).flat_map(|other| {
        let records = iter::chain(other.routes.iter().map(record), derive(other).iter().map(record)).collect::<BTreeSet<_>>();
        records.into_iter().map(|held| (held, [Subject::from(&other.id)]))
    });
    grouped::<_, _, Vec<_>>(derived.iter().map(|route| (record(route), [within.clone()])).chain(others))
        .into_iter()
        .filter(|(_, by)| by.len() > 1 && by.contains(&within))
        .filter_map(|(subject, by)| NEBTreeSet::try_from_set(by.into_iter().collect()).map(|by| Refusal::Duplicate { subject, by }))
        .collect()
};
```

### Decision-by-Decision Depth Matrix

| Decision / Spec | Standing | Gap & Completing Code |
| :--- | :--- | :--- |
| `[527]` Replicas total spread | **Partial** | Drops `Run` on `By::Fewer` hiding `NoNetwork`/`Duplicate(Port)` (F3); `Plan::Placed` drops counts (F5); app-row default 1 blocks growth (F8) |
| `[528]` One holder per host port | **Partial** | Proxy ports 80/443 unchecked and RustFS `&[]` (F1); cross-machine `Request::Process` waits on `[533]`; multi-Valkey 6379 collision wall (F8) |
| `[529]` Reverse proxy per routed machine | **Partial** | Hardcodes Traefik ignoring `environment.members` (F4); `Plan::Placed` has non-deterministic multi-proxy sort tie (F5) |
| `[530]` Hosted reverse proxy form | **Partial** | Resolver emits identical `Form::Machine` for `self` and `vendor` (F4); cert source stays open (open row `[165]`) |
| `[531]`, `[193]`, `[464]` R2 option refusal | **Absent** | `ShareKind::Bucket` drops `Objects`; no `x-zirbana.forms`, `Field::{Public..Versions}`, or `By::Hosted(Form)` (F6, Plan A) |
| `[13]` (`BRIEF.md`) Traefik + nginx | **Partial** | Traefik pin added (broken in `major`, F2; index digest mismatch, F9); `proxies` bypasses `members` for nginx (F4) |
| `[168]`, `[170]` Catalog/providers data & 7 slots | **Absent** | `resolver` hand-maps `membered`/`offered` without `zirbana-providers` and scans 4/7 vendor slots (F7, Plan B) |
| `[270]` Derived instance names | **Absent** | `Plan::Placed` prints category slugs instead of `traefik`/`seaweedfs`/`valkey-kv` (F5, Plan B) |
| `[484]` Kept KV instance | **Partial** | `ShareKind::Prefix` conflates `Cache`/`Kv` (F7); `document::Part` omits `Kv` (`product.md` F1) |
| `[524]` Alternate registry digest parity | **Partial** | `traefik.pin` GHCR index differs from Docker Hub/ECR Public by `riscv64` (F9) |
| `[69]`–`[72]` (`BRIEF.md`) No-edit growth | **Partial** | Multi-Valkey 6379 collision and app-row `replicas` default block 1->2 machine growth (F8, Plan C) |

## 3. Bounded Change Plans

### Plan A — Complete Decision `[531]` and Open Rows `[191]`–`[192]` (`F6`)
1. `crates/types/src/refusal.rs` & `crates/types/src/lib.rs`: move `Form` from `crates/document/src/account.rs` into `zirbana-types` (re-exported by `document`), add `Field::{Public, Cors, Expire, Versions}`, and parameterize `By::Hosted(Form)` (or add `By::Form(Form)` for option refusals so instance `on`/`keep`/`major` messages stay distinct).
2. `crates/document/src/app.rs`: define one exhaustive `pub const fn holds(form: Form) -> Held` and attach `#[schemars(extend("x-zirbana" = { "forms": ... }))]` on `Objects` fields from it (`open-rows-8.md` §04.2).
3. `crates/codegen/src/description.rs` & emitters: decode `x-zirbana.forms`, append supported-form doc lines, and run `cargo xtask generate`.
4. `crates/resolver/src/parts.rs`: change `ShareKind::Bucket` to `ShareKind::Bucket(Objects)` and, under `Form::Vendor(vendor)`, refuse every enabled `Objects` field where `!holds(vendor)` as `Refusal::Unhonored`.
5. `tests/src/placement.rs`: add cases for R2 refusing `public`/`versions` while accepting `cors`/`expire`, and B2 accepting all four.
6. **Check**: `.claude/tools/check.sh <name> -p zirbana-types -p zirbana-document -p zirbana-codegen -p zirbana-resolver -p zirbana-tests -- <paths>` plus `cargo xtask check`.

### Plan B — Close `product.md` F2, F3, F6, F7 Joins (`F5`, `F7`)
1. `crates/catalog/src/lib.rs`: add `pub const fn derived_name(category: Category, member: Member) -> &'static str` (decision `[270]`, including `valkey-kv` and `traefik`) and `member_category(Member)`.
2. `crates/providers/src/lib.rs` & `crates/resolver/Cargo.toml`: add `zirbana-providers.workspace = true` to `resolver`; expose `Vendor` + `offers(Vendor) -> &'static [Category]`; delete hand-written `membered`/`offered` in `crates/resolver/src/lib.rs`.
3. `crates/document/src/environment.rs` & `crates/resolver/src/parts.rs`: add `Part::Kv` (regenerate schema/builders) and `Document::vendors()` across all 7 slots (`repository`, `zones`, `network`, `secrets`, `store`, `backup`, `forms`, `machines`); preserve `Postgres.structure`, `Queue.retention`, `ShareKind::KeyValue` on `ShareKind`, and `entry`/`port` on `Run`.
4. `crates/planner/src/plan.rs`: read `derived_name` for derived instances and emit `Thing::Route` rows from `Placement.routes`.
5. **Check**: `.claude/tools/check.sh` over `zirbana-catalog`, `zirbana-providers`, `zirbana-document`, `zirbana-resolver`, `zirbana-planner`, `zirbana-tests`, plus `cargo deny check`.

### Plan C — Lift `BRIEF.md` `[70]` Growth Walls (`F8`, gated on amended `[527]`/`[528]`)
1. `crates/resolver/src/processes.rs`: default unstated `replicas` to `on.len()` (one per placed machine) or move `replicas` onto environment `place`.
2. `crates/resolver/src/parts.rs`: once `growth.md` container subnets or dynamic host ports land, restrict `collided` to public entrypoints (`80`, `443`) and fixed host-bound ports so `cache`, `kv`, and `stream` Valkey instances coexist on one data machine.
3. **Check**: add a two-machine `portfolio` test (`web` runs processes, `box` runs `postgres` + `cache` + `kv` + `stream`) asserting `Ok`, and a two-machine `place` test with unstated `replicas` asserting `Ok`.

## 4. Consumer Sets and Needed Decisions

- **Catalog & pins (`zirbana-catalog`, `tests/src/catalog.rs`)**: `F1` (`Rustfs` port `9000`), `F2` (`major` leading `'v'`), `F9` (`traefik.pin` / `[524]`), `F10` (doc fixes).
- **Resolver & planner (`zirbana-resolver`, `zirbana-planner`, `tests/src/{placement,plan}.rs`)**: `F1` (`collided` + `proxies` order), `F3` (`NEBTreeMap`, `By::Fewer` keeping `Run`), `F4` (`Form::Proxied` + `members`), `F5` (`Plan::Placed` counts + deterministic sort), `F10` (clones, dead work, `twice`, wide lines).
- **Option-form contract (`zirbana-types`, `zirbana-document`, `zirbana-codegen`, `zirbana-resolver`, `packages/*`)**: `F6` (Plan A), `F7` (Plan B).
- **Decisions needed / amended**: `[524]` (per-platform digest parity vs ECR Public pin, F9), `[527]` (unstated `replicas` / environment placement under `[70]`, F8), `[528]` (multi-Valkey data-machine reachability under `[70]`, F8), `[193]`/`[531]` (open rows `[191]`–`[192]` via `open-rows-8.md` §04, F6).

## Closing

- **What changed and why**: Read-only review at `BASE: a1067f4`; no repository file was edited. Proposed public shape changes and their readers:
  - `zirbana_resolver::Run.on`: `BTreeMap` -> `NEBTreeMap` (`F3`); readers `crates/resolver/src/{environment,parts,processes}.rs`, `crates/planner/src/plan.rs`, `tests/src/placement.rs`.
  - `zirbana_resolver::Form`: add `Form::Proxied` (`F4`); readers `crates/resolver/src/{environment,parts,processes}.rs`, `crates/planner/src/plan.rs`, `tests/src/placement.rs`.
  - `zirbana_catalog::ports` (`Member::Rustfs => &[9000]`) and `zirbana_catalog::major` (strip `'v'`) (`F1`, `F2`); readers `crates/resolver/src/parts.rs`, `tests/src/catalog.rs`.
  - `zirbana_types::{Form, Field, By}` & `zirbana_resolver::{ShareKind, Run}` (`F6`, `F7`, Plans A–B); readers `crates/document`, `crates/codegen`, `crates/resolver`, `crates/planner`, `crates/cli`, `tests/src`.
  - Kept unchanged: `crates/catalog/src/object_storage/seaweedfs.rs` and `crates/catalog/src/relational_database/postgres.rs` — alternative of deriving `ports` from `machine(...)` failed because `machine` is non-`const`, allocates containers/configs, and requires secrets.
- **Breaks before and after**: None (read-only review; concrete reproducers sit beside each finding).
- **Decisions amended and open rows of `docs/STANDARD.md` section 08**:
  - `DESIGN.md` `[524]` (`:1755`): replace *"publishes the same index digest"* with *"publishes the same `linux/amd64` and `linux/arm64` platform manifest digests"* (or pin `public.ecr.aws/docker/library/traefik:v3.8.0@sha256:00c9734983e74ae35a1fc18eaee9e9da13f3dde95c4e45b3b8c3b60e0dbd2d17`) (`F9`).
  - `DESIGN.md` `[527]` (`:1758`) and `[528]` (`:1759`): amend per `F8` to clear `[70]` growth walls.
  - `STANDARD.md` section 06 row `[04]` (`:170`): mark `[528]` (proxy/RustFS ports) and `[530]` (hosted proxy form) partial until `F1` and `F4` land; open rows `[165]`, `[191]`, `[192]` remain open until their trial and Plan A land.
- **Spec lines contradicted at `a1067f4`**:
  - `docs/DESIGN.md:1759` (`[528]`): `crates/resolver/src/environment.rs:73-75`, `crates/resolver/src/parts.rs:124-139`, `crates/catalog/src/lib.rs:107-108` (`F1`).
  - `docs/DESIGN.md:1761` (`[530]`) & `docs/BRIEF.md:247` (`[13]`): `crates/resolver/src/processes.rs:95-105` (`F4`).
  - `docs/DESIGN.md:1762` (`[531]`): `crates/resolver/src/parts.rs:42,102-105,211`, `crates/types/src/refusal.rs:89-207`, `crates/document/src/app.rs:127-137` (`F6`).
  - `docs/DESIGN.md:1399,1401,1501` (`[168]`, `[170]`, `[270]`): `crates/resolver/src/lib.rs:50-62`, `crates/resolver/src/parts.rs:85-86`, `crates/planner/src/plan.rs:171` (`F5`, `F7`).
  - `docs/DESIGN.md:1755` (`[524]`): `crates/catalog/src/traefik.pin:1` (`F9`).
  - `docs/BRIEF.md:304` (`[70]`): `crates/resolver/src/processes.rs:68,78-84`, `crates/resolver/src/parts.rs:124-139` (`F8`).
  - `docs/STANDARD.md:35,58`: `tests/src/snapshots/metrics.snap:150` (`zirbana-resolver` `wide_lines` rose `20 -> 27`, `F10`).
- **Unverified**:
  - Whether `RustFS` requires port `9001` (console) beside `9000` (S3 API) when reached from another machine (`F1`): settled by reading `rustfs/rustfs@1.0.6` entrypoint/server startup flags (`--address`, `--console-enable`) when designing RustFS's `machine` form.
  - Whether `NEBTreeMap` in `Run.on` trips any downstream `dylint` or `clippy` lint across `resolver`, `planner`, and `tests` (`F3`): settled by running `ZIRBANA_SCRATCH=<scratch> .claude/tools/check.sh <name> -p zirbana-resolver -p zirbana-planner -p zirbana-tests -- crates/resolver/src/processes.rs crates/resolver/src/parts.rs crates/planner/src/plan.rs tests/src/placement.rs`.

