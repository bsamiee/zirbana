BASE: `cfe6a82690fdf8c8b37cddc2ede99cd905f9861d`

## 1. Mutation results

Both packages passed all **2,233 tests**, including the 18 cases in `parts.rs`, in 14.19 seconds. After restoring the audited files byte-for-byte, all tests passed again in 10.95 seconds.

| Production file | Killed | Survived | Unviable | Timed out | Killed by `parts.rs` |
|---|---:|---:|---:|---:|---:|
| `docker.rs` | 42 | 9 | 1 | 0 | 41 |
| `probe.rs` | 24 | 0 | 0 | 0 | 21 |
| **Total** | **66** | **9** | **1** | **0** | **62** |

One survivor is equivalent at `BASE`. Four mutations surviving `parts.rs` are detected by other tests in the requested packages.

**Eight genuine survivors remain.** All survivor verdicts were confirmed by replay. The proposed regression tests passed on the original code and killed every genuine survivor. A separate regression test exposes an existing specification contradiction.

`cargo mutants --version` failed because the subcommand was unavailable. The manual mutations ran with:

```sh
cargo nextest run -p zirbana-tests -p zirbana-planner \
  -E 'not test(metrics_match_their_snapshot)'
```

The metrics test was excluded during mutation runs because source measurements would otherwise count as behavioral fault detection. Both unmodified baseline runs included it.

## 2. Every test

The four literal configuration hashes were independently recomputed from compact, canonically ordered JSON and SHA-256. All matched. Image pins were taken as frozen catalog fixtures, not independently resolved against registries.

All test names below belong to `parts::`.

| Test | Behavior | Oracle | Mutants killed |
|---|---|---|---|
| `apply_leaves_a_part_its_session_holds_and_the_network_it_joins::case_1_beside_a_declared_container` | Preserve session-held part | [458], [380] | D35, D37, D38 |
| `apply_leaves_a_part_its_session_holds_and_the_network_it_joins::case_2_alone` | Preserve session and network without declared rows | [458], [380] | D36, D37 |
| `declared_container_under_a_name_of_a_part_refuses_the_part_naming_both::case_1_the_servers` | Server collision | [449] | D04, D08 |
| `declared_container_under_a_name_of_a_part_refuses_the_part_naming_both::case_2_the_poolers` | Pooler collision | [449], [460] | D01, D02, D05, D08 |
| `declared_container_under_a_name_of_a_part_refuses_the_part_naming_both::case_3_both` | Both collisions named | [449] | D01, D02, D04, D05, D07, D08 |
| `declared_container_under_another_instances_name_refuses_nothing` | Unrelated name permitted | [449] | D41 |
| `declared_containers_and_parts_are_planned_alike_in_one_plan` | Mixed plan | [217], [399], [460] | D14, D15, D16, D25, D31, D32, D34–D36, P17 |
| `kept_port_reaches_the_config_hash` | Port affects hash | [214], [360], plan 04.5[04] | D26 |
| `part_takes_its_volume_and_network_first_then_its_server_then_its_pooler` | Preparation and separate pooler phase | [216], [217], [223], [457], [460] | D02, D14–D16, D19, D25, D27–D32, D34, D35, D42, D46, D47, P14 |
| `pgbouncer_runs_beside_its_server_as_postgres_on_its_own_kept_port` | Pooler body, user, port, and helper | [269], [409], [460], [494]; literal hash | D01, D02, D10–D12, D18–D22, D25, D26, D42, D46–D49, P10–P14, P16, P20, P24 |
| `pooler_whose_name_passes_63_characters_is_refused` | Reject 64 characters | [92]; typed `Rule::Name` | D01, D02 |
| `postgresql_server_reaches_docker_with_its_password_its_volume_and_its_kept_port` | Server body and gate | [259], [268], [270], [360], [378], [512]; literal hash | D10, D12–D17, D19–D22, D25, D26, D43, D46–D49, P01–P05, P19 |
| `published_port_binds_loopback_at_the_port_the_store_kept_for_it_or_lets_docker_draw_one::case_1_none_kept` | Explicit empty host port | [254], [284], [360]; API research 4.3 | D09, D12, D44 |
| `published_port_binds_loopback_at_the_port_the_store_kept_for_it_or_lets_docker_draw_one::case_2_its_own_kept` | Correct kept port | [254], [284], [360] | D10, D12 |
| `published_port_binds_loopback_at_the_port_the_store_kept_for_it_or_lets_docker_draw_one::case_3_another_ports_kept` | Ignore another container port | [360] | D09, D11, D12, D44 |
| `seaweedfs_reaches_docker_with_its_keys_and_takes_the_helper_its_image_holds_no_client_for` | SeaweedFS body and HTTP helper | [261], [265], [266], [408], [524]; literal hash | D10, D12–D17, D19–D22, D25, D26, D43, D46, D48, D49, P08, P09, P12–P15, P20–P23 |
| `valkey_cache_reaches_docker_with_no_host_port_where_the_store_kept_none` | Cache body and gate | [260], [262], [263], [360], [524]; literal hash | D09, D12–D17, D19–D22, D25, D26, D43, D44, D46, D49, P01–P05, P19 |
| `volume_docker_holds_is_kept_and_a_part_held_as_wanted_is_left` | Existing volume and container kept | [216], [218], [270] | D14, D31, D35, D38 |

