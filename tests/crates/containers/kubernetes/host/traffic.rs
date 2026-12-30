use core::assert_matches;
use core::error::Error;
use core::future::ready;
use core::net::{IpAddr, SocketAddr};
use core::num::NonZero;
use core::pin::pin;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;

use futures::TryStreamExt;
use jiff::Timestamp;
use k8s_openapi::api::core::v1::{Pod, Service, ServicePort, ServiceSpec};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;
use k8s_openapi::apimachinery::pkg::util::intstr::IntOrString;
use kube::ResourceExt;
use kube::api::{Patch, PatchParams, PostParams};
use tokio::time::{Instant, sleep, timeout_at};
use zirbana_kubernetes::program::Protocol;
use zirbana_kubernetes::services::{Backend, Origin, StableService};
use zirbana_kubernetes::sessions::{Limits, Selection};
use zirbana_kubernetes::tasks::Dispatch;
use zirbana_kubernetes::traffic::Traffic;
use zirbana_kubernetes::versions::Version;
use zirbana_kubernetes::{KubernetesError, Namespace, ObjectName};
use zirbana_kubernetes_tests::{PORT, SharedCluster, cut_after, deadline, pod, project, wait_ready};

use crate::host::tasks::{ended, start, supervise};

// --- [VALUES] --------------------------------------------------------------------------

const CREATED: Origin = Origin::Created { port: NonZero::new(80).unwrap() };

const SERVICE: &str = "api";

const VISITOR: &str = "visitor";

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn serve(shared: &SharedCluster, namespace: &Namespace, id: &str, copies: u16) -> Result<Version, KubernetesError> {
    let version = namespace.version("web", id);
    version.start(version.workload(&shared.web(id)), copies, deadline()).await?;
    Ok(version)
}

async fn serve_outside(shared: &SharedCluster, namespace: &Namespace) -> Result<Backend, Box<dyn Error + Send + Sync>> {
    const NAME: &str = "outside";
    namespace.objects::<Pod>().create(&PostParams::default(), &pod(NAME, &shared.web(NAME))).await?;
    let address = wait_ready(namespace, NAME).await?.status.and_then(|status| status.pod_ip).ok_or("the pod has no address")?;
    Ok(Backend::External { sockets: [SocketAddr::new(address.parse::<IpAddr>()?, PORT.get())].into(), protocol: Protocol::Http1 })
}

fn backend(version: &Version) -> Backend { Backend::Service { name: version.name().to_owned(), port: PORT } }

fn traffic(services: &[&str], origin: &Origin, backend: &Backend) -> Traffic {
    let service = StableService { origin: origin.clone(), backend: backend.clone() };
    Traffic { services: services.iter().map(|&name| (name.to_owned(), service.clone())).collect(), ..Traffic::default() }
}

async fn wait_leading(namespace: &Namespace, backend: &Backend, services: &[&str]) -> Result<(), Box<dyn Error + Send + Sync>> {
    let want = services.iter().map(|&name| ObjectName { kind: "Service".to_owned(), name: name.to_owned() }).collect::<BTreeSet<_>>();
    let until = deadline();
    loop {
        match namespace.leading(backend).await? {
            leading if leading == want => break Ok(()),
            leading if Instant::now() > until => break Err(format!("{leading:?} lead to {backend:?}").into()),
            _ => sleep(Duration::from_millis(100)).await,
        }
    }
}

