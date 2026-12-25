use core::{assert_matches, slice};
use std::io::{self, ErrorKind};
use std::path::Path;

use flate2::Compression;
use flate2::write::GzEncoder;
use rstest::rstest;
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::runtime::Builder;
use tokio::time::{Duration, sleep};
use zirbana_faults::abandoned;
use zirbana_filesystem::downloads::Artifact;
use zirbana_filesystem::replacement::{Content, Placement, place};
use zirbana_filesystem::{Download, DownloadError};

use crate::replacement::{entries, opened, watched};

// --- [FIXTURES] ------------------------------------------------------------------------

fn packed(program: &str, content: Content) -> io::Result<Vec<u8>> {
    if let ("tool", Content::File { bytes, .. }) = (program, &content) {
        return Ok(bytes.clone());
    }
    let folder = TempDir::new()?;
    place([Placement { path: folder.path().join("bin/tool"), content }])?;
    let mut builder = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
    builder.follow_symlinks(false);
    builder.append_dir_all("", folder.path())?;
    builder.into_inner()?.finish()
}

fn file(text: &str, mode: u32) -> Content { Content::File { bytes: text.into(), mode } }

fn answer(status: u16, body: &[u8]) -> Vec<u8> { [format!("HTTP/1.0 {status}\r\ncontent-length: {}\r\n\r\n", body.len()).as_bytes(), body].concat() }

async fn fetch(folder: &Path, program: &str, body: &[u8], answers: &[Vec<u8>]) -> Result<(), DownloadError> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let url = format!("http://{}/release", listener.local_addr()?);
    let root = folder.join("tool");
    let artifact = if program == "tool" { Artifact::Executable(&root) } else { Artifact::Archive { root: &root, executable: Path::new("bin/tool") } };
    let download = Download { url: &url, sha256: Sha256::digest(body).into() };
    let serving = async {
        for (turn, bytes) in answers.iter().cycle().enumerate() {
            let (mut peer, _) = listener.accept().await?;
            drop(peer.read(&mut [0; 1024]).await);
            drop(peer.write_all(bytes).await);
            if turn.is_multiple_of(2) {
                drop(tokio::spawn(async move { peer.read_to_end(&mut Vec::new()).await }));
            }
        }
        Err(io::Error::from(ErrorKind::UnexpectedEof).into())
    };
    tokio::select! {
        ended = serving => ended,
        installed = download.install(artifact) => installed,
        () = sleep(Duration::from_hours(1)) => Err(io::Error::from(ErrorKind::TimedOut).into()),
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
fn a_program_is_the_old_or_the_new_one_whole_whatever_ends_its_installation(#[values("tool", "tool/bin/tool")] program: &str) -> Result<(), DownloadError> {
    let folder = TempDir::new()?;
    let root = folder.path();
    let [old, new] = [packed(program, file("old", 0o755))?, packed(program, file("new", 0o755))?];
    let [former, whole] = [&old, &new].map(|body| answer(200, body));
    let runtime = Builder::new_current_thread().enable_all().start_paused(true).max_blocking_threads(1).build()?;
    runtime.block_on(fetch(root, program, &old, slice::from_ref(&former)))?;
    let before = entries(root)?;
    let installing = async || {
        let refused = async |sent| Ok::<_, io::Error>((fetch(root, program, &new, &[sent]).await.err(), entries(root)? == before));
        for missing in (1..=whole.len()).step_by(5) {
            let cut = whole.iter().rev().skip(missing).rev().copied().collect();
            assert_matches!(refused(cut).await?, (Some(DownloadError::Request { .. }), true), "cut {missing} bytes before its end");
        }
        assert_matches!(refused(answer(200, b"other")).await?, (Some(DownloadError::Digest { .. }), true));
        fetch(root, program, &new, &[answer(503, b""), answer(200, &new)]).await?;
        for polls in 0.. {
            let (left, stayed) = tokio::join!(abandoned(polls, fetch(root, program, &new, slice::from_ref(&whole))), fetch(root, program, &new, slice::from_ref(&whole)));
            stayed?;
            assert_eq!(opened(&root.join(program))?.1, "new", "one of two installers left after {polls} polls");
            fetch(root, program, &old, slice::from_ref(&former)).await?;
            assert_eq!(entries(root)?, before, "the old one again after {polls} polls");
            if left.transpose()?.is_some() {
                break;
            }
        }
        Ok::<_, DownloadError>(())
    };
    let reading = || {
        let (mode, text) = opened(&root.join(program))?;
        assert!(mode == 0o755 && ["old", "new"].contains(&text.as_str()), "a reader finds `{text}` with mode {mode:o}");
        Ok(())
    };
    watched(|| runtime.block_on(installing()), reading)??;
    runtime.block_on(async {
        fetch(root, program, &old, &[answer(404, b"asked for what stands there")]).await?;
        if program != "tool" {
            fs_err::rename(root.join("tool"), root.join("tool.staged"))?;
            fetch(root, program, &old, &[answer(404, b"asked for a release that stands beside its place")]).await?;
            assert_eq!(entries(root)?, before, "a finished release takes the place it was cut off from");
        }
        for damaged in [Content::Absent, file("old", 0o644), Content::Link("/bin/sh".into())] {
            place([Placement { path: root.join(program), content: damaged.clone() }])?;
            fetch(root, program, &old, slice::from_ref(&former)).await?;
            assert_eq!(entries(root)?, before, "after {damaged:?}");
            let unfit = packed("tool/bin/tool", damaged)?;
            assert_matches!(fetch(TempDir::new()?.path(), "tool/bin/tool", &unfit, &[answer(200, &unfit)]).await, Err(DownloadError::MissingExecutable { .. }));
        }
        Ok(())
    })
}
