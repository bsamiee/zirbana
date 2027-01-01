use core::assert_matches;
use core::error::Error;
use core::future::ready;
use core::net::{IpAddr, SocketAddr};
use core::num::NonZero;
use core::pin::pin;
use core::time::Duration;
use std::collections::BTreeSet;
use std::io::ErrorKind;

use futures::TryStreamExt;
use jiff::Timestamp;
use k8s_openapi::api::core::v1::{Service, ServicePort, ServiceSpec};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;
use k8s_openapi::apimachinery::pkg::util::intstr::IntOrString;
use kube::ResourceExt;
use kube::api::{Patch, PatchParams};
use tokio::time::{Instant, timeout_at};
use zirbana_kubernetes::program::Protocol;
use zirbana_kubernetes::services::{Backend, Origin, StableService};
use zirbana_kubernetes::sessions::Selection;
use zirbana_kubernetes::traffic::Traffic;
use zirbana_kubernetes::versions::Version;
use zirbana_kubernetes::{KubernetesError, Namespace, ObjectName};
use zirbana_kubernetes_tests::{PORT, SharedCluster, cut_after, deadline, eventually, pod, project, run_pod, start};

use crate::host::{TASK, begin, finish};

// --- [VALUES] --------------------------------------------------------------------------

const CREATED: Origin = Origin::Created { port: NonZero::new(80).unwrap() };

const SERVICE: &str = "api";
const OUTSIDE: &str = "outside";

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn wait_leading(namespace: &Namespace, backend: &Backend, services: &[&str]) -> Result<(), Box<dyn Error + Send + Sync>> {
    let want = services.iter().map(|&name| ObjectName { kind: "Service".to_owned(), name: name.to_owned() }).collect::<BTreeSet<_>>();
    eventually(async || {
        let leading = namespace.leading(backend).await?;
        Ok((leading == want).ok_or_else(|| format!("{leading:?} lead to {backend:?}"))?)
    })
    .await
}

async fn wait_answered(namespace: &Namespace, page: &str) -> Result<(), Box<dyn Error + Send + Sync>> {
    let selection = Selection { since: Some(Timestamp::now()), follow: true, .. };
    let mut pages = pin!(namespace.pod_logs(TASK, selection).try_filter(|printed| ready(printed.line.text() == page)));
    timeout_at(deadline(), pages.try_next()).await??.ok_or_else(|| format!("no visitor ever got {page}"))?;
    Ok(())
}

// --- [FIXTURES] ------------------------------------------------------------------------

async fn serve(shared: &SharedCluster, namespace: &Namespace, id: &str, copies: u16) -> Result<Version, KubernetesError> {
    let version = namespace.version("web", id);
    start(&version, version.workload(&shared.web(id)), copies).await?;
    Ok(version)
}

async fn serve_outside(shared: &SharedCluster, namespace: &Namespace) -> Result<Backend, Box<dyn Error + Send + Sync>> {
    let pod = run_pod(namespace, &pod(OUTSIDE, &shared.web(OUTSIDE))).await?;
    let address = pod.status.and_then(|status| status.pod_ip).ok_or("the pod has no address")?;
    Ok(Backend::External { sockets: [SocketAddr::new(address.parse::<IpAddr>()?, PORT.get())].into(), protocol: Protocol::Http1 })
}

fn backend(version: &Version) -> Backend { Backend::Service { name: version.name.clone(), port: PORT } }

