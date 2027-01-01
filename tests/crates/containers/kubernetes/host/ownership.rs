use core::assert_matches;
use core::error::Error;
use std::collections::BTreeSet;
use std::io::ErrorKind;

use k8s_openapi::api::core::v1::Service;
use rstest::rstest;
use zirbana_faults::Fault;
use zirbana_kubernetes::program::Program;
use zirbana_kubernetes::tasks::Dispatch;
use zirbana_kubernetes::traffic::{Backend, Origin, StableService, Traffic};
use zirbana_kubernetes::{KubernetesError, Namespace};
use zirbana_kubernetes_tests::{PORT, SharedCluster, behind, deadline, project, start, wait_for};

use crate::host::{claim, prepare, supervise};

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::namespace(async |home: &Namespace, _: &Program| home.cluster.namespace(format!("{}-own", home.name), home.owner.clone()).create(deadline()).await.map(drop))]
#[case::claim(async |home: &Namespace, _: &Program| home.provide(&claim()).await.map(drop))]
#[case::task(async |home: &Namespace, program: &Program| prepare(home, program).await.map(drop))]
#[case::version(async |home: &Namespace, program: &Program| {
    let version = home.version("api", "r1");
    start(&version, version.workload(program), 1).await
})]
#[case::service(async |home: &Namespace, _: &Program| {
    let service = StableService { origin: Origin::Created { port: PORT }, backend: Backend::NOBODY };
    home.publish(&Traffic::default(), &Traffic { services: [("api".to_owned(), service)].into(), ..Traffic::default() }, deadline()).await
})]
#[tokio::test]
async fn what_two_projects_create_at_once_belongs_to_the_first(#[case] create: impl AsyncFn(&Namespace, &Program) -> Result<(), KubernetesError>) -> Result<(), Box<dyn Error + Send + Sync>> {
    let (shared, ours) = SharedCluster::with_namespace("creation").await?;
    let theirs = ours.cluster.namespace(&ours.name, project("billing"));
    let program = shared.web("r1");

    let point = Fault::DelayedRequest.at(0);
    let (late, first) = point.preempt(create(&behind(&ours, &point), &program), create(&theirs, &program)).await;
    first?;
    assert_matches!(late.map(|late| late.map_err(|failure| failure.kind())), Some(Err(ErrorKind::ResourceBusy | ErrorKind::AlreadyExists)));
    assert_matches!(create(&ours, &program).await, Err(KubernetesError::Foreign { .. }));
    Ok(create(&theirs, &program).await?)
}

#[tokio::test]
async fn a_namespace_ends_with_all_of_its_owner_and_with_nothing_of_others() -> Result<(), Box<dyn Error + Send + Sync>> {
    let (shared, ours) = SharedCluster::with_namespace("neighbors").await?;
    assert_eq!(ours.observe().await?.and_then(|status| status.owner), Some(project("shop")));
    let theirs = ours.cluster.namespace(&ours.name, project("billing"));
    let version = theirs.version("api", "r1");
    start(&version, version.workload(&shared.web("r1")), 1).await?;
    let uid = theirs.provide(&claim()).await?.uid;
    supervise(&prepare(&ours, &shared.program("true")).await?, None, Dispatch::Start).await?;

    let taken = ours.version("api", "r1");
    assert_matches!(taken.resize(0).await, Err(KubernetesError::Foreign { .. }));
    assert_matches!(taken.end(deadline()).await, Err(KubernetesError::Foreign { .. }));
    assert_matches!(ours.delete_claim(&claim().name, &uid, deadline()).await, Err(KubernetesError::Foreign { .. }));
    let kinds = match ours.terminate(deadline()).await {
        Err(KubernetesError::Occupied { objects, .. }) => objects.into_iter().map(|object| object.kind).collect::<BTreeSet<_>>(),
        ended => return Err(format!("the namespace of two projects should stay: {ended:?}").into()),
    };
    assert_eq!(kinds, BTreeSet::from(["PersistentVolumeClaim", "Pod", "Service"].map(str::to_owned)));

    assert_eq!(version.observe().await?.map(|rollout| rollout.available), Some(1));
    version.end(deadline()).await?;
    theirs.delete_claim(&claim().name, &uid, deadline()).await?;
    wait_for(theirs.objects::<Service>(), &version.name, |service: Option<&Service>| service.is_none()).await?;

    let uid = ours.provide(&claim()).await?.uid;
    assert_matches!(ours.terminate(deadline()).await, Err(KubernetesError::Occupied { objects, .. }) if objects.iter().map(|object| &object.name).eq([&claim().name]));
    ours.delete_claim(&claim().name, &uid, deadline()).await?;
    ours.terminate(deadline()).await?;
    assert_eq!(ours.observe().await?, None);
    Ok(())
}
