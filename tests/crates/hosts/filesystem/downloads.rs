use core::assert_matches;
use core::error::Error;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use flate2::Compression;
use flate2::write::GzEncoder;
use hmac_sha256::Hash;
use reqwest::{Client, StatusCode};
use rstest::rstest;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::runtime::Builder;
use tokio::task::spawn_blocking;
use zirbana_faults::abandoned;
use zirbana_filesystem::downloads::Artifact;
use zirbana_filesystem::{Download, DownloadError, replacement};

use crate::fixtures::{Tree, watched};

// --- [FIXTURES] ------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
enum Form {
    Executable,
    Archive,
}

impl Form {
    fn packed(self, program: &str) -> io::Result<Vec<u8>> {
        match self {
            Self::Executable => Ok(program.into()),
            Self::Archive => {
                let bin = Tree::folder([("tool", Tree::Link("../lib/tool".into()))]);
                archive(&Tree::folder([("bin", bin), ("lib", Tree::folder([("tool", Tree::File(0o755, program.into()))]))]))
            }
        }
    }
}

struct Installation {
    form: Form,
    path: PathBuf,
    folder: TempDir,
    client: Client,
}

impl Installation {
    fn new(form: Form) -> io::Result<Self> {
        let folder = TempDir::new()?;
        Ok(Self { form, path: folder.path().join("tool"), folder, client: Client::new() })
    }

    fn program(&self) -> PathBuf {
        match self.form {
            Form::Executable => self.path.clone(),
            Form::Archive => self.path.join("bin/tool"),
        }
    }

    fn tree(&self) -> io::Result<Tree> { Tree::at(self.folder.path()) }

    async fn fetch(&self, url: &str, body: &[u8]) -> Result<(), DownloadError> {
        let artifact = match self.form {
            Form::Executable => Artifact::Executable(&self.path),
            Form::Archive => Artifact::Archive { root: &self.path, executable: Path::new("bin/tool") },
        };
        Download { url, sha256: Hash::hash(body) }.install(&self.client, artifact).await
    }

    async fn install(&self, body: &[u8], answer: &[u8]) -> Result<Tree, DownloadError> {
        served(answer, async |url| self.fetch(url, body).await).await??;
        Ok(self.tree()?)
    }
}

fn archive(held: &Tree) -> io::Result<Vec<u8>> {
    let folder = TempDir::new()?;
    held.plant(folder.path())?;
    let mut builder = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
    builder.follow_symlinks(false);
    builder.append_dir_all("", folder.path())?;
    builder.into_inner()?.finish()
}

fn answer(status: &str, body: &[u8]) -> Vec<u8> { [format!("HTTP/1.1 {status}\r\nconnection: close\r\ncontent-length: {}\r\n\r\n", body.len()).as_bytes(), body].concat() }

async fn served<T>(answer: &[u8], caller: impl AsyncFnOnce(&str) -> T) -> io::Result<T> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let url = format!("http://{}/release", listener.local_addr()?);
    let serving = async {
        loop {
            let (mut peer, _) = listener.accept().await?;
            drop(peer.read(&mut [0; 1024]).await);
            drop(peer.write_all(answer).await);
        }
    };
    tokio::select! {
        ended = serving => ended,
        called = caller(&url) => Ok(called),
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::stops_anywhere(
    |body: &[u8]| {
        let whole = answer("200 OK", body);
        (0..whole.len()).map(|length| whole.iter().copied().take(length).collect::<Vec<_>>()).collect::<Vec<_>>()
    },
    |refused: &DownloadError| matches!(refused, DownloadError::Request { .. })
)]
#[case::sends_other_bytes(|_: &[u8]| vec![answer("200 OK", b"other")], |refused: &DownloadError| matches!(refused, DownloadError::Digest { found, .. } if *found == Hash::hash(b"other")))]
#[case::refuses(
    |_: &[u8]| vec![answer("404 Not Found", b"withdrawn")],
    |refused: &DownloadError| matches!(refused, DownloadError::Status { status: StatusCode::NOT_FOUND, body, .. } if body == "withdrawn")
)]
#[tokio::test]
async fn an_installation_stays_as_it_was_when_the_server(
    #[values(Form::Executable, Form::Archive)] form: Form,
    #[case] answers: fn(&[u8]) -> Vec<Vec<u8>>,
    #[case] is_named: fn(&DownloadError) -> bool,
) -> Result<(), Box<dyn Error>> {
    let place = Installation::new(form)?;
    let [old, new] = [form.packed("old")?, form.packed("new")?];
    let before = place.install(&old, &answer("200 OK", &old)).await?;
    for sent in answers(&new) {
        let refused = place.install(&new, &sent).await.err().ok_or("the new program was installed")?;
        assert!(is_named(&refused), "{refused:?} after {} bytes", sent.len());
        assert_eq!(place.tree()?, before, "after {} bytes", sent.len());
    }
    Ok(())
}

