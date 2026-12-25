use core::assert_matches;
use core::error::Error;
use core::future::pending;
use std::collections::BTreeMap;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use flate2::Compression;
use flate2::write::GzEncoder;
use reqwest::StatusCode;
use rstest::rstest;
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::runtime::Builder;
use tokio::task::spawn_blocking;
use zirbana_faults::abandoned;
use zirbana_filesystem::downloads::Artifact;
use zirbana_filesystem::replacement::{Content, Placement, place};
use zirbana_filesystem::{Download, DownloadError};

use crate::replacement::{Tree, entries, plant, watched};

// --- [FIXTURES] ------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct Answer {
    bytes: Vec<u8>,
    then_silent: bool,
}

impl Answer {
    fn new(status: &str, body: &[u8]) -> Self {
        let head = format!("HTTP/1.1 {status}\r\nconnection: close\r\ncontent-length: {}\r\n\r\n", body.len());
        Self { bytes: [head.as_bytes(), body].concat(), then_silent: false }
    }

    fn cut(&self, length: usize, then_silent: bool) -> Self { Self { bytes: self.bytes.iter().copied().take(length).collect(), then_silent } }
}

async fn served<T>(answers: &[Answer], caller: impl AsyncFnOnce(&str) -> T) -> io::Result<T> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let url = format!("http://{}/release", listener.local_addr()?);
    let serving = async {
        for Answer { bytes, then_silent } in answers.iter().cycle() {
            let (mut peer, _) = listener.accept().await?;
            drop(peer.read(&mut [0; 1024]).await);
            drop(peer.write_all(bytes).await);
            if *then_silent {
                drop(tokio::spawn(async move { peer.read_to_end(&mut Vec::new()).await }));
            }
        }
        pending().await
    };
    tokio::select! {
        ended = serving => ended,
        answer = caller(&url) => Ok(answer),
    }
}

#[derive(Debug, Clone, Copy)]
enum Form {
    Executable,
    Archive,
}

impl Form {
    const fn program(self) -> &'static str {
        match self {
            Self::Executable => "tool",
            Self::Archive => "tool/bin/tool",
        }
    }

    fn body(self, program: &str) -> io::Result<Vec<u8>> {
        match self {
            Self::Executable => Ok(program.into()),
            Self::Archive => archive(Content::File { bytes: program.into(), mode: 0o755 }),
        }
    }

    async fn install(self, folder: &Path, url: &str, body: &[u8]) -> Result<(), DownloadError> {
        let path = folder.join("tool");
        let artifact = match self {
            Self::Executable => Artifact::Executable(&path),
            Self::Archive => Artifact::Archive { root: &path, executable: Path::new("bin/tool") },
        };
        Download { url, sha256: Sha256::digest(body).into() }.install(artifact).await
    }

    async fn fetch(self, folder: &Path, body: &[u8]) -> Result<(), DownloadError> { served(&[Answer::new("200 OK", body)], async |url| self.install(folder, url, body).await).await? }
}