## 3. Survivors ranked by harm

### F1 — fault — Multiple parts are untested

`docker.rs:281,319`; decisions [216], [270], [457], [460], [484].

Three mutations independently survived:

| ID | Mutation |
|---|---|
| D52 | Filter later parts out when they share an image with an earlier part |
| D33 | Add `.take(1)` after the missing-volume filter |
| D45 | Replace `!volumes.contains(*volume)` with `volumes.is_empty() && !volumes.contains(*volume)` |

The suite cannot detect omission of a distinct part, omission of a second missing volume, or failure to prepare a missing volume when another already exists.

The proposed two-case test using the Valkey cache and stream kills D33 and D45 in their respective cases and D52 in both.

### F2 — fault — The part path ignores macOS without detection

`docker.rs:225`; decision [256], `DESIGN.md:1487`.

D24 substitutes `match system { Os::Linux | Os::Macos => Os::Linux }` for the supplied `system`. All existing `part` arrangements use Linux.

The new macOS case failed with the Linux-specific host mapping instead of `None`.

### F3 — fault — Prefix collisions

`docker.rs:199`; decision [449], `DESIGN.md:1680`.

D06 replaces name equality with prefix matching:

```rust
container.id.name.as_ref().starts_with(alias.as_ref())
```

The test of an unrelated instance uses entirely different names. It does not distinguish exact equality from prefix equality. The proposed case with `postgres-copy` and `postgres-pgbouncer-copy` kills D06.

### F4 — fault — Only the rejected side of the name limit is tested

`docker.rs:198`; decisions [92], [460], `DESIGN.md:1323,1691`.

D03 makes a valid 63-character derived pooler name one character too long. The existing test rejects 64 characters but never accepts 63.

The proposed exact-boundary test passed on `BASE` and failed under D03.

The existing comment should cite decision [92], rather than [142], which describes zone labels.

### F5 — fault — Sorting conceals preparation order

`docker.rs:326`; decisions [399], [460], `DESIGN.md:1630,1691`.

D40 changes the preparation sequence:

```diff
- pulls.chain(created).chain(mounts).chain(orphans)
+ pulls.chain(orphans).chain(created).chain(mounts)
```

The existing tests sort this vector. The proposed raw-plan test kills D40:

```text
network must precede orphan removal: 2 >= 1
```

More fundamentally, the unmodified planner already puts the network before the volume. The separate specification-derived test fails on `BASE`:

```text
volume must precede network: 3 >= 2
```

`crates/executor/src/lib.rs:15-16` also executes the entire prepared step concurrently. If the order stated by [399] and [460] is required, preparation must be separated into ordered phases. Reordering the vector alone is insufficient.

### F6 — fault — Hash failures are untested at the part interface

`docker.rs:225`; decision [214], `DESIGN.md:1445`.

D51 replaces propagation of the canonicalization error with a `PartError::Refused` containing a name refusal. The existing catalog defaults never trigger `PartError::Hash`.

The proposed synthetic `Machine` uses a health-check duration of exactly \(2^{53}+1\) nanoseconds, which is not exactly representable as a double. It verifies `PartError::Hash` with the JSON error classified as `Data`.

It passes on `BASE` and kills D51. This establishes public interface coverage, not that any current catalog member supplies such a duration.

### Survivors covered elsewhere

These were replayed, survived `parts.rs`, and failed other existing tests. Duplicating their shared-code tests is unnecessary.

| ID | Fault | Existing detector |
|---|---|---|
| D39 | Ignore configuration-hash label drift | `docker::container_whose_labels_differ_is_created_again` |
| P06 | Omit fractional health-check start period | `docker::exec_probe_is_a_health_check_whose_start_period_is_its_time` |
| P07 | Prefer container port over explicitly stated probe port | `probe::http_probe_asks_its_own_port_and_the_port_of_its_container_where_it_names_none` |
| P18 | Lose implicit HTTP port selection | HTTP helper tests in `probe.rs` |

D23 is equivalent at `BASE`: replacing the engine version with literal `0.0.0` changes nothing because that is the workspace version. D49 substitutes `0.0.1` and is killed.

## 4. Tests to rebuild or remove

