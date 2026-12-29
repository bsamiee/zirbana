use core::error::Error;

use bollard::models::ExecConfig;
use rstest::rstest;
use serde_json::{Value, json};
use zirbana_deployment::DeploymentError;
use zirbana_deployment::ownership::NAMESPACE;
use zirbana_docker::containers::health::Probe;
use zirbana_docker::{DockerError, NotReady, Project, containers::id_of};

use super::cause;
use crate::support::BUSYBOX;
use crate::support::services::LocalServices;

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::nothing_listens(json!({"tcp": 9000}), "exec tail -f /dev/null", Some(1))]
#[case::it_answers(json!({"http": ":9000/health"}), "touch /tmp/health && exec httpd -f -p 9000 -h /tmp", None)]
#[case::it_answers_not_found(json!({"http": ":9000/health"}), "exec httpd -f -p 9000 -h /tmp", Some(22))]
#[case::it_accepts_and_never_answers(json!({"http": ":9000/health"}), "exec nc -lk -p 9000 -e tail -f /dev/null", Some(28))]
#[case::its_second_run_listens(json!({"tcp": 9000}), "mkdir /tmp/ran && exit 37; exec httpd -f -p 9000", None)]
#[tokio::test]
async fn readiness_reports_probe_failures_and_releases_its_container(#[case] mut ready: Value, #[case] script: &str, #[case] refusal: Option<u32>) -> Result<(), Box<dyn Error>> {
    let case = LocalServices::new("ready").await?;
    drop(ready.as_object_mut().ok_or("expected a readiness probe")?.insert("within".to_owned(), json!("10s")));
    let container = json!({ "id": "container:web", "image": BUSYBOX, "command": ["sh", "-c", script], "keep": { "ready": ready } });
    let failure = case.apply(json!({}), json!({ "containers": [container] })).await.err().map(<dyn Error>::downcast::<DeploymentError>).transpose()?;
    let refused = match failure {
        None => None,
        Some(failure) => match cause(&failure) {
            Some(DockerError::NotReady { reason: NotReady::Failed { status, .. }, .. }) => Some(*status),
            _ => return Err(failure.into()),
        },
    };
    let held = case.docker.container(&case.project.container_name("web")).await?.ok_or("the refused container is gone")?;
    let namespace = format!("container:{}", id_of(&held)?);
    let running = held.state.and_then(|state| state.running);
    let listed = case.docker.project_containers(&Project::helper(NAMESPACE)).await?;
    let left = listed.into_iter().filter(|helper| helper.host_config.as_ref().and_then(|host| host.network_mode.as_ref()) == Some(&namespace)).count();
    assert_eq!((refused, running, left), (refusal, Some(refusal.is_none()), 0));
    Ok(())
}

#[tokio::test]
async fn a_restarted_container_must_accept_a_connection_on_its_declared_port() -> Result<(), Box<dyn Error>> {
    let case = LocalServices::new("listening").await?;
    let (port, accepted) = (9000_u16, "/tmp/accepted");
    let script = format!("mkfifo {accepted} && exit 37; exec nc -ll -p {port} -e sh -c 'echo {port} > {accepted}'");
    let container = json!({ "id": "container:web", "image": BUSYBOX, "command": ["sh", "-c", script], "port": port });
    case.apply(json!({}), json!({ "containers": [container] })).await?;
    let held = case.docker.container(&case.project.container_name("web")).await?.ok_or("the server is gone")?;
    let cmd = Some(["timeout", &Probe::default().within.as_secs().to_string(), "head", "-n", "1", accepted].map(str::to_owned).into());
    let output = case.docker.output(id_of(&held)?, ExecConfig { cmd, ..ExecConfig::default() }).await?;
    assert_eq!((held.restart_count, str::from_utf8(&output)?.trim_end().parse::<u16>()?), (Some(1), port));
    Ok(())
}
