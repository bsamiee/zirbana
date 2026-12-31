use core::error::Error;
use std::io::{self, ErrorKind};

use tempfile::TempDir;
use zirbana_machine::Machine;
use zirbana_machine::files::{Content, Node};

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn files_return_to_what_they_were_when_their_reader_refuses_them() -> Result<(), Box<dyn Error>> {
    let folder = TempDir::new()?;
    let [file, link, absent] = ["file", "link", "absent"].map(|name| folder.path().join(name));
    let state = async || Machine::LOCAL.observe::<Vec<u8>>([&file, &link, &absent]).await;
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
