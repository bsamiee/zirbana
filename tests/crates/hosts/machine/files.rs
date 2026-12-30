use core::{error::Error, iter};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

use tempfile::TempDir;
use zirbana_machine::Machine;
use zirbana_machine::commands::shell;
use zirbana_machine::files::{Content, Node, Source};

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn an_own_file_matches_its_content_under_each_name_of_its_owner() -> Result<(), Box<dyn Error>> {
    const OWNERS: &str = r#"printf '%s %s:%s' "$(id -u)" "$(id -un)" "$(id -g)""#;
    let folder = TempDir::new()?;
    let (path, owners) = (folder.path().join("own"), String::from_utf8(Machine::LOCAL.exec(shell(OWNERS)).await?)?);
    for owner in iter::chain([None], owners.split(' ').map(Some)) {
        let content = Content::File { source: Source::Bytes(b"own".to_vec().into()), mode: 0o640, owner: owner.map(str::parse).transpose()? };
        Machine::LOCAL.place([(path.as_path(), content.clone())]).await?;
        let node = Machine::LOCAL.observe::<[u8; 32]>([path.as_path()]).await?.remove(&path);
        assert!(node.as_ref().is_some_and(|node| node.matches(&content)), "{owner:?}: {node:?}");
    }
    Ok(())
}

#[tokio::test]
async fn a_folder_goes_when_it_is_empty_and_a_link_to_itself_leads_nowhere() -> Result<(), Box<dyn Error>> {
    let folder = TempDir::new()?;
    let [empty, full, circle] = ["empty", "full", "circle"].map(|name| folder.path().join(name));
    fs_err::create_dir(&empty)?;
    Machine::LOCAL.place([(full.join("file"), Content::file("kept", 0o600)), (circle.clone(), Content::Link("circle".into()))]).await?;
    let paths = [&empty, &full, &circle].map(PathBuf::as_path);
    Machine::LOCAL.remove_empty(paths).await?;
    let nodes = Machine::LOCAL.observe::<()>(paths).await?;
    assert_eq!(nodes, [(full.clone(), Node::Folder), (circle.clone(), Node::Link { target: Path::new("circle").into(), node: None })].into());
    Ok(())
}

#[tokio::test]
async fn files_return_to_what_they_were_when_their_reader_refuses_them() -> Result<(), Box<dyn Error>> {
    let folder = TempDir::new()?;
    let [file, link, absent] = ["file", "link", "absent"].map(|name| folder.path().join(name));
    let state = async || Machine::LOCAL.observe::<Vec<u8>>([&file, &link, &absent].map(PathBuf::as_path)).await;
    let desired = || [&file, &link, &absent].map(|path| (path.clone(), Content::file("later", 0o644)));
    Machine::LOCAL.place([(file.clone(), Content::file("earlier", 0o640)), (link.clone(), Content::Link("file".into()))]).await?;
    let before = state().await?;
    let refusing = async {
        let is_placed = state().await?.values().all(|node| matches!(node, Node::File(file) if file.content == b"later"));
        let kind = if is_placed { ErrorKind::ResourceBusy } else { ErrorKind::NotFound };
        Err::<(), _>(Machine::LOCAL.failed("reload", Some(io::Error::from(kind).into())))
    };
    let refused = Machine::LOCAL.configure(desired(), refusing).await;
    assert_eq!(refused.map_err(|failure| failure.kind()), Err(ErrorKind::ResourceBusy), "the reader sees the files, and its reason comes back");
    assert_eq!(state().await?, before);
    let (changed, answer) = Machine::LOCAL.configure(desired(), async { Ok("read") }).await?;
    assert_eq!((changed, answer), ([file.clone(), link.clone(), absent.clone()].into(), "read"));
    Ok(())
}
