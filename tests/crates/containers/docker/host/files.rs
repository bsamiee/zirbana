use core::assert_matches;

use bollard::models::{ContainerCreateBody, ExecConfig, HostConfig};
use futures::StreamExt;
use rstest::rstest;
use tokio::time::timeout;
use zirbana_docker::containers::exec::Limits;
use zirbana_docker::containers::files::Upload;
use zirbana_docker::containers::helpers::IMAGES;
use zirbana_docker::{ContainerSpec, Docker, DockerError};
use zirbana_registry::PinnedImage;

use crate::{ENDING, Outcome, PORT, echoing, engine, project, shown};

// --- [FIXTURES] ------------------------------------------------------------------------

const WITHOUT_PROGRAMS: &str = "ghcr.io/static-web-server/static-web-server:2.44.3@sha256:ccf2d666ffe5f8ef2ec96bc40f07757605998c04b78f7d8fdb98a584dd4f5717";

async fn started(image: PinnedImage) -> Outcome<(Docker, ContainerSpec, String)> { holding(image, HostConfig::default()).await }

async fn holding(image: PinnedImage, host: HostConfig) -> Outcome<(Docker, ContainerSpec, String)> {
    let (engine, echo) = (engine()?, echoing(&project("files")?, "web"));
    let body = if image == IMAGES.curl { echo.body.clone() } else { ContainerCreateBody::default() };
    let body = ContainerCreateBody { host_config: Some(host), ..body };
    let spec = ContainerSpec { image, body, ..echo };
    let id = engine.converge(&spec).await.map_err(shown)?;
    Ok((engine, spec, id))
}

fn command(words: &[&str]) -> ExecConfig { ExecConfig { cmd: Some(words.iter().map(|&word| word.to_owned()).collect()), ..ExecConfig::default() } }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::with_programs(IMAGES.curl.clone(), "/tmp", HostConfig::default())]
#[case::without_programs(PinnedImage::parse(WITHOUT_PROGRAMS)?, "/public", HostConfig::default())]
#[case::without_capabilities(IMAGES.curl.clone(), "/tmp", HostConfig { cap_drop: Some(vec!["ALL".to_owned()]), ..HostConfig::default() })]
#[tokio::test]
async fn a_file_is_replaced_whole_and_keeps_the_mode_it_had(#[case] image: PinnedImage, #[case] folder: &str, #[case] host: HostConfig, #[values(true, false)] runs: bool) -> Outcome<()> {
    let (engine, spec, id) = holding(image, host).await?;
    if !runs {
        engine.stop(&id).await?;
    }
    let path = format!("{folder}/settings.toml");
    for (mode, content) in [(0o640, b"first".as_slice()), (0o600, b"second \0 generation")] {
        engine.replace_file(&spec.project.namespace, &id, Upload { path: path.clone(), mode, bytes: content.to_vec().into(), .. }).await?;
    }
    let mode = engine.file_status(&id, &path).await?.map(|held| held.file_mode & 0o777);
    assert_eq!((mode, engine.read_file(&id, &path, Limits { .. }).await?.as_deref()), (Some(0o640), Some(b"second \0 generation".as_slice())));
    let mut archive = Vec::new();
    engine.download_archive(&id, folder, &mut archive).await?;
    assert!(!archive.windows(7).any(|name| name == b".staged"), "no staged file is left in {folder}");
    assert_matches!(engine.read_file(&id, folder, Limits { .. }).await, Err(DockerError::NotRegularFile { .. }));
    assert_matches!(engine.read_file(&id, &path, Limits { bytes: 4, .. }).await, Err(DockerError::OutputLimit { limit: 4, .. }));
    assert_eq!(engine.read_file(&id, &format!("{folder}/absent"), Limits { .. }).await?, None);
    Ok(())
}

#[rstest]
#[case::reads_all("sha256sum; echo done >&2", 0, Some("1f7a6345e9b0e88fbda1b3deadf54bb6f18ccbf548a244bf2de33179c243c0ff  -\n"), "done\n")]
#[case::reads_none("echo refused >&2; exit 9", 9, None, "refused\n")]
#[tokio::test]
async fn a_command_returns_both_streams_and_its_status_whatever_it_reads(#[case] script: &str, #[case] status: i64, #[case] stdout: Option<&str>, #[case] stderr: &str) -> Outcome<()> {
    let (engine, _, id) = started(IMAGES.curl.clone()).await?;
    let input = (0_u32..1 << 20).flat_map(u32::to_le_bytes).collect::<Vec<_>>();
    let captured = engine.capture(&id, command(&["sh", "-c", script]), Some(&input), Limits { .. }).await?;
    assert_eq!((captured.status, String::from_utf8(captured.stdout)?.as_str(), String::from_utf8(captured.stderr)?.as_str()), (status, stdout.unwrap_or_default(), stderr));
    Ok(())
}

#[tokio::test]
async fn output_past_its_limit_ends_a_command_that_still_reads() -> Outcome<()> {
    let (engine, _, id) = started(IMAGES.curl.clone()).await?;
    let captured = timeout(ENDING, engine.capture(&id, command(&["cat"]), Some(&vec![0; 4 << 20]), Limits { bytes: 4, .. })).await?;
    assert_matches!(captured, Err(DockerError::OutputLimit { limit: 4, .. }));
    Ok(())
}

#[tokio::test]
async fn the_peers_of_a_container_are_the_other_ends_of_its_open_connections() -> Outcome<()> {
    let (engine, _, id) = started(IMAGES.curl.clone()).await?;
    assert!(engine.tcp_peers(&id).await?.is_empty(), "nobody is connected");
    let port = PORT.to_string();
    let mut client = engine.attach_exec(&id, command(&["sh", "-c", &format!("(echo; sleep 600) | nc 127.0.0.1 {port}")])).await?;
    timeout(ENDING, client.output.next()).await?.ok_or("the client ended before the server answered")??;
    let peers = engine.tcp_peers(&id).await?;
    assert!(peers.len() == 2 && peers.iter().all(|peer| peer.ip().is_loopback()) && peers.iter().any(|peer| peer.port() == PORT.get()), "{peers:?}");
    Ok(())
}