#[rstest]
#[case::missing(Tree::Absent)]
#[case::one_nobody_may_run(Tree::File(0o644, b"new".to_vec()))]
#[case::a_folder(Tree::folder([]))]
#[case::a_link_that_leaves_it(Tree::Link("/bin/sh".into()))]
#[tokio::test]
async fn an_archive_is_refused_whose_program_is(#[case] program: Tree) -> Result<(), Box<dyn Error>> {
    let place = Installation::new(Form::Archive)?;
    let [old, new] = [Form::Archive.packed("old")?, archive(&Tree::folder([("bin", Tree::folder([("tool", program)]))]))?];
    let before = place.install(&old, &answer("200 OK", &old)).await?;
    assert_matches!(place.install(&new, &answer("200 OK", &new)).await, Err(DownloadError::MissingExecutable { executable, .. }) if executable == Path::new("bin/tool"));
    assert_eq!(place.tree()?, before);
    Ok(())
}

#[rstest]
#[case::is_missing(Tree::Absent)]
#[case::may_not_run(Tree::File(0o644, b"new".to_vec()))]
#[case::is_a_link_elsewhere(Tree::Link("/bin/sh".into()))]
#[tokio::test]
async fn an_installation_is_fetched_again_only_once_its_program(#[values(Form::Executable, Form::Archive)] form: Form, #[case] damage: Tree) -> Result<(), Box<dyn Error>> {
    let place = Installation::new(form)?;
    let new = form.packed("new")?;
    let installed = place.install(&new, &answer("200 OK", &new)).await?;
    place.fetch("no address", &new).await?;
    replacement::remove(&place.program())?;
    damage.plant(&place.program())?;
    assert_eq!(place.install(&new, &answer("200 OK", &new)).await?, installed);
    Ok(())
}

#[rstest]
fn a_program_stands_whole_while_its_installation_is_dropped_at_each_await(#[values(Form::Executable, Form::Archive)] form: Form) -> Result<(), Box<dyn Error + Send + Sync>> {
    let place = Installation::new(form)?;
    let runtime = Builder::new_current_thread().enable_all().max_blocking_threads(1).build()?;
    let [old, new] = [form.packed("old")?, form.packed("new")?];
    let [old_answer, new_answer] = [&old, &new].map(|body| answer("200 OK", body));
    let after = runtime.block_on(place.install(&new, &new_answer))?;
    let before = runtime.block_on(place.install(&old, &old_answer))?;
    let dropping = async || {
        for polls in 0.. {
            let ended = served(&new_answer, async |url| abandoned(polls, place.fetch(url, &new)).await).await?.transpose()?;
            spawn_blocking(|| ()).await?;
            let held = place.tree()?;
            assert!(held == after || (ended.is_none() && held == before), "dropped after {polls} polls: {held:?}");
            assert_eq!(place.install(&new, &new_answer).await?, after, "repeated after {polls} polls");
            assert_eq!(place.install(&old, &old_answer).await?, before, "replaced after {polls} polls");
            if ended.is_some() {
                break;
            }
        }
        Ok::<_, Box<dyn Error + Send + Sync>>(())
    };
    watched(
        || runtime.block_on(dropping()),
        || {
            let program = fs_err::File::open(place.program())?;
            let mode = program.metadata()?.permissions().mode() & 0o777;
            let text = io::read_to_string(program)?;
            assert!(mode == 0o755 && ["old", "new"].contains(&text.as_str()), "a reader finds `{text}` with mode {mode:o}");
            Ok(())
        },
    )?
}
