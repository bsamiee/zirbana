use core::assert_matches;
use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::join_all;
use jiff::Timestamp;
use k8s_openapi::api::apps::v1::Deployment;
use k8s_openapi::api::core::v1::{Pod, ResourceQuota, ResourceQuotaSpec};
use k8s_openapi::apimachinery::pkg::api::resource::Quantity;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;
use kube::api::{ListParams, PostParams};
use nonempty_collections::nev;
use tokio::time::sleep;
use zirbana_faults::Fault;
use zirbana_kubernetes::claims::{AccessMode, Claim};
use zirbana_kubernetes::program::{Mount, Probe, Program};
use zirbana_kubernetes::proposal::Finding;
use zirbana_kubernetes::versions::{Progress, Version};
use zirbana_kubernetes::{KubernetesError, Obstacle};
use zirbana_kubernetes_tests::{SharedCluster, behind, deadline, eventually, project, start, unique, wait_for};
use zirbana_service_manager::supervision::{Check, Stop};

use crate::host::{claim, give_word};

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn pods(version: &Version) -> Result<usize, KubernetesError> {
    Ok(version.namespace.objects::<Pod>().list(&ListParams::default().labels_from(&version.labels().into_iter().collect())).await?.items.len())
}

async fn concluded(version: &Version) -> Result<Progress, Box<dyn Error + Send + Sync>> {
    eventually(async || match version.progress().await? {
        Progress::Pending(obstacle) => Err(obstacle.to_string().into()),
        progress => Ok(progress),
    })
    .await
}