fn archive(program: Content) -> io::Result<Vec<u8>> {
    let folder = TempDir::new()?;
    plant(folder.path(), &BTreeMap::from([("bin/tool".to_owned(), Tree::Leaf(program)), ("licence".to_owned(), Tree::Leaf(Content::Link("bin".into())))]))?;
    let mut builder = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
    builder.follow_symlinks(false);
    builder.append_dir_all("", folder.path())?;
    builder.into_inner()?.finish()
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[tokio::test(start_paused = true)]
async fn an_installation_stays_as_it_was_until_a_server_sent_the_new_one_whole(#[values(Form::Executable, Form::Archive)] form: Form) -> Result<(), Box<dyn Error>> {
    let folder = TempDir::new()?;
    let [old, new] = [form.body("old")?, form.body("new")?];
    form.fetch(folder.path(), &old).await?;
    let before = entries(folder.path())?;
    let whole = Answer::new("200 OK", &new);
    let refused = async |answer: Answer| {
        let ended = served(&[answer], async |url| form.install(folder.path(), url, &new).await).await?;
        Ok::<_, io::Error>((ended.err(), entries(folder.path())? == before))
    };
    for (length, then_silent) in (0..whole.bytes.len()).flat_map(|length| [(length, false), (length, true)]) {
        assert_matches!(refused(whole.cut(length, then_silent)).await?, (Some(DownloadError::Request { .. }), true), "after {length} bytes, silent: {then_silent}");
    }
    assert_matches!(refused(Answer::new("200 OK", b"other")).await?, (Some(DownloadError::Digest { found, .. }), true) if found == *Sha256::digest(b"other"));
    assert_matches!(refused(Answer::new("404 Not Found", b"withdrawn")).await?, (Some(DownloadError::Status { status: StatusCode::NOT_FOUND, body, .. }), true) if body == "withdrawn");
    let recovering = [whole.cut(9, false), whole.cut(40, true), Answer::new("503 Service Unavailable", b""), whole];
    served(&recovering, async |url| form.install(folder.path(), url, &new).await).await??;
    assert_eq!(fs_err::read(folder.path().join(form.program()))?, b"new");
    Ok(())
}

#[rstest]
#[case::is_missing(Content::Absent)]
#[case::may_not_run(Content::File { bytes: b"new".to_vec(), mode: 0o644 })]
#[case::is_a_link_elsewhere(Content::Link("/bin/sh".into()))]
#[tokio::test]
async fn an_installation_is_refused_or_fetched_again_only_when_its_program(#[case] program: Content) -> Result<(), Box<dyn Error>> {
    for form in [Form::Executable, Form::Archive] {
        let (folder, body) = (TempDir::new()?, form.body("new")?);
        form.fetch(folder.path(), &body).await?;
        let installed = entries(folder.path())?;
        form.install(folder.path(), "no address", &body).await?;
        place([Placement { path: folder.path().join(form.program()), content: program.clone() }])?;
        form.fetch(folder.path(), &body).await?;
        assert_eq!(entries(folder.path())?, installed, "{form:?}");
    }
    let (folder, broken) = (TempDir::new()?, archive(program)?);
    place([Placement { path: folder.path().join("tool.staged/left"), content: Content::File { bytes: b"by a killed installer".to_vec(), mode: 0o644 } }])?;
    assert_matches!(Form::Archive.fetch(folder.path(), &broken).await, Err(DownloadError::MissingExecutable { executable, .. }) if executable == Path::new("bin/tool"));
    assert_eq!(entries(folder.path())?.into_keys().collect::<Vec<_>>(), ["tool.lock"]);
    Ok(())
}

#[rstest]
fn a_program_stands_whole_while_one_of_two_installers_leaves_at_each_await(#[values(Form::Executable, Form::Archive)] form: Form) -> Result<(), Box<dyn Error + Send + Sync>> {
    let folder = TempDir::new()?;
    let runtime = Builder::new_current_thread().enable_all().max_blocking_threads(1).build()?;
    let [old, new] = [form.body("old")?, form.body("new")?];
    runtime.block_on(form.fetch(folder.path(), &new))?;
    let after = entries(folder.path())?;
    let leaving = async || {
        for polls in 0.. {
            form.fetch(folder.path(), &old).await?;
            let (left, stayed) = tokio::join!(abandoned(polls, form.fetch(folder.path(), &new)), form.fetch(folder.path(), &new));
            stayed?;
            spawn_blocking(|| ()).await?;
            assert_eq!(entries(folder.path())?, after, "one left after {polls} polls");
            if left.transpose()?.is_some() {
                break;
            }
        }
        Ok::<_, Box<dyn Error + Send + Sync>>(())
    };
    let read = || {
        let program = fs_err::File::open(folder.path().join(form.program()))?;
        let (mode, text) = (program.metadata()?.permissions().mode() & 0o7777, io::read_to_string(program)?);
        assert!(mode == 0o755 && ["old", "new"].contains(&text.as_str()), "a reader finds `{text}` with mode {mode:o}");
        Ok(())
    };
    watched(|| runtime.block_on(leaving()), read)?
}
