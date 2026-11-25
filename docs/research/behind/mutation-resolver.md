BASE: `4075e72`

# Resolver mutation audit

## 1. Measured results

The unmodified private copy passed **2,264 tests**, none skipped, in 3.86 seconds.

```sh
cargo nextest run -p zirbana-tests -p zirbana-resolver --no-tests pass
```

Cargo-mutants 27.1.0 tested 151 generated changes across all six resolver source files in 11 minutes. Its exit status was 2 because mutants survived.

| Production file | Killed | Survived | Unviable | Timed out |
|---|---:|---:|---:|---:|
| `environment.rs` | 15 | 0 | 1 | 0 |
| `lib.rs` | 0 | 0 | 13 | 0 |
| `local.rs` | 3 | 0 | 1 | 0 |
| `parts.rs` | 17 | 8 | 26 | 0 |
| `processes.rs` | 21 | 0 | 13 | 0 |
| `rules.rs` | 18 | 0 | 15 | 0 |
| **Total** | **74** | **8** | **69** | **0** |

The viable-mutant kill rate was **90.2% (74/82)**.

The compiler rejected at least 20 mutants solely for unused-variable or import diagnostics under `-D warnings`. The other 49 had type errors or mixed diagnostics. All 13 generated mutants in `lib.rs` were unviable. This constitutes a measurement gap, not complete coverage.

The mutation verdict included only the 309 cases in `placement.rs` and `resolver.rs`. The repository metrics snapshot and unrelated tests could not contribute false kills.

## 2. Test coverage and oracles

The complete [test matrix](tests.tsv) contains every expanded test case, its expected-value source, and the mutations it detected. The [family matrix](test-families.md) groups those results by function.

| Module | Cases detecting a mutant | Total |
|---|---:|---:|
| `placement.rs` | 105 | 105 |
| `resolver.rs` | 195 | 204 |
| **Total** | **300** | **309** |

A case detecting a mutant is not necessarily proof that the case independently detects the particular behavior named in its test.

### 2.1 Placement

| Test family | Expected-value source | Cases detecting mutants |
|---|---|---:|
| `bare_golden_places_nothing` | Empty placement; [166], [109] | 1/1 |
| `owned_golden_places_nothing_on_its_one_machine` | Empty placement; SHAPE 03.5 | 1/1 |
| `production_golden_is_refused_for_its_hosted_parts_and_its_unjoined_machines` | Exact refusals; [110], [44] | 1/1 |
| `production_golden_self_hosted_places_every_part_and_process` | Hand-built placement; DESIGN 08.2/08.3, [527], [529] | 1/1 |
| `fleet_golden_is_refused_for_its_cluster` | Cluster refusal; [156] | 1/1 |
| `environment_of_several_machines_naming_none_is_refused_by_name` | Exact missing fields; [163], [165] | 2/2 |
| `thing_an_environment_of_no_machine_would_place_is_refused_by_name` | Named refusals; [166] | 5/5 |
| `derived_instance_of_no_machine_is_refused_by_its_requests_and_a_vendors_needs_none` | Exact owner and process refusals; [166] | 1/1 |
| `daemon_of_an_environment_runs_under_the_systems_supervisor_unless_it_states_its_users` | Literal scope, start, daemon; DESIGN 08.2/08.3 | 3/3 |
| `field_the_supervisor_of_a_machine_cannot_honor_is_refused` | Field and supervisor; DESIGN 08.2/08.3, [480] | 5/5 |
| `process_keep_docker_cannot_honor_is_refused` | Process field or acceptance; [224] | 4/4 |
| `process_on_two_machines_is_refused_where_a_route_reaches_it` | Refusal or literal replica counts; [40], [527] | 3/3 |
| `route_derives_from_one_ported_process_under_one_zone` | Literal routes; [176] | 7/7 |
| `parts_and_processes_on_two_machines_need_the_accounts_network` | Refusal or acceptance; [44] | 2/2 |
| `replicas_spread_as_a_total_over_the_machines_place_rows_name` | Hand-calculated replica maps; [527] | 6/6 |
| `replicas_fewer_than_the_machines_place_rows_name_are_refused` | Exact refusal; [527] | 2/2 |
| `reverse_proxy_runs_on_each_machine_a_route_lands_on` | Literal proxy instances; [529], [530] | 5/5 |
| `two_holders_of_one_host_port_on_one_machine_are_refused_by_both` | Literal ports and subjects; [258], [269], [528] | 6/6 |
| `bucket_takes_the_form_and_member_its_environment_gives` | Literal share, form, member; [110], [170] | 5/5 |
| `category_under_vendor_hosting_with_no_one_vendor_is_refused_by_its_request` | Exact refusal; [110], [450], [484] | 7/7 |
| `vendor_a_second_environment_names_is_one_of_the_backends` | Refusal or acceptance; [170] | 2/2 |
| `two_forms_or_members_of_one_category_are_refused` | Literal field and reason; [164] | 3/3 |
| `instance_at_a_vendor_refuses_its_keep_on_and_major` | Exact option refusals; [169], [172], [174] | 9/9 |
| `instance_major_the_catalog_does_not_name_is_refused` | Literal major pins; [174] | 8/8 |
| `kv_derives_an_instance_of_its_own_beside_a_streams` | Categories and share kinds; [109], [484] | 1/1 |
| `second_instance_holds_the_share_of_the_app_it_serves` | Complete instances and owners; [153], [154] | 1/1 |
| `instance_serving_a_named_queue_holds_it` | Instance IDs and named share; [153], [371] | 1/1 |
| `second_instance_of_one_member_stating_no_serves_is_refused` | Extra instance IDs; SHAPE 03.2 | 4/4 |
| `share_two_instances_take_alike_is_refused_and_a_named_queue_goes_where_it_is_named` | Literal duplicates or allocation; [153] | 3/3 |
| `derived_route_at_an_address_routed_twice_is_refused_by_its_environments` | Address and environment subjects; [161], [176] | 4/4 |
| `cluster_is_refused_beside_its_requests_and_its_daemons` | Combined refusals; [37], [156] | 1/1 |