async fn wait_answered(namespace: &Namespace, visitors: &BTreeMap<String, String>, page: &str) -> Result<(), Box<dyn Error + Send + Sync>> {
    let selection = Selection { since: Some(Timestamp::now()), follow: true, .. };
    let mut pages = pin!(namespace.logs(visitors, selection).try_filter(|line| ready(line.bytes.trim_ascii_end() == page.as_bytes())));
    timeout_at(deadline(), pages.try_next()).await??.ok_or_else(|| format!("no visitor ever got {page}"))?;
    Ok(())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn visitors_get_an_answer_at_every_moment_of_a_move_into_the_cluster_and_back() -> Result<(), Box<dyn Error + Send + Sync>> {
    let shared = SharedCluster::of_this_run().await?;
    let namespace = shared.namespace("visitors").await?;
    let outside = serve_outside(&shared, &namespace).await?;
    let (first, second, unready) = tokio::join!(serve(&shared, &namespace, "first", 2), serve(&shared, &namespace, "second", 2), serve(&shared, &namespace, "unready", 0));
    let (first, second, unready) = (first?, second?, unready?);
    let created = |backend: &Backend| traffic(&[SERVICE], &CREATED, backend);
    namespace.publish(&Traffic::default(), &created(&outside), deadline()).await?;

    let address = namespace.objects::<Service>().get(SERVICE).await?.spec.and_then(|spec| spec.cluster_ip).ok_or("the service has no address")?;
    let visits = format!("until [ -e /tmp/word ]; do wget -q -T 2 -O - http://{address}/ 2>&1 || echo failed; sleep 0.05; done");
    let visitors = BTreeMap::from([("app".to_owned(), VISITOR.to_owned())]);
    let visitor = namespace.prepare_task(VISITOR, shared.program(&visits).workload(VISITOR, &visitors)).await?;
    start(&namespace, &visitor, deadline(), None).await?;
    wait_answered(&namespace, &visitors, "outside").await?;

    let failed = namespace.publish(&created(&outside), &created(&backend(&unready)), Instant::now() + Duration::from_secs(2)).await;
    assert_eq!(failed.map_err(|failure| failure.kind()), Err(ErrorKind::TimedOut), "no pod of this version answers");
    wait_leading(&namespace, &outside, &[SERVICE]).await?;

    let steps = [(outside.clone(), "outside"), (backend(&first), "first"), (backend(&second), "second"), (outside, "outside")];
    for [(former, _), (next, page)] in steps.array_windows() {
        namespace.publish(&created(former), &created(next), deadline()).await?;
        wait_leading(&namespace, former, &[]).await?;
        wait_answered(&namespace, &visitors, page).await?;
        if *former == backend(&first) {
            first.end(deadline()).await?;
        }
    }
    namespace.capture(VISITOR, None, &["touch".to_owned(), "/tmp/word".to_owned()], None, Limits { .. }).await?;
    assert_eq!(ended(supervise(&visitor, None, Dispatch::Start).await?), Ok((0, None)));
    let output = visitor.output(usize::MAX).await?.unwrap_or_default();
    let mut answers = output.lines().skip_while(|answer| *answer != "outside").collect::<Vec<_>>();
    answers.dedup();
    assert_eq!(answers.iter().copied().collect::<BTreeSet<_>>(), BTreeSet::from(["first", "outside", "second"]), "visitors read in this order: {answers:?}");
    Ok(())
}

#[tokio::test]
async fn traffic_goes_back_from_a_publication_that_was_cut_at_any_request() -> Result<(), Box<dyn Error + Send + Sync>> {
    let shared = SharedCluster::of_this_run().await?;
    let namespace = shared.namespace("publication").await?;
    let outside = serve_outside(&shared, &namespace).await?;
    let version = backend(&serve(&shared, &namespace, "first", 1).await?);
    let (former, next) = (traffic(&[SERVICE], &CREATED, &outside), traffic(&["admin", SERVICE], &CREATED, &version));
    namespace.publish(&Traffic::default(), &former, deadline()).await?;

    for changes in 0.. {
        let cut = cut_after(&shared.cluster, changes).namespace(namespace.name(), namespace.owner().clone());
        let published = cut.publish(&former, &next, deadline()).await;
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
    let shared = SharedCluster::of_this_run().await?;
    let ours = shared.namespace("adoption").await?;
    let theirs = ours.cluster().namespace(ours.name(), project("billing")?);
    let services = ours.objects::<Service>();
    let team = PatchParams::apply("team");
    let selecting = |app: &str| {
        let port = ServicePort { port: 80, target_port: Some(IntOrString::Int(PORT.get().into())), ..ServicePort::default() };
        let spec = ServiceSpec { ports: Some(vec![port]), selector: Some([("app".to_owned(), app.to_owned())].into()), ..ServiceSpec::default() };
        Service { metadata: ObjectMeta { name: Some(SERVICE.to_owned()), ..ObjectMeta::default() }, spec: Some(spec), status: None }
    };
    let selector = async || Ok::<_, KubernetesError>(services.get(SERVICE).await?.spec.and_then(|spec| spec.selector));
    serve_outside(&shared, &ours).await?;
    services.patch(SERVICE, &team, &Patch::Apply(selecting("outside"))).await?;
    let former = selector().await?;
    let version = serve(&shared, &ours, "first", 1).await?;

    let adopted = traffic(&[SERVICE], &Origin::Adopted(ours.adoption(SERVICE).await?), &backend(&version));
    let rival = traffic(&[SERVICE], &Origin::Adopted(theirs.adoption(SERVICE).await?), &Backend::NOBODY);
    ours.publish(&Traffic::default(), &adopted, deadline()).await?;
    assert_eq!(selector().await?, Some(version.labels()));
    assert_matches!(theirs.adoption(SERVICE).await, Err(KubernetesError::Adopted { .. }));
    assert_matches!(theirs.publish(&Traffic::default(), &rival, deadline()).await, Err(KubernetesError::Conflict { object, .. }) if object.name == SERVICE);
    theirs.publish(&rival, &Traffic::default(), deadline()).await?;
    assert_eq!(selector().await?, Some(version.labels()), "a project that never led the service gives nothing back");

    ours.publish(&adopted, &Traffic::default(), deadline()).await?;
    let service = services.get(SERVICE).await?;
    let managers = service.managed_fields().iter().filter_map(|entry| entry.manager.as_deref()).filter(|manager| manager.starts_with(ours.owner().manager())).collect::<Vec<_>>();
    assert_eq!((selector().await?, managers), (former, Vec::new()));
    services.patch(SERVICE, &team, &Patch::Apply(selecting("another"))).await?;
    Ok(())
}