fn traffic(services: &[&str], origin: &Origin, backend: &Backend) -> Traffic {
    let service = StableService { origin: origin.clone(), backend: backend.clone() };
    Traffic { services: services.iter().map(|&name| (name.to_owned(), service.clone())).collect(), ..Traffic::default() }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn visitors_get_an_answer_at_every_moment_of_a_move_into_the_cluster_and_back() -> Result<(), Box<dyn Error + Send + Sync>> {
    let (shared, namespace) = SharedCluster::with_namespace("visitors").await?;
    let outside = serve_outside(&shared, &namespace).await?;
    let (first, second, unready) = tokio::join!(serve(&shared, &namespace, "first", 2), serve(&shared, &namespace, "second", 2), serve(&shared, &namespace, "unready", 0));
    let (first, second, unready) = (first?, second?, unready?);
    let created = |backend: &Backend| traffic(&[SERVICE], &CREATED, backend);
    namespace.publish(&Traffic::default(), &created(&outside), deadline()).await?;

    let address = namespace.objects::<Service>().get(SERVICE).await?.spec.and_then(|spec| spec.cluster_ip).ok_or("the service has no address")?;
    let visits = format!("until [ -e /tmp/word ]; do wget -q -T 2 -O - http://{address}/ 2>&1 || echo failed; sleep 0.05; done");
    let visitor = begin(&namespace, &shared.program(&visits)).await?;
    wait_answered(&namespace, OUTSIDE).await?;

    let failed = namespace.publish(&created(&outside), &created(&backend(&unready)), Instant::now() + Duration::from_secs(2)).await;
    assert_eq!(failed.map_err(|failure| failure.kind()), Err(ErrorKind::TimedOut), "no pod of this version answers");
    wait_leading(&namespace, &outside, &[SERVICE]).await?;

    let steps = [(outside.clone(), OUTSIDE), (backend(&first), "first"), (backend(&second), "second"), (outside, OUTSIDE)];
    for [(former, _), (next, page)] in steps.array_windows() {
        namespace.publish(&created(former), &created(next), deadline()).await?;
        wait_leading(&namespace, former, &[]).await?;
        wait_answered(&namespace, page).await?;
        if *former == backend(&first) {
            first.end(deadline()).await?;
        }
    }
    let output = finish(&namespace, &visitor).await?;
    let mut answers = output.lines().skip_while(|answer| *answer != OUTSIDE).collect::<Vec<_>>();
    answers.dedup();
    assert_eq!(answers.iter().copied().collect::<BTreeSet<_>>(), BTreeSet::from(["first", OUTSIDE, "second"]), "visitors read in this order: {answers:?}");
    Ok(())
}

#[tokio::test]
async fn traffic_goes_back_from_a_publication_that_was_cut_at_any_request() -> Result<(), Box<dyn Error + Send + Sync>> {
    let (shared, namespace) = SharedCluster::with_namespace("publication").await?;
    let outside = serve_outside(&shared, &namespace).await?;
    let version = backend(&serve(&shared, &namespace, "first", 1).await?);
    let (former, next) = (traffic(&[SERVICE], &CREATED, &outside), traffic(&["admin", SERVICE], &CREATED, &version));
    namespace.publish(&Traffic::default(), &former, deadline()).await?;

    for changes in 0.. {
        let published = cut_after(&namespace, changes).publish(&former, &next, deadline()).await;
        namespace.publish(&next, &former, deadline()).await?;
        wait_leading(&namespace, &version, &[]).await?;
        wait_leading(&namespace, &outside, &[SERVICE]).await?;
        match published {
            Ok(()) => break,
            Err(failure) => assert_matches!(failure, KubernetesError::Fenced(_), "after {changes} changes"),
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_service_somebody_else_made_follows_one_project_and_goes_back() -> Result<(), Box<dyn Error + Send + Sync>> {
    let (shared, ours) = SharedCluster::with_namespace("adoption").await?;
    let theirs = ours.cluster.namespace(&ours.name, project("billing")?);
    let services = ours.objects::<Service>();
    let team = PatchParams::apply("team");
    let selecting = |app: &str| {
        let port = ServicePort { port: 80, target_port: Some(IntOrString::Int(PORT.get().into())), ..ServicePort::default() };
        let spec = ServiceSpec { ports: Some(vec![port]), selector: Some([("app".to_owned(), app.to_owned())].into()), ..ServiceSpec::default() };
        Patch::Apply(Service { metadata: ObjectMeta { name: Some(SERVICE.to_owned()), ..ObjectMeta::default() }, spec: Some(spec), status: None })
    };
    let selector = async || Ok::<_, KubernetesError>(services.get(SERVICE).await?.spec.and_then(|spec| spec.selector));
    serve_outside(&shared, &ours).await?;
    services.patch(SERVICE, &team, &selecting(OUTSIDE)).await?;
    let former = selector().await?;
    let version = serve(&shared, &ours, "first", 1).await?;

    let adopted = traffic(&[SERVICE], &ours.adoption(SERVICE).await?, &backend(&version));
    let rival = traffic(&[SERVICE], &theirs.adoption(SERVICE).await?, &Backend::NOBODY);
    ours.publish(&Traffic::default(), &adopted, deadline()).await?;
    assert_eq!(selector().await?, Some(version.labels()));
    assert_matches!(theirs.adoption(SERVICE).await, Err(KubernetesError::Exists { .. }));
    assert_matches!(theirs.publish(&Traffic::default(), &rival, deadline()).await, Err(KubernetesError::Exists { object, .. }) if object.name == SERVICE);
    theirs.publish(&rival, &Traffic::default(), deadline()).await?;
    assert_eq!(selector().await?, Some(version.labels()), "a project that never led the service gives nothing back");

    ours.publish(&adopted, &Traffic::default(), deadline()).await?;
    let service = services.get(SERVICE).await?;
    let managers = service.managed_fields().iter().filter_map(|entry| entry.manager.as_deref()).filter(|manager| manager.starts_with(ours.owner.manager())).collect::<Vec<_>>();
    assert_eq!((selector().await?, managers), (former, Vec::new()));
    services.patch(SERVICE, &team, &selecting("another")).await?;
    Ok(())
}
