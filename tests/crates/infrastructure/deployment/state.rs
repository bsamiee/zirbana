use core::assert_matches;
use std::collections::{BTreeMap, BTreeSet};

use rstest::rstest;
use serde_json::Map;
use uuid::Uuid;
use zirbana::literal;
use zirbana::machine::Machine;
use zirbana::reference::{Address, Origin, Segment};
use zirbana::resource::Identity;
use zirbana_accounts_tests::Outcome;
use zirbana_compute::machines;
use zirbana_declarations::{Process, app, backend, bucket, container, daemon, environment, image, postgres, volume};
use zirbana_deployment::definition::disclosure::Kept;
use zirbana_deployment::state::Snapshot;
use zirbana_deployment::state::availability::Availability;
use zirbana_deployment::state::copies::{DataCopy, PublishedCopy};
use zirbana_deployment::state::replicas::Service;
use zirbana_deployment::state::work::Work;
use zirbana_deployment::state::work::continuity::{Load, LoadStage};
use zirbana_deployment::state::work::lifecycle::{MachineAddition, MachineChange, MachineOperation};
use zirbana_deployment::state::work::machines::MachineOrder;
use zirbana_placement::services::{BucketPolicy, ShareKind};
use zirbana_provisioning::execution::Ledger;
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::{self, Record, Request};
use zirbana_state::{Scope, StateFailure};

use crate::aliases::HOST_KEY;
use crate::environments::{Checkout, bought, declared, holder, member, object, placed, served_image};
use crate::ownership::share;
use crate::suppliers::vps;
use crate::{closed, server};

// --- [FIXTURES] ------------------------------------------------------------------------

fn reads_back(work: &Work) -> Outcome {
    let mut stored = serde_json::to_value(work)?;
    assert_eq!(serde_path_to_error::deserialize::<_, Work>(stored.clone())?, *work, "{stored}");
    stored.as_object_mut().into_iter().flat_map(Map::values_mut).for_each(|settings| settings["mirrored"] = true.into());
    assert_matches!(serde_path_to_error::deserialize::<_, Work>(stored), Err(refusal) if refusal.to_string().contains("mirrored"), "an unknown setting of {work:?}");
    Ok(())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::never_ordered(None, Availability::Absent)]
#[case::added(Some(MachineAddition::Capacity.into()), Availability::Active)]
#[case::given_back(Some(MachineChange::Retirement.into()), Availability::Absent)]
#[case::whose_retirement_was_taken_back(Some(MachineChange::Retirement.into()), Availability::Active)]
fn a_member_of_a_pool_is_gone_only_once_it_has_no_server(#[case] last: Option<MachineOperation>, #[case] want: Availability) -> Outcome {
    let declared = declared(environment("production").machines(closed("web")))?.machines.pop().ok_or("no machine is declared")?;
    let machine = Machine { pool: Some(literal!(Id<MachinePool>, "burst")), ..declared };
    let (address, mut state) = (Address::from(&machine.id), Snapshot::default());
    let server = (want == Availability::Active).then(|| Request::completed(MachineOrder::from(&machine), bought(object::<machines::Machine>(None, "web-1"), ())));
    server.into_iter().for_each(|request| state.place(&address, request));
    last.into_iter().for_each(|operation| state.place(&address.operation(), Request::completed(operation, ())));
    assert_eq!(state.availability(&machine), want);
    Ok(())
}

#[rstest]
#[case::at_the_new_place("cluster:main", 1, Some(1), (false, false))]
#[case::at_the_former_place_once_the_release_is_over("machine:web", 1, None, (true, true))]
#[case::of_other_contents("cluster:main", 2, Some(1), (true, false))]
fn an_app_that_moves_with_the_same_contents_has_former_copies_at_its_former_place_alone(#[case] on: &str, #[case] release: u128, #[case] next: Option<u128>, #[case] want: (bool, bool)) -> Outcome {
    let copy = member(Uuid::from_u128(release), on, Service::Serving)?;
    let replicas = placed("cluster:main", 2, Some(copy.clone()))?;
    assert_eq!((replicas.is_former(&copy, next.map(Uuid::from_u128)), replicas.left().next().is_some()), want, "whether the copy is former, and whether its process left the place");
    Ok(())
}