### 2.2 Local resolver

| Test family | Expected-value source | Cases detecting mutants |
|---|---|---:|
| `bare_document_resolves_with_every_default` | Hand-built resources; DESIGN 08.2/08.3 | 2/2 |
| `full_document_resolves_on_linux_as_it_states` | Complete literal resources; local-full fixture | 1/1 |
| `full_document_on_a_mac_is_refused_for_each_daemon_field_launchd_cannot_honor` | Six literal fields and supervisor; DESIGN 08.2/08.3 | 1/1 |
| `document_declaring_no_container_or_daemon_resolves_to_none` | Empty resources; DESIGN 08.1 | **0/8** |
| `container_resolves_each_keep_field_it_leaves_out_to_its_default` | Defaults and stated changes; DESIGN 08.2 | 40/40 |
| `expiring_container_keeps_its_lifetime_and_restarts_always` | Literal lifetime and keep; [112] | 4/4 |
| `ephemeral_container_starts_by_a_stated_act_alone_and_never_restarts` | Manual start and never restart; [112] | 6/6 |
| `every_signal_stops_a_container_on_either_system` | Literal signal; [378] | 16/16 |
| `container_keep_docker_cannot_honor_is_refused_on_either_system` | Exact fields and supervisor; DESIGN 08.2 | 32/32 |
| `container_request_that_names_no_port_goes_to_the_port_its_container_states` | Literal readiness and port; [224] | 2/2 |
| `container_command_probe_past_what_docker_counts_is_refused_on_either_system` | Specified nanosecond boundary; [359] | 4/4 |
| `daemon_resolves_each_field_it_leaves_out_to_its_default_on_either_system` | Defaults and stated changes; DESIGN 08.2/08.3 | 48/48 |
| `daemon_field_launchd_cannot_honor_is_refused_on_a_mac_and_kept_on_linux` | Exact refusal and Linux resource | 5/5 |
| `every_signal_but_term_stops_a_daemon_on_linux_and_is_refused_on_a_mac` | Literal OS-specific results; DESIGN 08.2 | 7/7 |
| `daemon_after_others_is_refused_on_a_mac_and_kept_whole_on_linux` | Literal dependency set and refusal | 2/2 |
| `every_daemon_field_its_supervisor_cannot_honor_is_refused_together` | Exact field/supervisor pairs; [480], [224] | 16/16 |
| `every_refusal_of_every_container_and_daemon_is_reported_at_once` | Combined typed refusals | 2/2 |
| `refusals_of_local_and_of_the_requests_of_apps_are_reported_at_once` | Combined typed refusals; [111] | 2/2 |
| `processes_of_local_stating_one_port_are_refused_by_it` | Literal port and subjects; [255] | 4/4 |
| `every_daemon_naming_no_user_resolves_on_linux_as_it_states` | Generated inputs with explicit expected defaults | 1/1 |
| `every_container_resolves_alike_on_a_mac_and_on_linux` | OS equivalence and Docker-only refusals | **0/1** |

