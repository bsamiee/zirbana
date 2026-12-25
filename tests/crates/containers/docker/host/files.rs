use core::assert_matches;
use core::future::ready;
use core::sync::atomic::{AtomicUsize, Ordering};

use rstest::rstest;
use serde_json::{Value, json};
use tokio::io::sink;
use tokio::time::timeout;
use zirbana_docker::containers::exec::Limits;
use zirbana_docker::containers::files::Upload;
use zirbana_docker::containers::helpers::IMAGES;
use zirbana_docker::containers::is_running;
use zirbana_docker::{ContainerSpec, DockerError};
use zirbana_registry::PinnedImage;
use zirbana_terminal::process::{CommandOutput, ExitStatus};

use crate::{ENDING, Outcome, PORT, echoing, engine, printing, project, refusal, shell, shown, stated};

// --- [FIXTURES] ------------------------------------------------------------------------

const WITHOUT_PROGRAMS: &str = "ghcr.io/static-web-server/static-web-server:2.44.3@sha256:ccf2d666ffe5f8ef2ec96bc40f07757605998c04b78f7d8fdb98a584dd4f5717";

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::with_programs(IMAGES.curl.clone(), "/tmp", json!([]))]
#[case::without_programs(PinnedImage::parse(WITHOUT_PROGRAMS)?, "/public", json!([]))]
#[case::without_capabilities(IMAGES.curl.clone(), "/tmp", json!(["ALL"]))]
#[tokio::test]
async fn a_file_is_replaced_whole_and_keeps_the_mode_it_had(#[case] image: PinnedImage, #[case] folder: &str, #[case] dropped: Value, #[values(true, false)] runs: bool) -> Outcome<()> {
    let (engine, project) = (engine()?, project("files")?);
    let mut spec = stated(echoing(&project, "web"), &json!({ "HostConfig": { "CapDrop": dropped } }))?;
    spec.body.entrypoint = spec.body.entrypoint.filter(|_| image == spec.image);
    spec.image = image;
    let id = engine.converge(&spec).await.map_err(shown)?;
    if !runs {
        engine.stop(&id).await?;
    }
    let (path, mut lengths) = (format!("{folder}/settings.toml"), Vec::new());
    for (mode, content) in [(0o640, b"first".as_slice()), (0o600, b"second \0 generation")] {
        engine.replace_file(&project.namespace, &id, Upload { path: path.clone(), mode, bytes: content.to_vec().into(), .. }).await?;
        lengths.push(engine.download_archive(&id, folder, &mut sink()).await?);
    }
    assert_eq!(lengths.first(), lengths.last(), "a replaced file leaves another one in {folder}");
    let mode = engine.file_status(&id, &path).await?.map(|held| held.file_mode & 0o777);
    assert_eq!((mode, engine.read_file(&project.namespace, &id, &path, Limits { .. }).await?.as_deref()), (Some(0o640), Some(b"second \0 generation".as_slice())));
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
async fn a_restart_leaves_a_running_container_whenever_its_fence_closes(#[case] admitted: usize, #[case] written: Option<&[u8]>) -> Outcome<()> {
    let (engine, project, asked) = (engine()?, project("files")?, AtomicUsize::new(0));
    let id = engine.converge(&echoing(&project, "web")).await.map_err(shown)?;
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
async fn a_file_that_is_replaced_meanwhile_is_read_as_it_was_or_as_it_is() -> Outcome<()> {
    let (engine, project) = (engine()?, project("files")?);
    let id = engine.converge(&echoing(&project, "web")).await.map_err(shown)?;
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
async fn an_exclusive_upload_covers_no_file_of_the_image_and_its_refusal_leaves_no_container() -> Outcome<()> {
    let (engine, project) = (engine()?, project("files")?);
    let taken = Upload { path: "/etc/passwd".to_owned(), bytes: b"root".to_vec().into(), exclusive: true, .. };
    let refused = refusal(engine.converge(&ContainerSpec { uploads: vec![taken], ..echoing(&project, "web") }).await)?;
    assert_matches!(refused, DockerError::Occupied { path, .. } if path == "/etc/passwd");
    assert_eq!(engine.project_containers(&project).await?, []);
    Ok(())
}

#[rstest]
#[case::reads_all("sha256sum; echo done >&2", 0, "1f7a6345e9b0e88fbda1b3deadf54bb6f18ccbf548a244bf2de33179c243c0ff  -\n", "done\n")]
#[case::reads_none("echo refused >&2; exit 9", 9, "", "refused\n")]
#[tokio::test]
async fn a_command_returns_both_streams_and_its_status_whatever_it_reads(#[case] script: &str, #[case] status: u32, #[case] stdout: &str, #[case] stderr: &str) -> Outcome<()> {
    let (engine, project) = (engine()?, project("files")?);
    let id = engine.converge(&echoing(&project, "web")).await.map_err(shown)?;
    let input = (0_u32..1 << 20).flat_map(u32::to_le_bytes).collect::<Vec<_>>();
    let captured = engine.capture(&id, shell(script), Some(&input), Limits { .. }).await?;
    assert_eq!(captured, CommandOutput { status: ExitStatus::Exited(status), stdout: stdout.into(), stderr: stderr.into() });
    Ok(())
}

#[tokio::test]
async fn output_past_its_limit_ends_a_command_that_still_reads() -> Outcome<()> {
    let (engine, project) = (engine()?, project("files")?);
    let id = engine.converge(&echoing(&project, "web")).await.map_err(shown)?;
    let captured = timeout(ENDING, engine.capture(&id, shell("cat"), Some(&vec![0; 4 << 20]), Limits { bytes: 4, .. })).await?;
    assert_matches!(captured, Err(DockerError::OutputLimit { limit: 4, .. }));
    Ok(())
}

#[tokio::test]
async fn the_peers_of_a_container_are_the_other_ends_of_its_open_connections() -> Outcome<()> {
    let (engine, project) = (engine()?, project("files")?);
    let id = engine.converge(&echoing(&project, "web")).await.map_err(shown)?;
    assert_eq!(engine.tcp_peers(&id).await?, [].into(), "nobody is connected");
    let _client = printing(&engine, &id, &format!("(echo; sleep 600) | nc 127.0.0.1 {PORT}")).await?;
    let peers = engine.tcp_peers(&id).await?;
    assert!(peers.len() == 2 && peers.iter().all(|peer| peer.ip().is_loopback()) && peers.iter().any(|peer| peer.port() == PORT.get()), "{peers:?}");
    Ok(())
}
