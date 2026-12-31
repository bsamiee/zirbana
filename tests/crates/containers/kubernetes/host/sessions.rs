use core::assert_matches;
use core::error::Error;
use core::num::NonZero;
use core::pin::pin;
use core::time::Duration;
use std::io::ErrorKind;

use futures::{Stream, StreamExt, TryStreamExt};
use tokio::io::AsyncReadExt;
use tokio::time::timeout_at;
use zirbana_kubernetes::KubernetesError;
use zirbana_kubernetes::sessions::{Limits, Line, Selection};
use zirbana_kubernetes_tests::{PORT, SharedCluster, deadline, get_page, pod, run_pod};
use zirbana_terminal::process::{CommandOutput, ExitStatus};

use crate::host::{WAITS_FOR_WORD, give_word};

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn printed(lines: impl Stream<Item = Result<Line, KubernetesError>>) -> Result<Vec<String>, Box<dyn Error + Send + Sync>> {
    let lines = lines.map_ok(|line| String::from_utf8_lossy(line.bytes.trim_ascii_end()).into_owned());
    Ok(timeout_at(deadline(), lines.try_collect()).await??)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_pod_answers_commands_and_connections() -> Result<(), Box<dyn Error + Send + Sync>> {
    const CLOSED: NonZero<u16> = NonZero::new(9).unwrap();
    const INPUT: &[u8] = b"\0\xff\n";
    let (shared, namespace) = SharedCluster::with_namespace("session").await?;
    run_pod(&namespace, &pod("web", &shared.web("page"))).await?;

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
async fn the_log_of_a_program_goes_on_after_its_restart_keeps_what_came_before_and_ends_with_its_pod() -> Result<(), Box<dyn Error + Send + Sync>> {
    const FOLLOWING: Selection = Selection { follow: true, .. };
    let (shared, namespace) = SharedCluster::with_namespace("log").await?;
    let version = namespace.version("worker", "r1");
    version.start(version.workload(&shared.program(WAITS_FOR_WORD)), 1, deadline()).await?;
    let copy = version.observe().await?.and_then(|rollout| rollout.pods.into_iter().next()).ok_or("the version has no copy")?;

    let (followed, restarted) = tokio::join!(printed(namespace.logs(&version.labels(), FOLLOWING).take(2)), give_word(&namespace, &copy.name));
    restarted?;
    assert_eq!(followed?, ["ran"; 2]);
    assert_eq!(printed(namespace.logs(&version.labels(), Selection { .. })).await?, ["ran"; 2]);

    let mut lines = pin!(namespace.pod_logs(&copy.name, FOLLOWING));
    assert_eq!(printed(lines.by_ref().take(2)).await?, ["ran"; 2]);
    version.end(deadline()).await?;
    assert_eq!(printed(lines).await?, [""; 0], "nothing follows once the pod is gone");
    Ok(())
}