**F7 — fault, `parts.rs:324-330`.** The hash test compares two `Option` values for inequality. It passes if every nonempty port produces the same hash, or if one label is missing.

D48 collapses every nonempty host port to one hash input. The relation test passes while the whole-body tests fail. Replace it with the three independently calculated hashes below.

**F8 — reduction, `parts.rs:311`.** Remove `case::none_kept`. The complete Valkey body test independently asserts this same partition and kills all three mutations that this case kills: D09, D12, D44. Retain both other port-lookup cases.

**F9 — fault, `parts.rs:372-376,395`.** The ordering test sorts away its ordering contract and obtains the expected network body from production `network()`. Retain the phase-membership assertions, add the raw-order tests below, and replace the network expectation with:

```rust
Change::CreateNetwork(bollard_stubs::models::NetworkCreateRequest {
    name: "zirbana.tools.local".to_owned(),
    driver: Some("bridge".to_owned()),
    labels: Some(labels([("zirbana.project", "tools.local")])),
    ..Default::default()
})
```

Remove `network` from the imports after this replacement.

The collision tests themselves are sound typed-refusal assertions, not blind negative tests. `holding()` copies the desired state appropriately for an idempotence arrangement; correctness of the original create body is established separately.

## 5. Regression tests

These tests use the existing imports and helpers in `parts.rs`. Replace `kept_port_reaches_the_config_hash` with the exact hash cases.

```rust
#[rstest]
#[case::both_missing(&[], &["valkey-cache", "valkey-stream"])]
#[case::cache_held(&["zirbana.tools.local.valkey-cache"], &["valkey-stream"])]
fn each_missing_part_volume_is_prepared_independently(
    #[case] held: &[&str],
    #[case] missing: &[&str],
) -> Result<(), Failure> {
    let cache = planned_part(Category::Cache, Member::Valkey, "valkey-cache", &[(6379, 49155)], &[])?;
    let stream = planned_part(Category::Stream, Member::Valkey, "valkey-stream", &[(6379, 49156)], &[])?;
    let got = steps(&[], &[cache, stream], &[], &[listed()], held)?;
    let creates = got.prepared.into_iter()
        .filter(|change| matches!(change, Change::CreateVolume { .. }))
        .collect::<Vec<_>>();
    assert_eq!(creates, missing.iter().map(|name| volume(name)).collect::<Vec<_>>());
    Ok(())
}

#[test]
fn part_on_macos_uses_its_backend_and_omits_linux_host_mapping() -> Result<(), Failure> {
    let instance = Name::try_new("valkey-cache")?;
    let form = machine(Category::Cache, Member::Valkey, &instance, &kept())
        .ok_or(Failure::Unformed)?;
    let wanted = part(
        &Name::try_new("shop")?,
        &instance,
        Member::Valkey,
        form,
        &BTreeMap::new(),
        &[],
        Os::Macos,
    )?.server;
    assert_eq!(wanted.name, "zirbana.shop.local.valkey-cache");
    let host = wanted.body.host_config.ok_or(Failure::Unformed)?;
    assert_eq!(host.extra_hosts, None);
    assert_eq!(host.network_mode.as_deref(), Some("zirbana.shop.local"));
    assert_eq!(host.mounts, Some(vec![Mount {
        target: Some("/data".to_owned()),
        source: Some("zirbana.shop.local.valkey-cache".to_owned()),
        typ: Some(MountType::VOLUME),
        ..Mount::default()
    }]));
    Ok(())
}

#[test]
fn declared_names_with_a_parts_name_as_a_prefix_do_not_collide() -> Result<(), Failure> {
    let rows = [declared("postgres-copy")?, declared("postgres-pgbouncer-copy")?];
    assert_eq!(
        refused_of(Category::RelationalDatabase, Member::Postgres, "postgres", &rows)?,
        None
    );
    Ok(())
}

#[test]
fn pooler_name_of_exactly_63_characters_is_kept() -> Result<(), Failure> {
    let instance = "p".repeat(53);
    let got = planned_part(Category::RelationalDatabase, Member::Postgres, &instance, &[], &[])?;
    assert_eq!(
        got.pooler.map(|pooler| pooler.name),
        Some(format!("zirbana.tools.local.{instance}-pgbouncer"))
    );
    Ok(())
}

#[test]
fn network_precedes_removal_of_an_orphan() -> Result<(), Failure> {
    let cache = planned_part(Category::Cache, Member::Valkey, "valkey-cache", &[], &[])?;
    let old = holding(&crate::docker::search("", Os::Linux)?);
    let got = planned(
        &Name::try_new("tools")?, &[], &[cache], &[old], &[], &[], &BTreeSet::new()
    ).map_err(Failure::Held)?;
    let network = got.prepared.iter()
        .position(|change| matches!(change, Change::CreateNetwork(_)))
        .ok_or(Failure::Unformed)?;
    let removal = got.prepared.iter()
        .position(|change| matches!(change, Change::Remove { name } if name == "zirbana.tools.local.search"))
        .ok_or(Failure::Unformed)?;
    assert!(network < removal, "network must precede orphan removal: {network} >= {removal}");
    Ok(())
}

#[test]
fn part_reports_canonicalization_failure_as_hash_error() -> Result<(), Failure> {
    let instance = Name::try_new("valkey-cache")?;
    let mut form = machine(Category::Cache, Member::Valkey, &instance, &kept())
        .ok_or(Failure::Unformed)?;
    form.server.ready = zirbana_types::Ready::Exec(zirbana_types::ExecProbe {
        exec: nev!["true".to_owned()],
        within: serde_json::from_str(r#""104d 5h 59m 59s 254740993ns""#)?,
    });
    let got = part(
        &Name::try_new("tools")?, &instance, Member::Valkey,
        form, &BTreeMap::new(), &[], Os::Linux
    );
    assert!(
        matches!(&got, Err(PartError::Hash(error))
            if error.classify() == serde_json::error::Category::Data),
        "{got:?}"
    );
    Ok(())
}

#[rstest]
#[case::none(&[], "63139e5ec31261ebff05825a0cc5b9a13cb7ecc332617ede5db4a263e80ebea2")]
#[case::first(&[(6379, 49155)], "6e9255ae6da8b55a23e9e7f1599f1fe8765537cbb2280e69a7d1b41d7c3d04e7")]
#[case::second(&[(6379, 49156)], "81c1c107f0e06642c1b492e08fe5b74b0c91b65267c76a774647b24110779726")]
fn hash_names_the_exact_kept_port(
    #[case] ports: &[(u16, u16)],
    #[case] expected: &str,
) -> Result<(), Failure> {
    let got = planned_part(Category::Cache, Member::Valkey, "valkey-cache", ports, &[])?;
    assert_eq!(
        got.server.body.labels.as_ref()
            .and_then(|labels| labels.get("zirbana.config-hash"))
            .map(String::as_str),
        Some(expected)
    );
    Ok(())
}
```

