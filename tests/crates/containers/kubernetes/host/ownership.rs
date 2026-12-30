use core::assert_matches;
use core::error::Error;
use core::net::{Ipv4Addr, SocketAddr};
use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;

use futures::future::{BoxFuture, FutureExt, TryFutureExt};
use k8s_openapi::api::core::v1::Service;
use rstest::rstest;
use zirbana_kubernetes::program::{Program, Protocol};
use zirbana_kubernetes::services::{Backend, Origin, StableService};
use zirbana_kubernetes::tasks::Dispatch;
use zirbana_kubernetes::traffic::Traffic;
use zirbana_kubernetes::{KubernetesError, Namespace};
use zirbana_kubernetes_tests::{PORT, SharedCluster, before_first_change, deadline, project, wait_for};

use crate::host::claims::claim;
use crate::host::tasks::{NAME, prepare, supervise};

// --- [OPERATIONS] ----------------------------------------------------------------------

fn create_namespace(home: Namespace, _: Program) -> BoxFuture<'static, Result<(), KubernetesError>> {
    async move { home.cluster().namespace(format!("{}-own", home.name()), home.owner().clone()).create(deadline()).await }.boxed()
}

fn provide_claim(home: Namespace, _: Program) -> BoxFuture<'static, Result<(), KubernetesError>> { async move { home.provide(&claim()).await.map(drop) }.boxed() }

fn prepare_task(home: Namespace, program: Program) -> BoxFuture<'static, Result<(), KubernetesError>> {
    async move { home.prepare_task(NAME, program.workload(NAME, &BTreeMap::new())).await.map(drop) }.boxed()
}

fn start_version(home: Namespace, program: Program) -> BoxFuture<'static, Result<(), KubernetesError>> {
    async move {
        let version = home.version("api", "r1");
        version.start(version.workload(&program), 1, deadline()).await
    }
    .boxed()
}

fn publish_service(home: Namespace, _: Program) -> BoxFuture<'static, Result<(), KubernetesError>> {
    async move {
        let backend = Backend::External { sockets: [SocketAddr::from((Ipv4Addr::new(192, 0, 2, 10), PORT.get()))].into(), protocol: Protocol::Http1 };
        let service = StableService { origin: Origin::Created { port: PORT }, backend };
        home.publish(&Traffic::default(), &Traffic { services: [("api".to_owned(), service)].into(), ..Traffic::default() }, deadline()).await
    }
    .boxed()
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::namespace(create_namespace)]
#[case::claim(provide_claim)]
#[case::task(prepare_task)]
#[case::version(start_version)]
#[case::service(publish_service)]
#[tokio::test]
async fn what_two_projects_create_at_once_belongs_to_the_first(#[case] create: fn(Namespace, Program) -> BoxFuture<'static, Result<(), KubernetesError>>) -> Result<(), Box<dyn Error + Send + Sync>> {
    let shared = SharedCluster::of_this_run().await?;
    let ours = shared.namespace("creation").await?;
    let theirs = ours.cluster().namespace(ours.name(), project("billing")?);
    let program = shared.web("r1");
    let (rival, rivals) = (theirs.clone(), program.clone());
    let interrupted = before_first_change(&shared.cluster, move || create(rival.clone(), rivals.clone()).err_into());

    let late = create(interrupted.namespace(ours.name(), ours.owner().clone()), program.clone()).await;
    assert_matches!(late.map_err(|failure| failure.kind()), Err(ErrorKind::ResourceBusy | ErrorKind::AlreadyExists));
    assert_matches!(create(ours, program.clone()).await, Err(KubernetesError::Foreign { .. }));
    Ok(create(theirs, program).await?)
}

#[tokio::test]
async fn a_namespace_ends_with_all_of_its_owner_and_with_nothing_of_others() -> Result<(), Box<dyn Error + Send + Sync>> {
    let shared = SharedCluster::of_this_run().await?;
    let ours = shared.namespace("neighbors").await?;
    assert_eq!(ours.observe().await?.and_then(|status| status.owner), Some(project("shop")?));
    let theirs = ours.cluster().namespace(ours.name(), project("billing")?);
    let program = shared.web("r1");
    start_version(theirs.clone(), program).await?;
    let uid = theirs.provide(&claim()).await?.uid;
    supervise(&prepare(&ours, &shared.program("true")).await?, None, Dispatch::Start).await?;

    let version = ours.version("api", "r1");
    assert_matches!(version.scale(0, deadline()).await, Err(KubernetesError::Foreign { .. }));
    assert_matches!(version.end(deadline()).await, Err(KubernetesError::Foreign { .. }));
    assert_matches!(ours.delete_claim(&claim(), &uid, deadline()).await, Err(KubernetesError::Foreign { .. }));
    let kinds = match ours.terminate(deadline()).await {
        Err(KubernetesError::Shared { objects, .. }) => objects.into_iter().map(|object| object.kind).collect::<BTreeSet<_>>(),
        ended => return Err(format!("the namespace of two projects should stay: {ended:?}").into()),
    };
    assert_eq!(kinds, BTreeSet::from(["PersistentVolumeClaim", "Pod", "Service"].map(str::to_owned)));

    let version = theirs.version("api", "r1");
    assert_eq!(version.observe().await?.map(|rollout| rollout.available), Some(1));
    version.end(deadline()).await?;
    theirs.delete_claim(&claim(), &uid, deadline()).await?;
    wait_for(theirs.objects::<Service>(), version.name(), |service: Option<&Service>| service.is_none()).await?;

    let uid = ours.provide(&claim()).await?.uid;
    assert_matches!(ours.terminate(deadline()).await, Err(KubernetesError::Retained { claims, .. }) if claims.iter().map(|object| &object.name).eq([&claim().name]));
    ours.delete_claim(&claim(), &uid, deadline()).await?;
    ours.terminate(deadline()).await?;
    assert_eq!(ours.observe().await?, None);
    Ok(())
}
