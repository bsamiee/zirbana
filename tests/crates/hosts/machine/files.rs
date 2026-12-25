use core::error::Error;
use core::net::Ipv4Addr;
use core::time::Duration;
use std::collections::BTreeMap;
use std::fs::Permissions;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use hmac_sha256::Hash;
use proptest::collection::{btree_map, vec};
use proptest::prelude::*;
use proptest::property_test;
use proptest::sample::select;
use rstest::rstest;
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::runtime::Builder;
use tokio::time::timeout;
use zirbana_filesystem::Download;
use zirbana_machine::Machine;
use zirbana_machine::commands::Privilege;
use zirbana_machine::files::{Content, Entry, Placement};

// --- [FIXTURES] ------------------------------------------------------------------------

fn names() -> impl Strategy<Value = String> { (select(vec!["", ".", "..", "-"]), r#"[a '"\\$*\n%-]{1,4}"#).prop_map(|(start, rest)| format!("{start}{rest}")) }

fn entries() -> impl Strategy<Value = Entry> { prop_oneof![vec(any::<u8>(), 0..80).prop_map(Entry::File), names().prop_map(|target| Entry::Link(target.into()))] }

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test(config = ProptestConfig::with_cases(48))]
fn a_folder_reads_back_as_it_was_placed(#[strategy = btree_map(names(), entries(), 0..6)] named: BTreeMap<String, Entry>, #[strategy = select(vec!["", ".", "-", "a"])] prefix: &'static str) {
    let read = || -> Result<_, Box<dyn Error>> {
        let (machine, folder) = (Machine::Local, TempDir::new()?);
        let at = |name: &String| folder.path().join(name);
        let placements = named.iter().map(|(name, entry)| Placement {
            path: at(name),
            content: match entry {
                Entry::File(bytes) => Content::File { bytes: bytes.clone(), mode: 0o600 },
                Entry::Link(target) => Content::Link(target.clone()),
            },
        });
        let files = named.iter().filter_map(|(name, entry)| if let Entry::File(bytes) = entry { Some((at(name), bytes.clone())) } else { None }).collect::<BTreeMap<_, _>>();
        let reading = async {
            machine.place(placements.collect(), Privilege::User).await?;
            let paths = || files.keys().map(PathBuf::as_path);
            Ok::<_, Box<dyn Error>>((
                machine.read_folders([folder.path()], prefix, Privilege::User).await?,
                machine.read_all(paths(), Privilege::User).await?,
                machine.digests(paths(), false, Privilege::User).await?,
            ))
        };
        let found = Builder::new_current_thread().enable_all().build()?.block_on(reading)?;
        let listed = named.iter().filter(|(name, _)| name.starts_with(prefix)).map(|(name, entry)| (at(name), entry.clone())).collect::<BTreeMap<_, _>>();
        let digests = files.iter().map(|(path, bytes)| (path.clone(), Hash::hash(bytes))).collect::<BTreeMap<_, _>>();
        Ok((found, (listed, files, digests)))
    };
    let (found, placed) = read().map_err(|failure| TestCaseError::fail(failure.to_string()))?;
    prop_assert_eq!(found, placed);
}

#[rstest]
#[case::answered_whole("200 OK", "later", true)]
#[case::of_another_digest("200 OK", "other", false)]
#[case::refused("404 Not Found", "later", false)]
#[tokio::test]
async fn a_program_is_installed_once_and_only_as_its_digest_states(#[case] status: &str, #[case] body: &str, #[case] is_installed: bool) -> Result<(), Box<dyn Error>> {
    let (machine, folder, listener) = (Machine::Local, TempDir::new()?, TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?);
    let path = folder.path().join("program");
    fs_err::write(&path, "earlier")?;
    fs_err::set_permissions(&path, Permissions::from_mode(0o700))?;
    let url = format!("http://{}/program", listener.local_addr()?);
    let download = Download { url: &url, sha256: Hash::hash(b"later") };
    let serving = async {
        let mut peer = BufReader::new(listener.accept().await?.0);
        while peer.read_line(&mut String::new()).await? > 2 {}
        peer.write_all(format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\n\r\n{body}", body.len()).as_bytes()).await?;
        peer.shutdown().await
    };
    let (installed, served) = timeout(Duration::from_secs(20), async { tokio::join!(machine.install(&download, &path, Privilege::User), serving) }).await?;
    served?;
    let mode = fs_err::metadata(&path)?.permissions().mode() & 0o7777;
    let files = fs_err::read_dir(folder.path())?.collect::<io::Result<Vec<_>>>()?.len();
    assert_eq!((fs_err::read_to_string(&path)?.as_str(), mode, files), if is_installed { ("later", 0o755, 1) } else { ("earlier", 0o700, 1) }, "{installed:?}");
    drop(listener);
    let again = machine.install(&download, &path, Privilege::User).await;
    assert_eq!([installed.is_ok(), again.is_ok()], [is_installed; 2], "{installed:?}, and {again:?} once nobody serves it");
    Ok(())
}