The following test is intentionally **red on `BASE`** and belongs with the resolution of F5.

```rust
#[test]
fn volume_precedes_network_in_prepared_step() -> Result<(), Failure> {
    let pg = planned_part(Category::RelationalDatabase, Member::Postgres, "postgres", &[], &[])?;
    let got = planned(
        &Name::try_new("tools")?, &[], &[pg], &[], &[], &[], &BTreeSet::new()
    ).map_err(Failure::Held)?;
    let volume = got.prepared.iter()
        .position(|change| matches!(change, Change::CreateVolume { .. }))
        .ok_or(Failure::Unformed)?;
    let network = got.prepared.iter()
        .position(|change| matches!(change, Change::CreateNetwork(_)))
        .ok_or(Failure::Unformed)?;
    assert!(volume < network, "volume must precede network: {volume} >= {network}");
    Ok(())
}
```

## 6. Blockers and close

- D50 was unviable because `Itertools::unique_by` requires `use_std` at itertools 0.15.0, `src/lib.rs:1740`. D52 reproduced the intended fault using slice iteration.
- The initial proposed hash-error test attempted to deserialize `Ready` directly. The compiler rejected it; constructing `ExecProbe` explicitly resolved the failure. The corrected regression tests passed their baseline and mutation checks.
- Unspecified: precedence and ordering when an invalid derived pooler name coincides with a declared server-name collision. Decision [449] does not settle that combined case.

No repository files or generated artifacts changed. Every mutation was reverted, and the three audited source files compare byte-for-byte with `BASE`.

Append to `docs/STANDARD.md` row **[197]**:

> S5 tests omit multiple distinct parts and partially held volumes, prefix-only name collisions, valid 63-character pooler names, macOS part mapping, and typed hash failures. The prepared phase sorts away [399] and [460] ordering, while the planner places the network ahead of the volume and the executor runs preparation concurrently.

The row's existing upload, port-reuse, and foreign-volume issues remain open. No decision amendment is proposed beyond reconciling implementation with [399] and [460].

Unverified: runtime prerequisite barriers and actual Docker part creation, pending the S6 executor and live cases. No Docker images, guests, or daemons were touched. The build-folder deletion command was rejected by the command runner; the directing `sol.sh` harness already removes that folder after this process exits.

### Evidence

- [Mutation ledger](../mutants.tsv)
- [Survivor replay ledger](../replay.tsv)
- [Regression test results](../proposal-results.tsv)
- [Complete proposed tests](../additional-tests.rs)
- [Independent hash calculation](../hash-oracle.log)

