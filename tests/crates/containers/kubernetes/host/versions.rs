use core::assert_matches;
use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;

use futures::future::{join_all, join3};
use jiff::Timestamp;
use k8s_openapi::api::apps::v1::Deployment;
use k8s_openapi::api::core::v1::{Pod, ResourceQuota, ResourceQuotaSpec};
use k8s_openapi::apimachinery::pkg::api::resource::Quantity;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;
use kube::api::{ListParams, PostParams};
use nonempty_collections::nev;
use tokio::time::{sleep, timeout_at};
use zirbana_kubernetes::claims::{AccessMode, Claim, Storage};
use zirbana_kubernetes::program::{Mount, Probe, Program};
use zirbana_kubernetes::proposal::Finding;
use zirbana_kubernetes::sessions::Limits;
use zirbana_kubernetes::versions::{PodState, Progress, Version};
use zirbana_kubernetes::{KubernetesError, Obstacle};
use zirbana_kubernetes_tests::{SharedCluster, cut_after, deadline, project, rule, unique, wait_for};
use zirbana_service_manager::supervision::{Check, Stop};

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn pods(version: &Version) -> Result<usize, KubernetesError> {
    Ok(version.namespace().objects::<Pod>().list(&ListParams::default().labels_from(&version.labels().into_iter().collect())).await?.items.len())
}

async fn concluded(version: &Version) -> Result<Progress, Box<dyn Error + Send + Sync>> {
    let asking = async {
        loop {
            match version.progress().await? {
                Progress::Pending(_) => sleep(Duration::from_millis(500)).await,
                progress => break Ok(progress),
            }
        }
    };
    timeout_at(deadline(), asking).await?
}

