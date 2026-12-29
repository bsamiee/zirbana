use core::sync::atomic::{AtomicUsize, Ordering};
use core::{assert_matches, future::ready};

use rstest::rstest;
use serde_json::{Value, json};
use tokio::{io::sink, time::timeout};
use zirbana_docker::{ContainerSpec, Docker, DockerError, Project, containers::exec::Limits, containers::files::Upload, containers::is_running, containers::temporary::IMAGES};
use zirbana_registry::PinnedImage;
use zirbana_terminal::process::{CommandOutput, ExitStatus};

use crate::{ENDING, Outcome, PORT, echoing, engine, printing, project, refusal, shell, shown, with_settings};

// --- [FIXTURES] ------------------------------------------------------------------------

const WITHOUT_PROGRAMS: &str = "ghcr.io/static-web-server/static-web-server:2.44.3@sha256:ccf2d666ffe5f8ef2ec96bc40f07757605998c04b78f7d8fdb98a584dd4f5717";

async fn start_web() -> Outcome<(Docker, Project, String)> {
    let (engine, project) = (engine()?, project("files")?);
    let id = engine.converge(&echoing(&project, "web")).await.map_err(shown)?;
    Ok((engine, project, id))
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [FILES]

#[rstest]
#[case::with_programs(IMAGES.curl.clone(), "/tmp", json!([]))]
#[case::without_programs(PinnedImage::parse(WITHOUT_PROGRAMS)?, "/public", json!([]))]
#[case::without_capabilities(IMAGES.curl.clone(), "/tmp", json!(["ALL"]))]
#[tokio::test]
async fn atomic_file_replacement_preserves_the_original_mode(#[case] image: PinnedImage, #[case] folder: &str, #[case] dropped: Value, #[values(true, false)] runs: bool) -> Outcome<()> {
    let (engine, project) = (engine()?, project("files")?);
    let mut spec = with_settings(echoing(&project, "web"), json!({ "HostConfig": { "CapDrop": dropped } }))?;
    spec.body.entrypoint = spec.body.entrypoint.filter(|_| image == spec.image);
    spec.image = image;
    let id = engine.converge(&spec).await.map_err(shown)?;
    if !runs {
        engine.stop(&id).await?;
    }
    let path = format!("{folder}/settings.toml");
    let replace = async |mode, content: &[u8]| {
        engine.replace_file(&project.namespace, &id, Upload { path: path.clone(), mode, bytes: content.to_vec().into(), .. }).await?;
        engine.download_archive(&id, folder, &mut sink()).await
    };
    let second = b"second \0 generation";
    assert_eq!(replace(0o640, b"first").await?, replace(0o600, second).await?, "a replaced file leaves another one in {folder}");
    let mode = engine.file_status(&id, &path).await?.map(|held| held.file_mode & 0o777);
    assert_eq!((mode, engine.read_file(&project.namespace, &id, &path, Limits { .. }).await?.as_deref()), (Some(0o640), Some(second.as_slice())));
    assert_matches!(engine.read_file(&project.namespace, &id, folder, Limits { .. }).await, Err(DockerError::NotRegularFile { .. }));
    assert_matches!(engine.read_file(&project.namespace, &id, &path, Limits { bytes: 4, .. }).await, Err(DockerError::OutputLimit { limit: 4, .. }));
    assert_eq!(engine.read_file(&project.namespace, &id, &format!("{folder}/absent"), Limits { .. }).await?, None);
    Ok(())
}

#[rstest]
#[case::before_it_stops(0, None)]
#[case::before_the_file_is_written(1, None)]
#[case::after_the_file_is_written(2, Some(b"second".as_slice()))]
#[tokio::test]
async fn a_fenced_restart_leaves_the_container_running(#[case] admitted: usize, #[case] written: Option<&[u8]>) -> Outcome<()> {
    let (engine, project, id) = start_web().await?;
    let asked = AtomicUsize::new(0);
    let fenced = engine.clone().fenced(move || Box::pin(ready((asked.fetch_add(1, Ordering::Relaxed) < admitted).then_some(()).ok_or_else(|| "the claim ended".into()))));
    let path = "/etc/account";
    let restarted = fenced.restart_with(&id, vec![Upload { path: path.to_owned(), bytes: b"second".to_vec().into(), .. }]).await;
    let is_refused = matches!(restarted, Err(DockerError::Fenced(_)));
    let runs = engine.container(&id).await?.as_ref().is_some_and(is_running);
    let held = engine.read_file(&project.namespace, &id, path, Limits { .. }).await?;
    assert_eq!((is_refused, runs, held.as_deref()), (written.is_none(), true, written), "{restarted:?}");
    Ok(())
}

#[tokio::test]
async fn a_concurrent_read_returns_one_complete_file_version() -> Outcome<()> {
    let (engine, project, id) = start_web().await?;
    engine.output(&id, shell("printf aa >/tmp/held")).await?;
    let replacing = engine.output(&id, shell("cd /tmp; while :; do printf bbbbb >next; mv -f next held; printf aa >next; mv -f next held; done"));
    let reading = async {
        for _ in 0..60 {
            let held = engine.read_file(&project.namespace, &id, "/tmp/held", Limits { .. }).await?;
            assert_matches!(held.as_deref(), Some(b"aa" | b"bbbbb"));
        }
        Outcome::Ok(())
    };
    tokio::select! {
        ended = replacing => Err(format!("{ended:?} while the file was read").into()),
        read = reading => read,
    }
}

#[tokio::test]
async fn an_exclusive_upload_conflicting_with_an_image_file_leaves_no_container() -> Outcome<()> {
    let (engine, project) = (engine()?, project("files")?);
    let taken = Upload { path: "/etc/passwd".to_owned(), bytes: b"root".to_vec().into(), exclusive: true, .. };
    let refused = refusal(engine.converge(&ContainerSpec { uploads: vec![taken], ..echoing(&project, "web") }).await)?;
    assert_matches!(refused, DockerError::Occupied { path, .. } if path == "/etc/passwd");
    assert_eq!(engine.project_containers(&project).await?, []);
    Ok(())
}

// --- [COMMANDS]

#[rstest]
#[case::reads_all("sha256sum; echo done >&2", 0, "1f7a6345e9b0e88fbda1b3deadf54bb6f18ccbf548a244bf2de33179c243c0ff  -\n", "done\n")]
#[case::reads_none("echo refused >&2; exit 9", 9, "", "refused\n")]
#[tokio::test]
async fn command_capture_preserves_both_streams_and_exit_status_even_with_unread_input(#[case] script: &str, #[case] status: u32, #[case] stdout: &str, #[case] stderr: &str) -> Outcome<()> {
    let (engine, _, id) = start_web().await?;
    let input = (0_u32..1 << 20).flat_map(u32::to_le_bytes).collect::<Vec<_>>();
    let captured = engine.capture(&id, shell(script), Some(&input), Limits { .. }).await?;
    assert_eq!(captured, CommandOutput { status: ExitStatus::Exited(status), stdout: stdout.into(), stderr: stderr.into() });
    Ok(())
}

#[tokio::test]
async fn full_capture_preserves_binary_output_on_each_stream_at_the_limit() -> Outcome<()> {
    let (engine, _, id) = start_web().await?;
    let input = (0_u32..1 << 19).flat_map(u32::to_le_bytes).collect::<Vec<_>>();
    let limits = Limits { bytes: input.len(), complete_stderr: true, .. };
    let captured = engine.capture(&id, shell("cat >/tmp/record && cat /tmp/record && cat /tmp/record >&2"), Some(&input), limits).await?;
    assert_eq!((captured.stdout.as_slice(), captured.stderr.as_slice()), (input.as_slice(), input.as_slice()));
    Ok(())
}

#[rstest]
#[tokio::test]
async fn output_past_its_limit_ends_a_command_that_still_reads(#[values("cat", "cat >&2")] script: &str) -> Outcome<()> {
    let (engine, _, id) = start_web().await?;
    let captured = timeout(ENDING, engine.capture(&id, shell(script), Some(&vec![0; 4 << 20]), Limits { bytes: 4, complete_stderr: true, .. })).await?;
    assert_matches!(captured, Err(DockerError::OutputLimit { limit: 4, .. }));
    Ok(())
}

// --- [CONNECTIONS]

#[tokio::test]
async fn tcp_peers_report_both_ends_of_a_loopback_connection() -> Outcome<()> {
    let (engine, _, id) = start_web().await?;
    assert_eq!(engine.tcp_peers(&id).await?, [].into(), "nobody is connected");
    let _client = printing(&engine, &id, &format!("(echo; sleep 600) | nc 127.0.0.1 {PORT}")).await?;
    let peers = engine.tcp_peers(&id).await?;
    assert!(peers.len() == 2 && peers.iter().all(|peer| peer.ip().is_loopback()) && peers.iter().any(|peer| peer.port() == PORT.get()), "{peers:?}");
    Ok(())
}
