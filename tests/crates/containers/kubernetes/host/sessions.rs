use core::assert_matches;
use core::error::Error;
use core::num::NonZero;
use core::pin::pin;
use core::time::Duration;
use std::io::ErrorKind;

use futures::{StreamExt, TryStreamExt};
use k8s_openapi::api::core::v1::Pod;
use kube::ResourceExt;
use kube::api::{ListParams, PostParams};
use tokio::io::AsyncReadExt;
use tokio::time::timeout_at;
use zirbana_kubernetes::KubernetesError;
use zirbana_kubernetes::sessions::{Limits, Selection};
use zirbana_kubernetes_tests::{PORT, SharedCluster, deadline, get_page, pod, wait_ready};
use zirbana_terminal::process::{CommandOutput, ExitStatus};

use crate::host::tasks::WAITS_FOR_WORD;

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_pod_answers_commands_and_connections() -> Result<(), Box<dyn Error + Send + Sync>> {
    const CLOSED: NonZero<u16> = NonZero::new(9).unwrap();
    const INPUT: &[u8] = b"\0\xff\n";
    let shared = SharedCluster::of_this_run().await?;
    let namespace = shared.namespace("session").await?;
    namespace.objects::<Pod>().create(&PostParams::default(), &pod("web", &shared.web("page"))).await?;
    wait_ready(&namespace, "web").await?;

    let sh = |script: &str| ["sh", "-c", script].map(str::to_owned);
    let output = namespace.capture("web", None, &sh("cat; echo problem >&2; exit 4"), Some(INPUT), Limits { .. }).await?;
    assert_eq!(output, CommandOutput { status: ExitStatus::Exited(4), stdout: INPUT.to_vec(), stderr: b"problem\n".to_vec() });
    assert_matches!(namespace.capture("web", None, &sh("echo 123456"), None, Limits { bytes: 4, .. }).await, Err(KubernetesError::OutputLimit { limit: 4, .. }));
    assert_matches!(namespace.capture("web", None, &sh("sleep 5"), None, Limits { within: Duration::from_secs(1), .. }).await, Err(KubernetesError::TimedOut { .. }));
    assert_matches!(namespace.capture("web", None, &["/missing".to_owned()], None, Limits { .. }).await, Err(KubernetesError::Command { .. }));

    assert_eq!(get_page(namespace.port("web", PORT).await?).await?, "page");
    let refused = namespace.port("web", CLOSED).await?.read_to_end(&mut Vec::new()).await;
    assert_eq!(refused.map_err(|failure| failure.kind()), Err(ErrorKind::ConnectionRefused));
    Ok(())
}

#[tokio::test]
async fn the_log_of_a_program_goes_on_after_its_restart_and_keeps_what_came_before() -> Result<(), Box<dyn Error + Send + Sync>> {
    let shared = SharedCluster::of_this_run().await?;
    let namespace = shared.namespace("log").await?;
    let version = namespace.version("worker", "r1");
    version.start(version.workload(&shared.program(WAITS_FOR_WORD)), 1, deadline()).await?;
    let pods = namespace.objects::<Pod>().list(&ListParams::default()).await?;
    let [pod] = &*pods.items else { return Err(format!("one copy should run: {pods:?}").into()) };

    let following = timeout_at(deadline(), namespace.logs(&version.labels(), Selection { follow: true, .. }).take(2).try_collect::<Vec<_>>());
    let name = pod.name_any();
    let restart = ["touch", "/tmp/word"].map(str::to_owned);
    let (followed, restarted) = tokio::join!(following, namespace.capture(&name, None, &restart, None, Limits { .. }));
    restarted?;
    let stored = timeout_at(deadline(), namespace.logs(&version.labels(), Selection { .. }).try_collect::<Vec<_>>()).await??;
    let printed = [followed??, stored].map(|lines| lines.into_iter().map(|line| line.bytes.trim_ascii_end().to_vec()).collect::<Vec<_>>());
    assert_eq!(printed, [vec![b"ran".to_vec(); 2], vec![b"ran".to_vec(); 2]]);
    Ok(())
}

#[tokio::test]
async fn whoever_follows_the_log_of_one_pod_is_done_once_it_is_gone() -> Result<(), Box<dyn Error + Send + Sync>> {
    let shared = SharedCluster::of_this_run().await?;
    let namespace = shared.namespace("pod-log").await?;
    let version = namespace.version("worker", "r1");
    version.start(version.workload(&shared.program(WAITS_FOR_WORD)), 1, deadline()).await?;
    let pods = namespace.objects::<Pod>().list(&ListParams::default()).await?;
    let [pod] = &*pods.items else { return Err(format!("one copy should run: {pods:?}").into()) };

    let mut lines = pin!(namespace.pod_logs(&pod.name_any(), Selection { follow: true, .. }));
    let first = timeout_at(deadline(), lines.try_next()).await??;
    assert_eq!(first.map(|line| line.bytes.trim_ascii_end().to_vec()), Some(b"ran".to_vec()));
    version.end(deadline()).await?;
    assert_eq!(timeout_at(deadline(), lines.try_next()).await??, None);
    Ok(())
}