#[tokio::test]
async fn a_deployment_removes_a_container_and_leaves_what_others_record_about_it() -> Outcome {
    let (checkout, search) = (Checkout::declaring(&backend("tools"))?, "container:search".parse::<Address>()?);
    checkout.update(|state| [&search, &search.operation()].map(|address| state.place(address, Request::completed((), ())))).await?;
    let draining = checkout.state().await?.record(&search.operation()).cloned();

    let deployment = checkout.store.open(&checkout.environment, Scope::everything().except([Segment::Operation]), &holder()).await?;
    let mut removed = Record::default();
    removed.place(Request { action: Action::Remove, ..Request::completed((), ()) });
    deployment.write(&search, removed).await?;
    deployment.release().await?;
    let state = checkout.state().await?;
    assert_eq!((state.record(&search).map(Record::is_vacant), state.record(&search.operation())), (Some(true), draining.as_ref()));
    Ok(())
}

#[tokio::test]
async fn a_finished_load_publishes_its_copy_once_and_not_on_each_later_write_of_its_record() -> Outcome {
    let (checkout, address) = (Checkout::declaring(&backend("tools"))?, Address::from(Segment::Backup).child(Segment::Order(Uuid::from_u128(7))));
    let published = PublishedCopy { resources: BTreeMap::new(), schedules: None, expires: None };
    let load = Request::open(Load { published: published.clone(), .. }, LoadStage::Forgetting { databases: BTreeMap::new(), cleared: BTreeMap::new() });
    let mut record = Record::default();
    record.place(Request { outcome: Some(record::Outcome { at: load.at, result: Ok(Outputs::default()) }), ..load });

    let claim = checkout.store.open(&checkout.environment, Scope::everything(), &holder()).await?;
    claim.write(&address, record.clone()).await?;
    let copy = claim.update(|state| Ok::<_, StateFailure>(state.copy.take())).await?;
    record.protect(true);
    claim.write(&address, record).await?;
    claim.release().await?;
    assert_eq!((copy, checkout.state().await?.copy), (Some(DataCopy::Published(published)), None));
    Ok(())
}

#[tokio::test]
async fn the_state_of_a_preview_is_read_and_unlocked_by_its_name() -> Outcome {
    let (checkout, preview, web) = (Checkout::declaring(&backend("tools").environments(environment("production")))?, literal!(Name, "pr-7-1f3a"), literal!(Id<Machine>, "web"));
    let claim = checkout.partition([checkout.document.backend.as_ref(), ".previews", preview.as_ref()]).claim::<Address, Snapshot>(Scope::everything(), &holder()).await?;
    let mut state = Snapshot::default();
    state.hosts.insert(web.clone(), HOST_KEY.to_owned());
    claim.set(Address::from(&web), Some(state.clone())).await?;

    let operator = checkout.operator()?;
    let inspected = operator.inspect(&preview).await?;
    assert_eq!((inspected.state.map(|record| record.contents.hosts.clone()), inspected.holders), (Some(state.hosts), vec![holder()]));
    assert_eq!(operator.unlock(&preview, &[]).await?.removed, [holder()]);
    Ok(())
}

// --- [RECORDS]

#[rstest]
#[case::a_database_the_engine_makes("app:shop/database:db", ShareKind::Database { extensions: BTreeSet::new(), structure: None, .. }, Origin::Create)]
#[case::a_bucket_taken_over("app:shop/bucket:media", ShareKind::Bucket(BucketPolicy::default()), Origin::Adopt { id: "media".to_owned(), mark: Some(Uuid::from_u128(7)) })]
#[case::a_prefix_only_read("app:shop/kv:login", ShareKind::Prefix, Origin::Existing("login".to_owned()))]
#[case::a_registered_client("app:shop/identity:login", ShareKind::Identity(Identity { .. }), Origin::Create)]
fn a_recorded_share_comes_back_as_it_was_and_refuses_an_unknown_setting(#[case] owner: &str, #[case] kind: ShareKind, #[case] origin: Origin) -> Outcome {
    reads_back(&share(owner, "shop", origin, kind)?.into())
}

#[test]
fn a_recorded_request_of_a_plan_comes_back_as_it_was_and_refuses_an_unknown_setting() -> Outcome {
    let files = volume("files").owner("1000").mode("0770");
    let search = container("search", served_image("search")).mounts("/files", &files);
    let shop = app("shop", image(served_image("shop"))).resources("db", postgres()).resources("media", bucket("media")).processes("web", Process::new());
    let production = environment("production").machines(server("vps", vps())).daemons(daemon("sync", ["/bin/sync"])).containers(search).volumes(files);
    Checkout::with_suppliers(&backend("studio").environments(production).apps(shop), async |checkout| {
        let plan = checkout.inspect().await?;
        let Some(Kept(changes)) = &plan.graph else { return Err(plan.to_string().into()) };
        let recorded = ["app:shop/process:web", "app:shop/database:db", "bucket:media", "container:search", "daemon:sync", "volume:files"];
        recorded.into_iter().try_for_each(|address| reads_back(&changes.find(&address.parse()?).ok_or_else(|| plan.to_string())?.work))
    })
}