fn refused(findings: &[Finding]) -> Vec<&str> {
    let refusals = findings.iter().filter_map(|finding| if let Finding::Refused(failure) = finding { failure.status()?.details.as_ref() } else { None });
    let mut kinds = refusals.map(|details| details.kind.as_str()).collect::<Vec<_>>();
    kinds.sort_unstable();
    kinds
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn copies_that_leave_have_stopped_once_the_version_is_smaller_or_gone() -> Result<(), Box<dyn Error + Send + Sync>> {
    let shared = SharedCluster::of_this_run().await?;
    let version = shared.namespace("copies").await?.version("worker", "r1");
    let slow = Program { stop: Stop { signal: None, within: Duration::from_secs(20) }, ..shared.program("trap 'sleep 2; exit 0' TERM; sleep 300 & wait") };
    version.start(version.workload(&slow), 3, deadline()).await?;
    let started = version.observe().await?.map_or_default(|rollout| rollout.pods.into_iter().map(|pod| (pod.node.is_some(), pod.state)).collect::<Vec<_>>());
    assert_eq!(started, vec![(true, PodState::Ready); 3]);

    version.scale(1, deadline()).await?;
    let smaller = pods(&version).await?;
    version.start(version.workload(&Program { variables: [("RELEASE".to_owned(), b"next".to_vec().into())].into(), ..slow }), 1, deadline()).await?;
    let replaced = pods(&version).await?;
    version.resize(0).await?;
    let emptied = (concluded(&version).await?, pods(&version).await?);
    version.scale(1, deadline()).await?;
    version.end(deadline()).await?;
    assert_eq!((smaller, replaced, emptied, pods(&version).await?), (1, 1, (Progress::Ready, 0), 0));
    Ok(())
}

#[tokio::test]
async fn every_right_a_login_lacks_is_known_before_its_namespace_exists() -> Result<(), Box<dyn Error + Send + Sync>> {
    let shared = SharedCluster::of_this_run().await?;
    let others = [["", "pods"], ["", "services"], ["policy", "poddisruptionbudgets"]].map(|resource| rule(resource, &["*"]));
    let login = shared.login(["apps", "deployments"], &["get", "list", "watch", "patch", "delete"], others).await?;
    let namespace = login.namespace(unique("later"), project("shop")?);
    let version = namespace.version("web", "r1");
    let program = Program { variables: [("GREETING".to_owned(), b"hello".to_vec().into())].into(), ..shared.web("page") };

    let findings = version.propose(&version.workload(&program), 1).await?;
    let absent = findings.iter().filter_map(|finding| if let Finding::Absent(object) = finding { Some(object.name.as_str()) } else { None }).collect::<Vec<_>>();
    assert_eq!((absent, refused(&findings)), (vec![namespace.name()], vec!["deployments", "secrets", "secrets", "secrets"]), "`create` of the version, and `get`, `patch` and `create` of its secret");

    let kinds = [["namespaces"; 6].as_slice(), &["serviceaccounts"; 2]].concat();
    assert_eq!(refused(&namespace.propose().await?), kinds, "`get`, `patch`, `create`, `list`, `watch` and `delete` of the namespace, and two to wait for its account");
    Ok(())
}

#[tokio::test]
async fn a_quota_too_small_for_all_copies_is_known_before_the_start() -> Result<(), Box<dyn Error + Send + Sync>> {
    const QUOTA: &str = "memory";
    let shared = SharedCluster::of_this_run().await?;
    let namespace = shared.namespace("quota").await?;
    let spec = ResourceQuotaSpec { hard: Some([("limits.memory".to_owned(), Quantity("100Mi".to_owned()))].into()), ..ResourceQuotaSpec::default() };
    let quota = ResourceQuota { metadata: ObjectMeta { name: Some(QUOTA.to_owned()), ..ObjectMeta::default() }, spec: Some(spec), status: None };
    let quotas = namespace.objects::<ResourceQuota>();
    quotas.create(&PostParams::default(), &quota).await?;
    wait_for(quotas, QUOTA, |quota: Option<&ResourceQuota>| quota.and_then(|quota| quota.status.as_ref()?.hard.as_ref()).is_some()).await?;

    let version = namespace.version("web", "r1");
    let workload = version.workload(&Program { memory: NonZero::new(64 << 20), ..shared.web("page") });
    let refused = version.propose(&workload, 2).await?;
    let quotas = refused.iter().filter_map(|finding| if let Finding::Quota { allowance, copies } = finding { Some((allowance.quota.as_str(), *copies)) } else { None });
    assert_eq!((quotas.collect::<Vec<_>>(), refused.iter().any(Finding::prevents_start)), (vec![(QUOTA, 2)], true));
    let accepted = version.propose(&workload, 1).await?;
    assert!(!accepted.iter().any(Finding::prevents_start), "{accepted:?}");
    Ok(version.start(workload, 1, deadline()).await?)
}

#[tokio::test]
async fn whoever_asks_later_learns_that_a_version_never_starts_and_waits_for_one_that_did() -> Result<(), Box<dyn Error + Send + Sync>> {
    const LIMIT: Duration = Duration::from_secs(3);
    let [shared, stranger] = [SharedCluster::of_this_run().await?, SharedCluster::of_this_run().await?];
    let namespace = shared.namespace("progress").await?;
    let asked = |version: &Version| stranger.cluster.namespace(namespace.name(), namespace.owner().clone()).version(version.program(), version.id());
    let probed = |readiness: &str| {
        let probe = Probe { check: Check::Command(nev!["sh".to_owned(), "-c".to_owned(), readiness.to_owned()]), interval: Duration::from_secs(1), .. };
        Program { readiness: Some(probe), ready_within: Some(LIMIT), ..shared.program("trap 'exit 0' TERM; sleep 300 & wait") }
    };

    let [unready, broken, cut, served] = ["unready", "broken", "cut", "served"].map(|program| namespace.version(program, "r1"));
    let failed = unready.start(unready.workload(&probed("false")), 1, deadline()).await;
    assert_matches!(failed, Err(KubernetesError::RolloutFailed { obstacle: Obstacle::Unhealthy(_), .. }));
    broken.apply(broken.workload(&shared.program("exit 3")), 0).await?;
    assert_eq!(concluded(&broken).await?, Progress::Ready);
    broken.resize(1).await?;
    let half = cut_after(&shared.cluster, 1).namespace(namespace.name(), namespace.owner().clone()).version(cut.program(), cut.id());
    assert_matches!(half.apply(cut.workload(&probed("true")), 1).await, Err(KubernetesError::Fenced(_)));
    let [unready, broken, half] = [asked(&unready), asked(&broken), asked(&cut)];
    let (unready, broken, half) = join3(concluded(&unready), concluded(&broken), concluded(&half)).await;
    assert_matches!((unready?, broken?, half?), (Progress::Failed(Obstacle::Unhealthy(_)), Progress::Failed(Obstacle::Exited { code: 3, .. }), Progress::Failed(Obstacle::Interrupted)));
    cut.apply(cut.workload(&probed("true")), 1).await?;
    assert_eq!(concluded(&asked(&cut)).await?, Progress::Ready);

    served.start(served.workload(&probed("! test -e /tmp/down")), 1, deadline()).await?;
    let copy = served.observe().await?.and_then(|rollout| rollout.pods.into_iter().next()).ok_or("the version has no copy")?;
    namespace.capture(&copy.name, None, &["touch", "/tmp/down"].map(str::to_owned), None, Limits { .. }).await?;
    let is_down = |deployment: Option<&Deployment>| deployment.and_then(|deployment| deployment.status.as_ref()?.unavailable_replicas) == Some(1);
    wait_for(namespace.objects::<Deployment>(), served.name(), is_down).await?;
    served.apply(served.workload(&probed("false")), 1).await?;
    sleep(2 * LIMIT).await;
    assert_matches!(asked(&served).progress().await?, Progress::Pending(Obstacle::Unhealthy(_)));
    let (patient, impatient) = (asked(&served).is_ready(None).await, asked(&served).is_ready(Some(Timestamp::now())).await);
    assert_matches!((patient, impatient), (Ok(false), Err(KubernetesError::RolloutFailed { obstacle: Obstacle::Unhealthy(_), .. })));
    Ok(())
}

#[tokio::test]
async fn a_version_whose_image_nobody_has_fails_before_its_deadline() -> Result<(), Box<dyn Error + Send + Sync>> {
    let shared = SharedCluster::of_this_run().await?;
    let version = shared.namespace("image").await?.version("web", "r1");
    let image = format!("127.0.0.1:9/missing@sha256:{:064x}", 1).parse()?;
    let started = version.start(version.workload(&Program { image, ..shared.web("page") }), 1, deadline()).await;
    assert_matches!(started, Err(KubernetesError::RolloutFailed { obstacle: Obstacle::Container(_), .. }));
    Ok(())
}

#[tokio::test]
async fn copies_make_way_for_the_next_ones_where_one_node_alone_can_mount_their_claim() -> Result<(), Box<dyn Error + Send + Sync>> {
    let shared = SharedCluster::of_this_run().await?;
    let namespace = shared.namespace("mounts").await?;
    let storage = Storage::Nfs { server: "198.51.100.1".to_owned(), path: "/srv".to_owned(), options: Vec::new() };
    let strategies = [("one", AccessMode::ReadWriteOnce), ("many", AccessMode::ReadWriteMany)].map(async |(name, access)| {
        namespace.provide(&Claim { name: name.to_owned(), access, storage: storage.clone() }).await?;
        let version = namespace.version(name, "r1");
        let mounts = [("/data".to_owned(), Mount { claim: name.to_owned(), .. })].into();
        version.apply(version.workload(&Program { mounts, ..shared.program("sleep 300") }), 1).await?;
        let strategy = namespace.objects::<Deployment>().get(version.name()).await?.spec.strategy;
        Ok::<_, Box<dyn Error + Send + Sync>>(strategy.and_then(|strategy| strategy.type_))
    });
    let strategies = join_all(strategies).await.into_iter().collect::<Result<Vec<_>, _>>()?;
    assert_eq!(strategies, ["Recreate", "RollingUpdate"].map(|strategy| Some(strategy.to_owned())));
    Ok(())
}

#[tokio::test]
async fn a_start_that_was_cut_at_any_request_is_finished_by_the_next() -> Result<(), Box<dyn Error + Send + Sync>> {
    let shared = SharedCluster::of_this_run().await?;
    let namespace = shared.namespace("start").await?;
    let program = Program { variables: BTreeMap::from([("GREETING".to_owned(), b"hello".to_vec().into())]), ..shared.web("page") };
    let starts = (0..8).map(async |changes| {
        let cut = cut_after(&shared.cluster, changes).namespace(namespace.name(), namespace.owner().clone()).version("web", format!("r{changes}"));
        let is_whole = cut.start(cut.workload(&program), 1, deadline()).await.is_ok();
        let version = namespace.version("web", cut.id());
        version.start(version.workload(&program), 1, deadline()).await?;
        let backends = version.backends().await?.ok_or("the version has no service")?;
        Ok::<_, Box<dyn Error + Send + Sync>>((is_whole, backends.cluster.is_empty()))
    });
    let started = join_all(starts).await.into_iter().collect::<Result<Vec<_>, _>>()?;
    assert_matches!(&*started, [(false, false), .., (true, false)] if started.is_sorted());
    Ok(())
}