fn refused(findings: &[Finding]) -> BTreeSet<&str> {
    let refusals = findings.iter().filter_map(|finding| if let Finding::Refused(failure) = finding { failure.status()?.details.as_ref() } else { None });
    refusals.map(|details| details.kind.as_str()).collect()
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [COPIES]

#[tokio::test]
async fn copies_that_leave_have_stopped_once_the_version_is_smaller_or_gone() -> Result<(), Box<dyn Error + Send + Sync>> {
    let (shared, namespace) = SharedCluster::with_namespace("copies").await?;
    let version = namespace.version("worker", "r1");
    let slow = Program { stop: Stop { signal: None, within: Duration::from_secs(20) }, ..shared.program("trap 'sleep 2; exit 0' TERM; sleep 300 & wait") };
    start(&version, version.workload(&slow), 3).await?;
    let started = version.observe().await?.map_or_default(|rollout| rollout.pods.into_iter().map(|pod| (pod.node.is_some(), pod.progress)).collect::<Vec<_>>());
    assert_eq!(started, vec![(true, Progress::Ready); 3]);

    version.resize(1).await?;
    version.wait_ready(deadline()).await?;
    let smaller = pods(&version).await?;
    start(&version, version.workload(&Program { variables: [("RELEASE".to_owned(), b"next".to_vec().into())].into(), ..slow }), 1).await?;
    let replaced = pods(&version).await?;
    version.resize(0).await?;
    let emptied = (concluded(&version).await?, pods(&version).await?);
    version.resize(1).await?;
    version.wait_ready(deadline()).await?;
    version.end(deadline()).await?;
    assert_eq!((smaller, replaced, emptied, pods(&version).await?), (1, 1, (Progress::Ready, 0), 0));
    Ok(())
}

#[tokio::test]
async fn a_copy_makes_way_for_the_next_one_where_one_pod_alone_can_mount_their_claim() -> Result<(), Box<dyn Error + Send + Sync>> {
    let (shared, namespace) = SharedCluster::with_namespace("mounts").await?;
    let claim = Claim { access: AccessMode::ReadWriteOncePod, ..claim() };
    namespace.provide(&claim).await?;
    let version = namespace.version("keeper", "r1");
    for script in ["echo first; sleep 300", "echo second; sleep 300"] {
        let mounts = [("/data".to_owned(), Mount { claim: claim.name.clone(), .. })].into();
        start(&version, version.workload(&Program { mounts, ..shared.program(script) }), 1).await?;
    }
    Ok(())
}

// --- [PROPOSALS]

#[tokio::test]
async fn every_right_a_login_lacks_is_known_before_its_namespace_exists() -> Result<(), Box<dyn Error + Send + Sync>> {
    let shared = SharedCluster::of_this_run().await?;
    let namespace = shared.login("limited")?.namespace(unique("later"), project("shop"));
    let version = namespace.version("web", "r1");
    let program = Program { variables: [("GREETING".to_owned(), b"hello".to_vec().into())].into(), ..shared.web("page") };

    let findings = version.propose(&version.workload(&program), 1).await?;
    let absent = findings.iter().filter_map(|finding| if let Finding::Absent(object) = finding { Some(object.name.as_str()) } else { None }).collect::<Vec<_>>();
    assert_eq!((absent, refused(&findings)), (vec![namespace.name.as_str()], BTreeSet::from(["deployments", "secrets"])), "the login may change deployments, and create none");
    assert_eq!(refused(&namespace.propose().await?), BTreeSet::from(["namespaces", "serviceaccounts"]));
    Ok(())
}

#[tokio::test]
async fn a_quota_too_small_for_all_copies_is_known_before_the_start() -> Result<(), Box<dyn Error + Send + Sync>> {
    const QUOTA: &str = "memory";
    let (shared, namespace) = SharedCluster::with_namespace("quota").await?;
    let spec = ResourceQuotaSpec { hard: Some([("limits.memory".to_owned(), Quantity("100Mi".to_owned()))].into()), ..ResourceQuotaSpec::default() };
    let quota = ResourceQuota { metadata: ObjectMeta { name: Some(QUOTA.to_owned()), ..ObjectMeta::default() }, spec: Some(spec), status: None };
    let quotas = namespace.objects::<ResourceQuota>();
    quotas.create(&PostParams::default(), &quota).await?;
    wait_for(quotas, QUOTA, |quota: Option<&ResourceQuota>| quota.and_then(|quota| quota.status.as_ref()?.hard.as_ref()).is_some()).await?;

    let [version, next] = ["r1", "r2"].map(|id| namespace.version("web", id));
    let program = Program { memory: NonZero::new(64 << 20), ..shared.web("page") };
    let refused = version.propose(&version.workload(&program), 2).await?;
    let quotas = refused.iter().filter_map(|finding| if let Finding::Limited(room) = finding { Some((room.object.name.as_str(), room.copies)) } else { None });
    assert_eq!(quotas.collect::<Vec<_>>(), [(QUOTA, 1)]);
    let accepted = version.propose(&version.workload(&program), 1).await?;
    assert_eq!([&refused, &accepted].map(|findings| findings.iter().any(Finding::prevents_start)), [true, false], "{refused:?} for 2 copies, {accepted:?} for 1");

    let room = async || Ok::<_, KubernetesError>(next.room(&next.workload(&program)).await?.map(|room| room.copies));
    let before = room().await?;
    start(&version, version.workload(&program), 1).await?;
    assert_eq!((before, room().await?), (Some(1), Some(0)), "copies of the next version beside those that run");
    Ok(())
}

// --- [PROGRESS]

#[tokio::test]
async fn whoever_asks_later_learns_why_a_version_never_starts_and_waits_for_one_that_did() -> Result<(), Box<dyn Error + Send + Sync>> {
    const LIMIT: Duration = Duration::from_secs(3);
    let (shared, namespace) = SharedCluster::with_namespace("progress").await?;
    let probed = |readiness: &str| {
        let probe = Probe { check: Check::Command(nev!["sh".to_owned(), "-c".to_owned(), readiness.to_owned()]), interval: Duration::from_secs(1), .. };
        Program { readiness: Some(probe), ready_within: Some(LIMIT), ..shared.program("trap 'exit 0' TERM; sleep 300 & wait") }
    };

    let versions = ["unready", "broken", "missing", "cut"].map(|program| namespace.version(program, "r1"));
    let [unready, broken, missing, cut] = &versions;
    let failed = start(unready, unready.workload(&probed("false")), 1).await;
    assert_matches!(failed, Err(KubernetesError::RolloutFailed { obstacle: Obstacle::Unhealthy(_), .. }));
    broken.apply(broken.workload(&shared.program("exit 3")), 0).await?;
    assert_eq!(concluded(broken).await?, Progress::Ready);
    broken.resize(1).await?;
    let image = format!("127.0.0.1:9/missing@sha256:{:064x}", 1).parse()?;
    missing.apply(missing.workload(&Program { image, ..shared.web("page") }), 1).await?;
    let interrupted = behind(&namespace, &Fault::Unreachable.at(1)).version(&cut.program, &cut.id);
    assert_matches!(interrupted.apply(cut.workload(&probed("true")), 1).await, Err(KubernetesError::Fenced(_)));
    let progress = join_all(versions.iter().map(concluded)).await.into_iter().collect::<Result<Vec<_>, _>>()?;
    assert_matches!(&*progress, [
        Progress::Failed(Obstacle::Unhealthy(_)),
        Progress::Failed(Obstacle::Exited { code: 3, .. }),
        Progress::Failed(Obstacle::Container(_)),
        Progress::Failed(Obstacle::Interrupted)
    ]);
    cut.apply(cut.workload(&probed("true")), 1).await?;
    assert_eq!(concluded(cut).await?, Progress::Ready);

    let served = namespace.version("served", "r1");
    start(&served, served.workload(&probed("! test -e /tmp/word")), 1).await?;
    let copy = served.observe().await?.and_then(|rollout| rollout.pods.into_iter().next()).ok_or("the version has no copy")?;
    give_word(&namespace, &copy.name).await?;
    let is_down = |deployment: Option<&Deployment>| deployment.and_then(|deployment| deployment.status.as_ref()?.unavailable_replicas) == Some(1);
    wait_for(namespace.objects::<Deployment>(), &served.name, is_down).await?;
    served.apply(served.workload(&probed("false")), 1).await?;
    sleep(2 * LIMIT).await;
    assert_matches!(served.progress().await?, Progress::Pending(Obstacle::Unhealthy(_)));
    let (patient, impatient) = (served.is_ready(None).await, served.is_ready(Some(Timestamp::now())).await);
    assert_matches!((patient, impatient), (Ok(false), Err(KubernetesError::RolloutFailed { obstacle: Obstacle::Unhealthy(_), .. })));
    Ok(())
}

#[tokio::test]
async fn a_start_that_was_cut_at_any_request_is_finished_by_the_next() -> Result<(), Box<dyn Error + Send + Sync>> {
    let (shared, namespace) = SharedCluster::with_namespace("start").await?;
    let program = Program { variables: BTreeMap::from([("GREETING".to_owned(), b"hello".to_vec().into())]), ..shared.web("page") };
    let starts = (0..8).map(async |changes| {
        let version = namespace.version("web", format!("r{changes}"));
        let cut = behind(&namespace, &Fault::Unreachable.at(changes)).version(&version.program, &version.id);
        let is_whole = start(&cut, cut.workload(&program), 1).await.is_ok();
        start(&version, version.workload(&program), 1).await?;
        let backends = version.backends().await?;
        Ok::<_, Box<dyn Error + Send + Sync>>((is_whole, backends.cluster.is_empty()))
    });
    let started = join_all(starts).await.into_iter().collect::<Result<Vec<_>, _>>()?;
    assert_matches!(&*started, [(false, false), .., (true, false)] if started.is_sorted());
    Ok(())
}