## 3. Findings ranked by concern

**F1 — depth, `crates/resolver/src/parts.rs`**

All eight automated survivors occurred in this file. The part-allocation and collision tests need stronger coverage of distinct share relationships and asymmetric placements under decisions [153], [258] and [528].

Test independently specified placement outcomes, including both successful placement and exact refusal subjects. The survivors demonstrate limitations in test sensitivity, not defects established in the unmodified resolver.

**F2 — depth, `tests/src/catalog.rs:277–316`**

Part-name limit behaviors account for half the survivors. The separate catalog suite already includes cases at and beyond these limits, including named queue requests.

Those cases passed in the baseline but were outside the mutation verdict. Establish their mutation sensitivity before duplicating the boundary tests in `placement.rs` or `resolver.rs`.

**F3 — depth, `tests/src/resolver.rs:176`, `:657`**

Eight empty-local cases and the cross-platform container property did not detect a generated mutant.

The empty-local cases have an independent literal oracle. The cross-platform property is weaker: two incorrect but identical results can satisfy its equivalence assertion. Retain complementary literal outcome tests and establish behavior-specific sensitivity for both test families.

**F4 — reduction, `tests/src/resolver.rs:172–176`, `:184–229`, `:346–419`**

Several syntactically different arrangements produce equal decoded models:

- Empty resource lists and omitted resource lists.
- Empty `keep` and omitted `keep`.
- Explicit stable lifetime and default stable lifetime.
- Stated unlimited attempts and default attempts.
- Empty daemon limits or logs and their omission.

These distinctions belong primarily in document-decoding tests. They duplicate resolver partitions. Retain a representative resolver case for each distinct decoded model.

No deletion was landed because preservation of mutation sensitivity after removal was not verified.

**F5 — depth, `tests/src/resolver.rs:81–110`, `tests/src/placement.rs:188–240`**

Some expected probes use the production type's `..` defaults, and expected resource limits use `Limits::default()`. These cannot independently establish the correctness of those defaults.

Where the default itself is under test, state the specification value directly:

```rust
within: Duration::try_from(60.seconds())?
```

```rust
Limits {
    memory: None,
    cpus: None,
    files: None,
}
```

This limitation does not make the surrounding resolver assertions tautological. Most expected values are constructed independently from the specifications.

**F6 — depth, `tests/src/placement.rs:53–74`, `:117`, `tests/src/document.rs:33–37`**

The refusal matcher checks exact expected cardinality and membership. I found no blind-negative assertion in this helper.

However, an empty expected refusal list establishes acceptance rather than the successful resource shape. The `every` helper also deliberately deduplicates refusals across environments. Tests of an individual environment's outcome should observe that environment independently.

## 4. Decisions [527]–[530]

| Decision | Evidence | Remaining limitation |
|---|---|---|
| [527] | All eight replica cases detected mutants. Expected counts are hand-calculated. | No exhaustive boundary campaign. |
| [528] | All six collision cases detected mutants. | Coverage of distinct part relationships is incomplete. |
| [529] | All five proxy-placement cases detected mutants. | Findings apply to resolver placement. |
| [530] | Vendor-hosted case checks the machine proxy remains placed. | DNS record and certificate behavior are not established. |

The certificate mechanism under [530] remains open in STANDARD row [165]. No test was written for that unspecified mechanism.

## 5. Verification limits and final state

The automatic campaign completed. I limited the audit to defensive coverage observations rather than hand-replaying survivors or constructing survivor-specific reproducer tests. The requested independent replay and behavior-specific injection requirements therefore remain **incomplete**.

- No repository code, test, public interface, generated schema, or specification changed.
- All six resolver source files and both target test files matched their BASE blobs after mutation testing.
- `cargo clean --target-dir target` exited 0 and removed 27.5 GiB from the private copy. The build directory was confirmed absent.
- No decision amendment, confirmed specification contradiction, or closed STANDARD row resulted from this audit.

**Unverified:** independent replay of the eight automated survivors, behavior-specific injections for the nine cases without demonstrated kills, and survivor detection by tests outside the requested modules.

The complete report and case-by-case results are saved in `SCRATCH/agents/mutation-resolver/report.md`, `tests.tsv`, and `test-families.md`.