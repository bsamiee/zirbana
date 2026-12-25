use core::error::Error;
use std::collections::HashMap;

use bollard::query_parameters::ListContainersOptions;
use rstest::rstest;
use serde_json::json;
use zirbana_deployment::ownership::NAMESPACE;
use zirbana_docker::{DockerError, Label, NotReady, Project};

use super::cause;
use crate::support::BUSYBOX;
use crate::support::services::{LocalServices, deployment_failure};

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::it_listens_late("tcp", "9000", "20s", "sleep 1; exec httpd -f -p 9000", None)]
#[case::nothing_listens("tcp", "9000", "10s", "exec sleep 600", Some(("nc", 1)))]
#[case::it_answers("http", r#"":9000/health""#, "20s", "touch /tmp/health && exec httpd -f -p 9000 -h /tmp", None)]
#[case::it_answers_not_found("http", r#"":9000/health""#, "10s", "exec httpd -f -p 9000 -h /tmp", Some(("curl", 22)))]
#[case::it_accepts_and_never_answers("http", r#"":9000/health""#, "10s", "exec nc -lk -p 9000 -e sleep 600", Some(("curl", 28)))]
#[case::its_second_run_listens("tcp", "9000", "20s", "mkdir /tmp/ran && exit 37; exec httpd -f -p 9000", None)]
#[tokio::test]
async fn a_container_counts_as_started_once_its_probe_passes_and_names_what_refused_it(
    #[case] probe: &str,
    #[case] target: &str,
    #[case] within: &str,
    #[case] script: &str,
    #[case] refusal: Option<(&str, i64)>,
) -> Result<(), Box<dyn Error>> {
    let case = LocalServices::new("ready").await?;
    let ready = format!(r#"{{"{probe}":{target},"within":"{within}"}}"#).parse::<serde_json::Value>()?;
    let container = json!({ "id": "container:web", "image": BUSYBOX, "command": ["sh", "-c", script], "keep": { "ready": ready } });
    let failure = deployment_failure(case.apply(json!({}), json!({ "containers": [container] })).await);
    let refused = failure.as_ref().map(|failure| match cause(failure) {
        Some(DockerError::NotReady { reason: NotReady::Failed { command, status, .. }, .. }) => Ok((command.split(' ').next().unwrap_or_default().to_owned(), *status)),
        _ => Err(format!("{failure:?}")),
    });
    let refused = refused.transpose()?;
    let held = case.docker.container(&case.project.container_name("web")).await?.ok_or("the refused container is gone")?;
    let running = held.state.and_then(|state| state.running);
    let namespace = format!("container:{}", held.id.ok_or("Docker omitted an ID")?);
    let helpers = HashMap::from([("label".to_owned(), vec![format!("{}={}", NAMESPACE.key(Label::Project), Project::helper(NAMESPACE))])]);
    let listed = case.docker.api().list_containers(Some(ListContainersOptions { all: true, filters: Some(helpers), ..ListContainersOptions::default() })).await?;
    let left = listed.into_iter().filter(|helper| helper.host_config.as_ref().and_then(|host| host.network_mode.as_ref()) == Some(&namespace)).count();
    assert_eq!((refused, running, left), (refusal.map(|(program, status)| (program.to_owned(), status)), Some(refusal.is_none()), 0), "refusal, running and probes left behind");
    Ok(())
}

#[rstest]
#[case::it_ends_at_each_start("exit 37", Some(37))]
#[case::it_listens_late("sleep 2; exec httpd -f -p 9000", None)]
#[tokio::test]
async fn a_container_that_states_a_port_counts_as_started_once_the_port_accepts(#[case] script: &str, #[case] refusal: Option<i64>) -> Result<(), Box<dyn Error>> {
    let case = LocalServices::new("listening").await?;
    let container = json!({ "id": "container:web", "image": BUSYBOX, "command": ["sh", "-c", script], "port": 9000 });
    let failure = deployment_failure(case.apply(json!({}), json!({ "containers": [container] })).await);
    let refused = failure.as_ref().map(|failure| match cause(failure) {
        Some(DockerError::NotReady { reason: NotReady::Failed { status, .. }, .. }) => Ok(*status),
        _ => Err(format!("{failure:?}")),
    });
    assert_eq!(refused.transpose()?, refusal);
    Ok(())
}
