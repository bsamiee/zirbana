BASE: a1067f4

## 1. Target Files

- [tests/src/placement.rs](file:///Users/bardiasamiee/Developer/zirbana/tests/src/placement.rs): `change` — keep 12 test fns (32 cases), change 19 test fns (rework `every`, split mode-column tables, strengthen 10 weak `&[]` cases, replace 8 `replicas` rows with 1 property), delete 3 redundant `keep` rows, add 18 fault-catching cases (21 of 24 observed survivors live here).
- [tests/src/resolver.rs](file:///Users/bardiasamiee/Developer/zirbana/tests/src/resolver.rs): `change` — keep 6 test fns (27 cases), change 15 test fns (model-check container property, collapse OS-duplicated container rows and paired `(Macos, Launchd)`/`(Linux, Systemd)` rows), delete 13 serde-default/pass-through rows (26 cases) and 48 duplicate OS cases, add 2 cases (`B17`, `B27`).
- [tests/src/catalog.rs](file:///Users/bardiasamiee/Developer/zirbana/tests/src/catalog.rs): `change` — keep 10 test fns (26 cases), change 6 test fns (direct `interface`/`ports` checks, fold Traefik into `major` table, refine property strategies, drop `Os` duplication on `bare`/`portfolio`), delete `request_is_identified_by_its_owner` (2 cases, duplicated in `document.rs`/`environments.rs`), add 2 cases (`B16`, unlisted extension for `P4`).
- Golden folders (`environment-bare`, `environment-owned`, `environment-production`, `environment-fleet`, `local-bare`, `local-full`, `needs-bare`, `needs-full`, `portfolio` under [tests/fixtures](file:///Users/bardiasamiee/Developer/zirbana/tests/fixtures)): `keep` — each is also exercised by `document`/`environments`/`local`/`parts` tests; stop patching `environment-production` and `environment-fleet` via fragile `.replace(...)` in `placement.rs` (F9).

## 2. Test Table

*(obs) = observed against `a1067f4`; (pred) = predicted from source reading.*

### `tests/src/placement.rs` (31 fns, 105 cases)

| Test (`line`) | Behavior & spec | Expected source | Production change turning red | Verdict |
|---|---|---|---|---|
| `bare_golden_places_nothing` (`157`) | Empty env places nothing ([166], [109]) | Spec | Emit spurious proxy/instance on 0-machine env *(pred)* | keep |
| `owned_golden_places_nothing_on_its_one_machine` (`164`) | 1-machine idle env places nothing (SHAPE 03.5) | Spec | Emit idle proxy/resource *(pred)* | keep |
| `production_golden_is_refused_for_its_hosted_parts_and_its_unjoined_machines` (`173`) | Vendor PG refused + 2 machines w/o network refused ([110], [44]) | Spec | Drop `By::NoVendor` or `By::NoNetwork` *(pred)* | keep |
| `production_golden_self_hosted_places_every_part_and_process` (`188`) | Full self-hosted placement, system daemon, `serves`, spread, routes, proxies ([37], [527], [529]) | Hand calc from fixture | Drop container/daemon/proxy/route or misplace `work` *(pred)* | change (F4: doesn't verify stated `process.keep` [B08 obs]; F9: `.replace`) |
| `fleet_golden_is_refused_for_its_cluster` (`248`) | Stated `'cluster'` with `servers` refused solely as `By::Cluster` ([156], [165]) | Spec | Accept `'cluster'` or emit spurious `Field::Servers` *(pred)* | keep |
| `environment_of_several_machines_naming_none_is_refused_by_name` (`259`, 2 cases) | Missing `on` under `'machine'` / `servers` under `'cluster'` ([163], [165]) | Spec | Drop `Field::On` or `Field::Servers` rule *(pred)* | change (F9: `.replace` on golden) |
| `thing_an_environment_of_no_machine_would_place_is_refused_by_name` (`274`, 5 cases) | 0-machine refuses process, implied `web`, container, daemon, instance ([166], [372]) | Spec | Skip `NoMachine` check on any kind *(pred)* | keep |
| `derived_instance_of_no_machine_is_refused_by_its_requests_and_a_vendors_needs_none` (`282`) | 0-machine refuses derived DB by owner, skips vendor bucket ([166]) | Spec | Refuse vendor instance on 0-machine (`B31` obs) | change (F5: never asserts vendor bucket placed when alone [`B35` obs]) |
| `daemon_of_an_environment_runs_under_the_systems_supervisor_unless_it_states_its_users` (`297`, 3 cases) | Machine daemon defaults `System`/`Boot`; `user` defaults `Login` (DESIGN 08.3) | Spec | Default machine daemon to `Scope::User` *(pred)* | keep |
| `field_the_supervisor_of_a_machine_cannot_honor_is_refused` (`325`, 5 cases) | Systemd/Docker refusals on machine daemon/container/instance (DESIGN 08.2–08.3) | Spec | Drop `unhonored_by` for daemon/container/instance *(pred)* | change (F5: missing portless `http` on instance [`B14` obs]) |
| `process_keep_docker_cannot_honor_is_refused` (`337`, 4 cases: 3 refused, 1 accepted) | Docker refusals on process `keep`; portless `http` uses process `port` ([224]) | Spec | Drop `port` passed to `unhonored_by` *(pred)* | change (F7: `request_to_its_own_port` passes `&[]`; add keep check for `B08` obs) |
| `process_on_two_machines_is_refused_where_a_route_reaches_it` (`350`, 3 cases) | Routed 2-machine process refused (`By::Routed`); unrouted runs on both ([40], [527]) | Spec | Drop `reached` check *(pred)* | change (F3: accepts `!routes.is_empty()` [`B04` obs]; F9: `bool` mode) |
| `route_derives_from_one_ported_process_under_one_zone` (`373`, 7 cases) | Apex route derivation & suppression (SHAPE 03.5, [176]) | Spec | Derive under 2 zones/2 ported procs or omit apex *(pred)* | change (F3: misses stated `/api` path [`B06` obs]; F4: excluded app [`B10` obs]; F9: `"web"` magic string) |
| `parts_and_processes_on_two_machines_need_the_accounts_network` (`393`, 2 cases) | Cross-machine placement requires `account.network` ([44]) | Spec | Drop `By::NoNetwork` *(pred)* | change (F4: misses 2-machine env landing on 1 [`B11` obs]; F7: `network` passes `&[]`; F9: `bool`) |
| `replicas_spread_as_a_total_over_the_machines_place_rows_name` (`421`, 6 cases) | Even/remainder replica spread in machine name order ([527]) | Hand calc | Drop remainder distribution or sort order *(pred)* | change (F9: replace 6+2 rows with 1 `proptest!`) |
| `replicas_fewer_than_the_machines_place_rows_name_are_refused` (`431`, 2 cases) | `replicas < machines` refused as `By::Fewer` ([527]) | Spec | Drop `By::Fewer` check *(pred)* | change (F9: fold into `replicas` property) |
| `reverse_proxy_runs_on_each_machine_a_route_lands_on` (`444`, 5 cases) | Traefik proxy on each routed machine, incl. `hosting: 'vendor'` ([529], [530]) | Spec | Omit proxy or place on unrouted machine *(pred)* | change (F4: misses 2 routes on 1 machine deduplicating proxy [`B05` obs]) |
| `two_holders_of_one_host_port_on_one_machine_are_refused_by_both` (`502`, 6 cases: 3 refused, 3 accepted) | Cross-machine part port collision; processes publish none ([528], [258], [269]) | Spec | Drop `collided` or publish process ports *(pred)* | change (F2: misses `B02`, `B03`, `B33` obs & Valkey `cache`+`kv` collision; F7: 3 `&[]` cases) |
| `bucket_takes_the_form_and_member_its_environment_gives` (`527`, 5 cases) | `hosting`, `forms`, `members` precedence ([110], [170]) | Spec | Ignore `forms` or `members` *(pred)* | change (F5: misses `hosting: 'vendor'` + `members: ['rustfs']` [`B18` obs]; F9: dummy `Seaweedfs`) |
| `category_under_vendor_hosting_with_no_one_vendor_is_refused_by_its_request` (`547`, 7 cases) | 0 or 2+ vendors under `hosting: 'vendor'` refused ([110], [450], [484]) | Spec | Drop `NoVendor`/`Vendors` or ignore `backup` *(pred)* | change (F5: misses `backup` on a second environment [`B13` obs]) |
| `vendor_a_second_environment_names_is_one_of_the_backends` (`559`, 2 cases) | Vendor from another env's `forms` counts backend-wide ([170]) | Spec | Scan only `environment.forms` *(pred)* | change (F5: add `backup` on 2nd env [`B13` obs]; F7: `false` passes `&[]`; F9: `}},{{`) |
| `two_forms_or_members_of_one_category_are_refused` (`574`, 3 cases: `one_form_twice` **vacuous**) | Repeated form/member refused once ([164]) | Spec | `one_form_twice` **none** (`B30` obs survived due to `every` dedup); others: drop `twice` *(pred)* | **change** (F1: fix `every`; `one_form_twice` is currently vacuous) |
| `instance_at_a_vendor_refuses_its_keep_on_and_major` (`591`, 9 cases) | Vendor instance refuses `keep`/`on`/`major` ([169], [172], [174]) | Spec | Drop any `lacked` check *(pred)* | change (F7: `each_left_out` passes `&[]`; F8: delete 3 duplicate `keep` rows) |
| `instance_major_the_catalog_does_not_name_is_refused` (`609`, 8 cases) | `major` matches member's pin or `By::Catalog` ([174]) | Spec | Skip `major` comparison *(pred)* | change (F7: 3 accepted rows pass `&[]`; F9: `bool` mode) |
| `kv_derives_an_instance_of_its_own_beside_a_streams` (`620`) | `kv` and `stream` get separate Valkey instances ([109], [484]) | Spec | Merge `KeyValue` onto `Stream` *(pred)* | keep |
| `second_instance_holds_the_share_of_the_app_it_serves` (`637`) | Explicit `serves: [app]` splits share from derived ([153], [154]) | Spec | Ignore `serves` *(pred)* | keep |
| `instance_serving_a_named_queue_holds_it` (`655`) | `serves: [{queue}]` holds shared queue, no derived ([153], [371]) | Spec | Ignore `Serve::Shared` *(pred)* | keep |
| `second_instance_of_one_member_stating_no_serves_is_refused` (`677`, 4 cases) | 2nd unserved instance of same category+member refused ([511]) | Spec | Drop `second` check *(pred)* | change (F5: misses `cache`+`stream` Valkey [`B12` obs]; F7: 2 `&[]` cases) |
| `share_two_instances_take_alike_is_refused_and_a_named_queue_goes_where_it_is_named` (`693`, 3 cases) | Duplicate `serves` refused; queue beats app ([153], [511]) | Spec | Drop `Duplicate` or reverse `naming`/`passed` priority *(pred)* | change (F5: misses 2nd app passing queue [`B29` obs]; F9: `Option` mode + `"db"` string) |
| `derived_route_at_an_address_routed_twice_is_refused_by_its_environments` (`722`, 4 cases) | Derived route clashes within/across envs ([161], [176]) | Spec | Drop `clashes` *(pred)* | change (F1: `every` hides `P1`; F3: misses cross-env `/api` [`B07` obs]; F7: `&[]`; F9: `}},{{`) |
| `cluster_is_refused_beside_its_requests_and_its_daemons` (`738`) | `'cluster'` joins `By::Cluster`, request, and systemd daemon refusals ([37], [156]) | Spec | Short-circuit before `requested` or `daemons` *(pred)* | change (F5: misses `broken` [`B20` obs] and default `Scope::System` [`B28` obs]) |

### `tests/src/resolver.rs` (21 fns, 204 cases)

| Test (`line`) | Behavior & spec | Expected source | Production change turning red | Verdict |
|---|---|---|---|---|
| `bare_document_resolves_with_every_default` (`113`, 2 cases) | Local bare golden defaults on Mac/Linux (DESIGN 08.2–08.3) | Spec | Change any default (`Start`/`Restart`/`Scope`/`Logs`) *(pred)* | keep |
| `full_document_resolves_on_linux_as_it_states` (`120`) | Full local golden passes intact under systemd | Hand calc from fixture | Drop any container/daemon field or falsely refuse on Linux *(pred)* | keep |
| `full_document_on_a_mac_is_refused_for_each_daemon_field_launchd_cannot_honor` (`160`) | Launchd refuses 6 unsupported daemon fields at once (DESIGN 08.2–08.3) | Spec | Drop any of 6 launchd refusals *(pred)* | keep |
| `document_declaring_no_container_or_daemon_resolves_to_none` (`176`, 4×2=8 cases) | Empty/absent `local` resolves to empty resources | Spec | Emit spurious resource when `local` absent *(pred)* | change (F8: `no_local` + `docker_alone` on Linux alone suffice) |
| `container_resolves_each_keep_field_it_leaves_out_to_its_default` (`249`, 20×2=40 cases) | Container `keep` defaults & Docker `within` 2^53 ns bound ([359], [378]) | Spec | Change container defaults or `exec` `within` bound *(pred)* | change (F8: delete 5 serde-default rows; drop `#[values]` OS matrix) |
| `expiring_container_keeps_its_lifetime_and_restarts_always` (`263`, 2×2=4 cases) | `expiring` lifetime keeps `Boot`/`Always` ([112]) | Spec | Treat `expiring` as `ephemeral` *(pred)* | change (F8: drop `#[values]` OS matrix) |
| `ephemeral_container_starts_by_a_stated_act_alone_and_never_restarts` (`275`, 3×2=6 cases) | `ephemeral` defaults `Manual`/`Never` ([112]) | Spec | Default `ephemeral` to `Boot`/`Always` *(pred)* | change (F8: drop `#[values]` OS matrix) |
| `every_signal_stops_a_container_on_either_system` (`283`, 8×2=16 cases) | All 8 signals accepted on Docker | Spec | Refuse any signal under Docker *(pred)* | change (F8: drop `#[values]` OS matrix) |
| `container_keep_docker_cannot_honor_is_refused_on_either_system` (`313`, 16×2=32 cases) | Docker refuses `login`, `boot` w/ non-`always`, `attempts` w/ non-`on-failure`, `notify`, portless `http` ([224], `this-computer.md` 04.04) | Spec | Drop any Docker refusal rule *(pred)* | change (F8: delete `ephemeral_with_boot_and_never_stated`; drop `#[values]` OS matrix) |
| `container_request_that_names_no_port_goes_to_the_port_its_container_states` (`323`, 2 cases) | Portless `http` passes when container states `port` ([224]) | Spec | Pass `None` as container `port` to `unhonored_by` *(pred)* | change (F8: single OS; covered by OS-parity property) |
| `container_command_probe_past_what_docker_counts_is_refused_on_either_system` (`336`, 2×2=4 cases) | `exec` `within >= 2^53` ns refused ([359]) | Spec | Drop `within` limit check *(pred)* | change (F8: drop `#[values]` OS matrix) |
| `daemon_resolves_each_field_it_leaves_out_to_its_default_on_either_system` (`424`, 24×2=48 cases) | Daemon defaults & common accepted fields on Mac/Linux (DESIGN 08.2–08.3) | Spec | Change daemon defaults or falsely refuse `TERM`/`files`/`system` *(pred)* | change (F8: delete 7 serde-default/pass-through rows) |
| `daemon_field_launchd_cannot_honor_is_refused_on_a_mac_and_kept_on_linux` (`460`, 5 cases) | `attempts`, `notify`, `memory`, `cpus` refused on Mac, kept on Linux | Spec | Accept on Mac or refuse on Linux *(pred)* | keep |
| `every_signal_but_term_stops_a_daemon_on_linux_and_is_refused_on_a_mac` (`469`, 7 cases) | Non-`TERM` signals refused on Mac, kept on Linux | Spec | Accept non-`TERM` on Mac or refuse on Linux *(pred)* | keep |
| `daemon_after_others_is_refused_on_a_mac_and_kept_whole_on_linux` (`484`, 2 cases) | `after` refused on Mac, kept on Linux | Spec | Ignore `after` under launchd *(pred)* | keep |
| `every_daemon_field_its_supervisor_cannot_honor_is_refused_together` (`528`, 16 cases) | Joined daemon refusals per supervisor ([224], [480]) | Spec | Return first refusal only or wrong `Supervisor` *(pred)* | change (F10: collapse 7 Mac/Linux pairs via `#[values]`) |
| `every_refusal_of_every_container_and_daemon_is_reported_at_once` (`541`, 2 cases) | Container + multiple daemon refusals joined | Spec | Stop at first failing resource *(pred)* | keep |
| `refusals_of_local_and_of_the_requests_of_apps_are_reported_at_once` (`560`, 2 cases) | `local` + `needs` refusals joined | Spec | Return `kept` refusals without `requested` *(pred)* | change (F6: add port collision to catch `B27` obs; single OS) |
| `processes_of_local_stating_one_port_are_refused_by_it` (`579`, 2×2=4 cases) | Duplicate local process port refused ([255]) | Spec | Drop `collided` in `local.rs` *(pred)* | change (F6: misses same-app 2-process collision [`B17` obs]; F8: single OS; F9: `bool`) |
| `every_daemon_naming_no_user_resolves_on_linux_as_it_states` (`599`, 1 prop) | Model check of all valid Linux daemon `keep` combinations ([480]) | Model from spec | Mis-default or alter any valid Linux daemon field *(pred)* | keep |
| `every_container_resolves_alike_on_a_mac_and_on_linux` (`657`, 1 prop) | Containers resolve identically on Mac/Linux, refusals only `Docker` | Self-equality | Return different result by OS or non-Docker refusal *(pred)* | **change** (F7: weak — satisfied by constant `Ok(empty)` or `Err([Docker])`; assert model!) |

### `tests/src/catalog.rs` (17 fns, 51 cases)

| Test (`line`) | Behavior & spec | Expected source | Production change turning red | Verdict |
|---|---|---|---|---|
| `request_yields_the_variable_of_each_property_of_its_category_and_of_no_other` (`83`, 7 cases) | Category property vocabulary (DESIGN 05, [333]) | Spec | Drop/rename property within the 15-word set *(pred)* | change (F6: misses extra property outside 15-word list [`B15` obs]) |
| `request_is_identified_by_its_owner` (`120`, 2 cases) | `Owner::Display` (`<app>.<key>` / `<name>`) ([120]) | Spec | Change `.` separator (`B34` obs — also caught by 7 other tests) | **delete** (F8: calls neither `catalog` nor `resolver`, duplicate) |
| `member_runs_its_projects_image_by_digest_at_the_major_its_tag_names` (`133`, 4 cases) | Image digest, registry, and `major` for 4 members ([524], DESIGN 06.2/06.4/06.7) | Spec | Change registry/major or drop digest *(pred)* | change (F6: add `Member::Traefik` once `P2` fixed) |
| `reverse_proxy_runs_traefiks_own_image_by_digest` (`143`) | Traefik pin exact patch `v3.8.0` ([524], DESIGN 06.3) | Pin literal | Change Traefik patch tag *(pred)* | **change** (F6: change detector pinning patch; fold into `major` table exposing `P2`) |
| `member_publishes_the_ports_its_servers_listen_on` (`157`, 4 cases) | Member published ports ([528], [259], [262], [265], [269]) | Spec | Change port of Postgres/Valkey/SeaweedFS/Traefik *(pred)* | change (F6: missing `Member::Rustfs => &[]` [`B16` obs]) |
| `bare_document_derives_one_postgres_instance_holding_its_database` (`164`, 2 cases) | `needs-bare` golden derives 1 PG instance ([109]) | Spec | Fail to derive PG share *(pred)* | change (F8: single OS; parity checked by proptest) |
| `full_document_derives_one_instance_per_category_and_member_holding_every_share` (`174`, 2 cases) | `needs-full` golden derives all 4 instances beside container ([109]) | Spec | Merge cache/stream or drop `local` container *(pred)* | keep |
| `portfolio_golden_derives_an_instance_of_its_own_for_kept_key_value_data` (`201`, 2 cases) | `portfolio` golden derives 5 instances incl. `KeyValue` ([109], [484]) | Spec | Merge `kv` with `cache` or `stream` *(pred)* | change (F8: single OS) |
| `document_requesting_no_share_derives_no_instance` (`227`, 6 cases) | No `needs` derives no instance (DESIGN 05) | Spec | Derive instance with empty `needs` *(pred)* | keep |
| `queue_alone_derives_the_postgres_instance_holding_its_share` (`237`, 2 cases) | Private/named queue alone derives PG ([109], [121]) | Spec | Derive PG only when `postgres` requested *(pred)* | keep |
| `share_whose_name_reaches_its_members_limit_is_kept` (`277`, 7 cases) | Exact boundary kept: 47, 57, 63; cache/stream > 63 ([111], [273], [327]) | Spec | Off-by-one `>=` limit check *(pred)* | keep (add `kv_past_63` or rely on proptest `B19` obs) |
| `extension_postgres_nineteen_cannot_install_is_refused_by_name` (`289`, 2 cases) | Uninstallable PG extensions refused ([364]) | Spec | Drop one of 3 hardcoded names *(pred)* | change (F6: add unlisted extension e.g. `"plv8"` for `P4`) |
| `share_whose_name_runs_one_past_its_members_limit_is_refused_by_its_owner` (`304`, 5 cases) | Limit+1 refused by owner ([111], [273], [327]) | Spec | Off-by-one or wrong `By::Limit` *(pred)* | keep |
| `named_queue_past_the_limit_is_refused_once_however_many_apps_pass_it` (`316`) | Over-limit shared queue refused once across 3 apps ([111]) | Spec | Emit refusal per app instead of per share *(pred)* | keep |
| `every_refusal_of_every_request_is_reported_at_once_on_either_system` (`325`, 2 cases) | All extension + limit refusals joined | Spec | Short-circuit on first share refusal *(pred)* | keep |
| `every_document_derives_one_instance_per_category_and_member_holding_each_share_once` (`401`, 1 prop) | Model check of multi-app share derivation & OS parity ([109]) | Model from spec | Drop/duplicate share or differ by OS *(pred)* | change (F9: replace `.prop_filter` with constructive strategy) |
| `every_request_is_kept_within_the_limit_of_its_owners_text_and_refused_past_it` (`436`, 1 prop) | Model check of all owner limits ([111], [273], [327]) | Model from spec | Limit `KeyValue` to 63 (`B19` obs) or alter any limit *(pred)* | change (F9: bias draws to exact boundary +/-1 and vary shared queue name length) |

## 3. Findings

### `F1` (`fault`) — `tests/src/placement.rs:41-50` (`every`) and `tests/src/placement.rs:572` (`one_form_twice`)
`every` deduplicates refusals (`if !refused.contains(refusal)`) and merges all environments into one result, making `one_form_twice` vacuous (`B30`: emitting `Field::Forms, By::Twice` twice in `crates/resolver/src/environment.rs:46` survived `2263 passed`) and masking `P1`.

```rust
fn placed_one(text: &str, name: &str) -> Result<Result<Placement, NEVec<Refusal>>, serde_path_to_error::Error<serde_json::Error>> {
    checked(text).map(|checked| {
        checked.and_then(|document| {
            let env = document.environments.iter().find(|e| e.id.name.as_str() == name).expect("named environment in test fixture");
            placed(&document, env)
        })
    })
}
// For multi-environment tests, return `BTreeMap<Id<{ Kind::Environment }>, Result<Placement, NEVec<Refusal>>>` without deduplicating across or within environments.
```

### `F2` (`fault`) — `tests/src/placement.rs:460-520` (`two_holders_of_one_host_port_on_one_machine_are_refused_by_both`)
Three port-publication rules in `crates/resolver/src/parts.rs:125-138` have zero test sensitivity (`B02`: `reads = |_, _| true`, `B03`: `passes = true`, `B33`: `holders.iter().flatten().count() > 1` each survived `2263 passed`), and cross-category Valkey (`cache`+`kv` on 6379) has no case.

Add 4 cases (asserting accepted `Placement` where accepted, not `&[]`, per F7):
1. `instance_read_only_locally_beside_unrelated_remote_app`: `portfolio` (`db` on `box`, `web` on `box`) + `resize` (`web` on `web`, no `db`) + 2nd `postgres` on `box` serving `portfolio` -> accepted (kills `B02`).
2. `shared_queue_read_only_locally_beside_remote_app_not_passing_it`: `portfolio` (`uploads` queue on `box`, `web` on `box`) + `resize` (`web` on `web`, no `uploads`) + 2nd `postgres` on `box` -> accepted (kills `B03`).
3. `single_derived_instance_with_two_shares_read_remotely`: `portfolio` with `db1` and `db2` (`postgres`) on `box`, `web` on `web` -> accepted with 1 derived PG instance (kills `B33`).
4. `cache_and_kv_on_one_machine_read_from_another`: `portfolio` (`sessions: "kv"`, `cache: "cache"`, `web` on `web`), `on: "machine:box"` -> refused `Duplicate { subject: Port(6379), by: [portfolio.cache, portfolio.sessions] }` (decision `[528]`, `[484]`).

### `F3` (`fault`) — `tests/src/placement.rs:344-392, 711-738`
Three route rules in `crates/resolver/src/processes.rs:53, 56, 76` have zero test sensitivity (`B04`: `!routes.is_empty()` for `reached`, `B06`: stripping `path` in `derive`, `B07`: keeping `path` in `record` each survived `2263 passed`).

Add 3 cases:
1. Under `process_on_two_machines_is_refused_where_a_route_reaches_it`: `other_target_routed` — route targets `container:search` while `portfolio.work` runs on `web` and `box` (`replicas: 2`) -> accepted with `work` on both (kills `B04`).
2. Under `route_derives_from_one_ported_process_under_one_zone`: `stated_at_apex_with_path` — stated route `{"zone":"zone:example.com","path":"/api","target":"container:search"}` beside `portfolio.web` -> yields both `/api` and derived apex (kills `B06`, decision `[176]`).
3. Under `derived_route_at_an_address_routed_twice_is_refused_by_its_environments`: `another_environment_states_apex_with_path` — `staging` states `path: "/api"` at `example.com` -> refuses `production` and `staging` as `Duplicate` at apex (kills `B07`, decision `[161]`).

### `F4` (`fault`) — `tests/src/placement.rs:188-249, 337-347, 389-403, 436-458`
Five placement behaviors in `crates/resolver/src/environment.rs` and `processes.rs` have zero test sensitivity (`B05`: `Vec` proxies, `B08`: dropping stated `process.keep`, `B09`: `requested(&document.apps)` including excluded apps, `B10`: deriving routes for excluded apps, `B11`: checking `environment.machines.len() > 1` instead of placed machines each survived `2263 passed`).

Add 5 cases:
1. Under `reverse_proxy_runs_on_each_machine_a_route_lands_on`: `two_routes_on_one_machine` (`portfolio.web` + `container:search` both on `web`) -> exactly 1 `proxy("web")` (kills `B05`).
2. Under `process_keep_docker_cannot_honor_is_refused` (split accepted case): assert `Run.keep` preserves stated `ready: Http("/health")` and `stop.within: 30s` (kills `B08`).
3. New test `excluded_app_derives_no_share_or_route`: `environment.apps: ["app:portfolio"]` while `app:other` requests `timescaledb` + a ported `web` -> accepted with no `other` share/route (kills `B09`, `B10`).
4. Under `parts_and_processes_on_two_machines_need_the_accounts_network`: `two_machines_everything_on_one` — `TWO`, `on: "machine:web"`, no network, `portfolio` + `postgres` both on `web` -> accepted (kills `B11`, decision `[44]`).

### `F5` (`fault`) — `tests/src/placement.rs:280-295, 318-334, 519-572, 667-715, 735-754`
Eight instance/vendor/cluster rules have zero test sensitivity (`B12`, `B13`, `B14`, `B18`, `B20`, `B28`, `B29`, `B35` each survived `2263 passed`).

Add 8 targeted cases:
1. `second_instance_of_one_member_stating_no_serves_is_refused`: `cache_and_stream_without_serves` (`part: "cache"` + `part: "stream"`, both Valkey) -> accepted with both instances placed (kills `B12`).
2. `vendor_a_second_environment_names_is_one_of_the_backends`: `backup_of_a_second_environment` (`staging` has `backup: {"cloudflare.r2": ...}`) -> refused `By::Vendors` (kills `B13`).
3. `field_the_supervisor_of_a_machine_cannot_honor_is_refused`: `instance_portless_http_probe` (`keep: {"ready": {"http": "/health"}}` on `instance:sessions`) -> refused `Field::Ready, By::Supervisor(Docker)` (kills `B14`, decision `[224]`).
4. `bucket_takes_the_form_and_member_its_environment_gives`: `hosting_vendor_with_members_rustfs` (`hosting: "vendor", members: ["rustfs"]`) -> `Form::Vendor(Backblaze)` (kills `B18`).
5. `cluster_is_refused_beside_its_requests_and_its_daemons`: add duplicate `forms` (`Field::Forms, By::Twice`) and a daemon omitting `scope` with `keep: {"start": "login"}` (`Field::Start, By::Supervisor(Systemd)`) -> proves `broken` joins under cluster and daemon scope defaults `System` (kills `B20`, `B28`).
6. `share_two_instances_take_alike_is_refused_and_a_named_queue_goes_where_it_is_named`: `second_app_passes_named_queue` (`portfolio` has `db` only, `resize` passes `uploads`, `instance:own` serves `app:resize`) -> `uploads` lands on `own` (kills `B29`).
7. `derived_instance_of_no_machine_is_refused_by_its_requests_and_a_vendors_needs_none`: add `vendor_bucket_alone_on_no_machine` (no apps' processes, only `files: bucket` with `forms: ["backblaze.b2"]` and no machines) -> `Ok` containing the `Form::Vendor(Backblaze)` instance (kills `B35`, decision `[166]`).

### `F6` (`fault`) — `tests/src/catalog.rs:73-114, 125-159, 284-295` and `tests/src/resolver.rs:559-595`
Four catalog/local rules have zero test sensitivity (`B15`: extra property in `DATABASE`, `B16`: `ports(Member::Rustfs)`, `B17`: same-app 2-process port collision in `local`, `B27`: dropping `collided` when `refused` is non-empty each survived `2263 passed`), `reverse_proxy_runs_traefiks_own_image_by_digest` (`catalog.rs:143`) is a change detector pinning exact patch `v3.8.0` while skipping `major(Member::Traefik)` (hiding `P2`), and `extension_postgres_nineteen_cannot_install_is_refused_by_name` (`catalog.rs:289`) tests only the 3 denylisted names (hiding `P4`).

Changes:
- In `catalog.rs:83`, assert `zirbana_catalog::interface(category).properties == vocabulary` directly alongside one end-to-end collision check (kills `B15`).
- In `catalog.rs:152`, add `#[case::rustfs(Member::Rustfs, &[])]` (kills `B16`).
- Delete `catalog.rs:143` (`reverse_proxy_runs_traefiks_own_image_by_digest`) and add `#[case::traefik(Member::Traefik, "ghcr.io/traefik/traefik", 3)]` to `catalog.rs:128` once `P2` is fixed.
- In `catalog.rs:289`, add `#[case::unlisted(r#"["plv8"]"#, &["plv8"])]` once `P4` is fixed.
- In `resolver.rs:579`, add `same_app_two_processes_one_port` (`web` and `api` both port 3000 in `portfolio`, kills `B17`), and in `resolver.rs:560`, include two colliding local processes alongside the failing container and `timescaledb` (kills `B27`).

### `F7` (`fault`) — `tests/src/placement.rs` (10 `&[]` cases) and `tests/src/resolver.rs:657-684`
Ten accepted rows in `placement.rs` (`L340, L397, L465, L493, L500, L563, L595, L606/609/612, L680/681, L726`) call `assert_planned_refuses(&text, &[], ...)` which only checks `Ok(Ok(_))`, accepting empty or corrupt `Placement` outputs, and `every_container_resolves_alike_on_a_mac_and_on_linux` (`resolver.rs:657-684`) checks only Mac==Linux equality and `By::Supervisor(Docker)`, satisfied by constant `Ok(empty)` or `Err([Docker])`.

Changes:
- Split accepted cases out of refusal tables in `placement.rs` and assert the expected `Placement` slice (`instances`, `processes`, or `routes`).
- In `resolver.rs:657-684`, derive the expected `Result<Container<Keep>, NEVec<Refusal>>` from the spec rules (mirroring `every_daemon_naming_no_user_resolves_on_linux_as_it_states`) and assert `mac == want && mac == linux`.

### `F8` (`reduction`) — `tests/src/resolver.rs:184-432`, `tests/src/placement.rs:582-586`, `tests/src/catalog.rs:117-212`
The suite carries 13 serde-default/pass-through rows in `resolver.rs` (`L184-187, L229, L304, L346-347, L409, L414-415, L419-420`), 48 duplicate `#[values(Os::Macos, Os::Linux)]` runs on container-only/OS-neutral tests (`resolver.rs:176-341, 560-590`, `catalog.rs:164, 201`), 3 redundant `keep` rows in `placement.rs:582, 585-586`, and `catalog.rs:120` (`request_is_identified_by_its_owner`), which calls neither `catalog` nor `resolver` and is already caught by 7 tests in `document.rs`/`environments.rs` (`B34` obs).

Changes:
- Delete those 13 rows in `resolver.rs`, the 3 redundant `keep` rows in `placement.rs` (keeping `keep_of_no_field` and `keep_of_its_defaults` for `[172]`), and `catalog::request_is_identified_by_its_owner`.
- Once F7 upgrades `every_container_resolves_alike_on_a_mac_and_on_linux` to a full model check across both OSes, drop `#[values(Os::Macos, Os::Linux)]` from the 7 container-only `rstest`s in `resolver.rs` and from `bare`/`portfolio` in `catalog.rs` (run on `Os::Linux`).

### `F9` (`structure`) — `tests/src/placement.rs` and `tests/src/catalog.rs:401-458`
Six tables encode two tests via mode columns (`bool`/`Option`/dummy `Member::Seaweedfs`: `placement.rs:350, 393, 527, 609, 693`, `resolver.rs:579`), `placement.rs:146-150, 257-258` mutates golden JSON with whitespace-sensitive `.replace(...)`, `placement.rs:561, 726` smuggles a second environment via `}},{{`, `placement.rs:384, 698` branches on magic strings `"web"`/`"db"`, `placement.rs:415-434` spells 8 arithmetic `replicas` cases that belong in 1 property, and `catalog.rs:406, 438-439` uses `.prop_filter` and uniform length draws that rarely hit 47/57/63 and never vary shared queue name lengths.

Changes:
- Split mode-column tables into separate accepted/refused tests (eliminating dummy `Member::Seaweedfs`, `bool`, `Option`) and replace `"web"`/`"db"` with local enums (`enum RouteTarget { Web, Search }`, `enum ExpectedShare { Db, Uploads }`).
- Replace `.replace(...)` and `}},{{` with a small `document_envs(account, apps, envs: &[&str])` helper or `serde_json::Value` mutation.
- Replace `placement.rs:415-434` with one `proptest!` over `replicas in 1u16..=64` and `machines in subsequence(&["box", "edge", "web"][..], 1..=3)` asserting `By::Fewer` when `replicas < machines.len()` and exact `q + (i < r)` counts otherwise.
- In `catalog.rs:404-414`, generate distinct shared-queue names constructively (draw a subset of `["uploads", "inbox"]` assigned to distinct keys, then fill remaining keys with non-shared `Need`) instead of `.prop_filter`.
- In `catalog.rs:437-445`, weight length draws (`prop_oneof!`) toward `limit - 1`, `limit`, `limit + 1`, and add a shared queue name length strategy spanning `45..=50`.

### `F10` (`tooling`) — `tests/src/resolver.rs:499-534`, `tests/src/placement.rs`, `tests/src/catalog.rs`, `.config/nextest.toml:8`
`resolver.rs:500-517` manually duplicates 7 cases across `(Os::Macos, Launchd)` and `(Os::Linux, Systemd)`, `catalog.rs` returns `Box<dyn Error>` in 7 tests instead of a typed `Failure` enum like `placement.rs`/`resolver.rs`, `placement.rs` repeats empty defaults instead of `rstest`'s `#[case(default(...))]` and uses `fn() -> Result<_, Refusal>` closures where `FromStr` / `#[case]` magic conversion suffices, and `.config/nextest.toml:8` applies `slow-timeout = { period = "60s", terminate-after = 3 }` globally to 1 ms unit tests with no `[profile.live]` or `global-timeout`.

Changes:
- Split `resolver.rs:500-517` (the 7 both-OS cases) into `fn daemon_refused_on_both_supervisors(#[case] fields: &str, #[case] faults: &[Field], #[values(Os::Macos, Os::Linux)] system: Os)` deriving `Supervisor` from `system`.
- Add `enum Failure` to `catalog.rs` (matching `placement.rs:25`) and use `#[values(/// macos\n Os::Macos, /// linux\n Os::Linux)]` labels.
- In `.config/nextest.toml`, tighten `[profile.default]` to `slow-timeout = { period = "5s", terminate-after = 3 }` and `global-timeout = "120s"` (live tests already override `slow-timeout` or move to `[profile.live]` with `default-filter = "package(zirbana-live-tests)"`).

## 4. Production Code Faults

- `P1` (`fault`, *(pred)*) — `crates/resolver/src/processes.rs:55-64` (contradicts `docs/DESIGN.md:1392` [161], `docs/DESIGN.md:1407` [176]): `addresses` includes only `derived` routes of `environment` and omits `environment.routes`, so when `production` derives `example.com` and `staging` states `example.com`, `placed(&doc, &staging)` returns `Ok` instead of `Err(Duplicate)`. Fix: include `environment.routes.iter().map(record)` in `addresses` (paired with `within.clone()`), keeping intra-env stated checks to `check` by requiring cross-env clashes or duplicate derived entries.
- `P2` (`fault`, *(pred)*) — `crates/catalog/src/lib.rs:117-122` (contradicts `docs/DESIGN.md:1405` [174]): `major(Member::Traefik)` fails with `ParseIntError` because `crates/catalog/src/traefik.pin` uses `:v3.8.0` and `major` does not strip a leading `'v'`. Fix: `let tag = tag.strip_prefix('v').unwrap_or(tag);` at `crates/catalog/src/lib.rs:121`.
- `P3` (`fault`, *(pred)*) — `crates/resolver/src/environment.rs:73-75` + `crates/resolver/src/parts.rs:124-139` (contradicts `docs/DESIGN.md:1759` [528]): `collided` runs before `proxies(...)` is appended and checks `shares.iter().any(...)`, so Traefik's ports 80/443 (empty `shares`, declared in `crates/catalog/src/lib.rs:108`) never enter `collided`. Fix: compute `proxies` before `collided` and treat `Category::ReverseProxy` instances as always publishing their member's ports (holder subject: `Subject::from(&environment.id)` or a dedicated proxy subject once decided).
- `P4` (`fault`, *(pred)*) — `crates/resolver/src/parts.rs:228` + `crates/catalog/src/lib.rs:127` (contradicts `docs/DESIGN.md:1595` [364], `docs/DESIGN.md:1674` [443]): `requested` filters against the 3-name `UNINSTALLABLE` denylist instead of reading `crates/catalog/src/postgres.extensions` (55 creatable names already committed), silently accepting unlisted extensions like `"plv8"`. *(Caveat: `docs/STANDARD.md:172` row [06] marks decision [443] owed to slice S1; swap `UNINSTALLABLE` for `include_str!("postgres.extensions").lines()` when S1 lands.)*
- *Tracked gaps (not new bugs)*: decision `[531]` (`bucket.public`/`versions` under R2) is tracked by `docs/STANDARD.md:239-240` open rows `[191]` and `[192]`; cluster-only rules by `docs/STANDARD.md:215` row `[123]`; empty lib test harnesses by `docs/STANDARD.md:217` row `[153]`.

---

- **What changed and why**: Nothing changed in the repository (read-only audit).
- **Breaks (all observed on isolated export of `a1067f4`, `cargo nextest run -p zirbana-tests -E 'not test(metrics_match_their_snapshot)'`, 2,263 tests)**:
  - **24 SURVIVED (0/2263 failed)**: `B02` (`parts.rs:125`), `B03` (`parts.rs:127`), `B04` (`processes.rs:76`), `B05` (`processes.rs:99`), `B06` (`processes.rs:53`), `B07` (`processes.rs:56`), `B08` (`processes.rs:87`), `B09` (`environment.rs:48`), `B10` (`processes.rs:48`), `B11` (`environment.rs:71`), `B12` (`parts.rs:163`), `B13` (`parts.rs:86`), `B14` (`parts.rs:110`), `B15` (`catalog/src/lib.rs:69`), `B16` (`catalog/src/lib.rs:107`), `B17` (`local.rs:32`), `B18` (`parts.rs:89`), `B20` (`environment.rs:52`), `B27` (`local.rs:35`), `B28` (`environment.rs:51`), `B29` (`parts.rs:175`), `B30` (`environment.rs:46` — `one_form_twice` vacuous), `B33` (`parts.rs:137`), `B35` (`environment.rs:75`).
  - **3 CAUGHT**: `B19` (`KeyValue` limit `Some(63)` -> caught by `catalog::every_request_is_kept_within_the_limit_of_its_owners_text_and_refused_past_it`), `B31` (0-machine rejects vendor -> caught by `placement::derived_instance_of_no_machine_is_refused_by_its_requests_and_a_vendors_needs_none`), `B34` (`Owner::Display` `.` -> `/` -> caught by 8 tests across `catalog`, `document`, `environments`).
- **Decisions and `docs/STANDARD.md` section 08 rows**: No decision text amended; open rows `[123]`, `[153]`, `[191]`, `[192]` remain open as noted beside `P4` and tracked gaps.
- **Spec lines contradicted**: `docs/DESIGN.md:1392` (`P1`), `docs/DESIGN.md:1405` (`P2`), `docs/DESIGN.md:1407` (`P1`), `docs/DESIGN.md:1759` (`P3`), `docs/DESIGN.md:1595` (`P4`), `docs/DESIGN.md:1674` (`P4`).
- **Unverified**:
  - Runtime reproduction of `P1`, `P2`, `P3`, `P4` (each read from source, not executed in a probe): settle by adding the 4 tests from `F6`/`P1`–`P4` in a scratch check dir and running `cargo nextest run -p zirbana-tests -- placement catalog`.
  - Mutation sensitivity of the remaining `*(pred)*` rows in Section 2: settle in a scratch export of `a1067f4` with `cargo mutants -p zirbana-resolver -p zirbana-catalog -- --test-threads=1`.

