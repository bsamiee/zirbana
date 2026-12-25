use core::assert_matches;
use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use futures::StreamExt;
use itertools::iproduct;
use proptest::collection::vec;
use proptest::prelude::*;
use proptest::sample::select;
use proptest::strategy::ValueTree;
use proptest::test_runner::TestRunner;
use tempfile::{NamedTempFile, TempDir};
use tokio::time::timeout;
use zirbana_faults::abandoned;
use zirbana_machine::commands::{Privilege, shell};
use zirbana_machine::files::{Content, Placement};
use zirbana_machine::{Machine, MachineError};
use zirbana_ssh::{Client, ClientConfig};
use zirbana_ssh_tests::Container;

// --- [FIXTURES] ------------------------------------------------------------------------

const LOGINS: [Privilege; 2] = [Privilege::User, Privilege::Root];

const fn file(bytes: Vec<u8>, mode: u32) -> Content { Content::File { bytes, mode } }

fn batches() -> impl Strategy<Value = Vec<(&'static str, Content)>> {
    const PATHS: [&str; 9] = ["unit", "link", "box", "box/other", "box/new", "new/er/file", "unit/under", "doomed", r"-it's $HOME \ x"];
    let copy = select(vec!["kept", "kept/file", "never"]).prop_map(|source| Content::Copy(source.into()));
    let written = (vec(any::<u8>(), 0..200), select(vec![0o600, 0o755, 0o4711])).prop_map(|(bytes, mode)| file(bytes, mode));
    vec((select(PATHS.to_vec()), prop_oneof![Just(Content::Absent), written, Just(Content::Link("else where".into())), copy]), 1..5)
}

async fn placed(machine: &Machine, root: &Path, batch: &[(&str, Content)], privilege: Privilege) -> Result<(bool, String), MachineError> {
    const TREE: &str = r#"set -e; umask 022; PATH=$(echo "$PATH" | sed 's|/usr/local/bin:||')
        mkdir -p "$1/box" "$1/kept/deep"; cd "$1"; printf earlier >unit; chmod 640 unit; ln -sfn 'else where' link
        printf out >box/other; printf in >kept/file; ln -f kept/file kept/same; printf doomed >doomed"#;
    machine.exec(shell(TREE, [root]), &[], privilege).await?;
    let placements = batch.iter().map(|(path, content)| {
        let content = if let Content::Copy(source) = content { Content::Copy(root.join(source)) } else { content.clone() };
        Placement { path: root.join(path), content }
    });
    let is_placed = machine.place(placements.collect(), privilege).await.is_ok();
    Ok((is_placed, listed(machine, root, privilege).await?))
}

async fn listed(machine: &Machine, root: &Path, privilege: Privilege) -> Result<String, MachineError> {
    const LISTED: &str = r#"PATH=$(echo "$PATH" | sed 's|/usr/local/bin:||'); cd "$1" && find . -mindepth 1 | sort | while IFS= read -r path; do
            if test -L "$path"; then echo "$path is $(readlink "$path")"; elif test -d "$path"; then echo "$path"
            else echo "$path $(ls -ld "$path" | cut -c1-10) $(base64 <"$path" | tr -d "\n")"; fi
        done"#;
    machine.exec(shell(LISTED, [root]), &[], privilege).await.map(String::from_utf8_lossy_owned)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_batch_over_ssh_ends_and_reads_back_as_the_same_batch_does_here() -> Result<(), Box<dyn Error>> {
    let (_container, client) = Container::start().await?;
    let (here, there, home) = (Machine::Local, Machine::from(client), TempDir::new_in("/tmp")?);
    let drawn = vec(batches(), 64).new_tree(&mut TestRunner::deterministic()).map_err(|reason| reason.to_string())?.current();
    for ((case, batch), privilege) in iproduct!(drawn.iter().enumerate(), LOGINS) {
        let root = home.path().join(format!("{case} {privilege:?}"));
        let (want, got) = (placed(&here, &root, batch, Privilege::User).await?, placed(&there, &root, batch, privilege).await?);
        assert_eq!(got, want, "{privilege:?} placing {batch:?}");
        let (inner, programs) = (root.join("box"), batch.iter().map(|(path, _)| root.join(path)).collect::<Vec<_>>());
        let read = async |machine: &Machine, login| {
            let programs = machine.digests(programs.iter().map(PathBuf::as_path), true, login).await?;
            Ok::<_, MachineError>((machine.read_folders([root.as_path(), &inner], "", login).await?, programs))
        };
        assert_eq!(read(&there, privilege).await?, read(&here, Privilege::User).await?, "{privilege:?} reading {batch:?}");
    }
    Ok(())
}

#[tokio::test]
async fn a_copy_over_ssh_of_what_a_path_holds_already_succeeds_as_it_does_here() -> Result<(), Box<dyn Error>> {
    let (_container, client) = Container::start().await?;
    let (there, home) = (Machine::from(client), TempDir::new_in("/tmp")?);
    for (path, source) in [("kept/same", "kept/file"), ("unit", "unit"), ("kept/deep/in", "kept")] {
        let (root, batch) = (home.path().join(path.replace('/', " ")), [(path, Content::Copy(source.into()))]);
        assert_eq!(placed(&there, &root, &batch, Privilege::User).await?, placed(&Machine::Local, &root, &batch, Privilege::User).await?, "`{path}` takes `{source}`");
    }
    Ok(())
}

#[tokio::test]
async fn a_batch_writes_nothing_through_a_link_it_places() -> Result<(), Box<dyn Error>> {
    let (_container, client) = Container::start().await?;
    let machine = Machine::from(client);
    let batch = [("/srv/way", Content::Link("/etc".into())), ("/srv/way/leak", file(b"x".into(), 0o600))].map(|(path, content)| Placement { path: path.into(), content });
    assert!(machine.place(batch.into(), Privilege::Root).await.is_err(), "a link holds no files of its own");
    let paths = ["/etc/leak", "/srv/way/leak"].map(Path::new);
    assert_eq!(machine.read_all(paths, Privilege::Root).await?, BTreeMap::new());
    Ok(())
}

#[tokio::test]
async fn a_batch_cut_at_any_step_leaves_its_first_paths_whole_and_the_others_as_they_were() -> Result<(), Box<dyn Error>> {
    const STEPS: &str = r#"mkdir -m 777 /srv/steps && cd /srv/steps && touch cut taken && chmod 666 cut taken
        printf '%s\n' '#!/bin/sh' 'printf . >>/srv/steps/taken' 'test "$(/usr/bin/stat -c %s /srv/steps/taken)" != "$(/usr/bin/cat /srv/steps/cut)" || exit 1' 'exec "/usr/bin/${0##*/}" "$@"' >step
        chmod 755 step
        for program in $(dpkg -L coreutils findutils | sed -n 's|^/usr/bin/||p' | grep -vx rm); do ln -s /srv/steps/step "/usr/local/bin/$program"; done"#;
    let (_container, client) = Container::start().await?;
    let (there, home) = (Machine::from(client), TempDir::new_in("/tmp")?);
    let batch = [("unit", file(b"later".into(), 0o604)), ("link", Content::Link("there".into())), ("box", Content::Copy("kept".into())), ("doomed", Content::Absent)];
    let mut stages = Vec::new();
    for end in 0..=batch.len() {
        stages.push(placed(&Machine::Local, &home.path().join(end.to_string()), &batch.iter().take(end).cloned().collect::<Vec<_>>(), Privilege::User).await?.1);
    }
    there.exec(shell(STEPS, [""; 0]), &[], Privilege::Root).await?;
    for privilege in LOGINS {
        for cut in 1.. {
            there.exec(["sh", "-c", r#": >/srv/steps/taken; echo "$1" >/srv/steps/cut"#, "sh", &cut.to_string()], &[], Privilege::User).await?;
            let (is_placed, found) = placed(&there, &home.path().join(format!("{privilege:?} {cut}")), &batch, privilege).await?;
            let taken = there.exec(["/usr/bin/cat", "/srv/steps/taken"], &[], Privilege::User).await?.len();
            let reached = stages.iter().position(|stage| *stage == found);
            assert!(if is_placed { reached == Some(batch.len()) } else { reached.is_some() && taken >= cut }, "{privilege:?}, cut at step {cut} of {taken}, placed: {is_placed}, left\n{found}");
            if taken < cut {
                assert!(cut > batch.len(), "the script ran {taken} steps past the ones that are cut");
                break;
            }
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_write_whose_caller_or_connection_goes_leaves_the_file_whole() -> Result<(), Box<dyn Error>> {
    const STAGED: &str = r#"cd "$1"; until find . -path './.*/unit' -size +0 | grep -q .; do sleep 0.01; done; echo staged
        while find . -mindepth 1 -name '.*' | grep -q .; do sleep 0.01; done"#;
    let (container, connected) = Container::start().await?;
    let (observer, home, endless) = (Machine::from(connected), TempDir::new_in("/tmp")?, NamedTempFile::new()?);
    endless.as_file().set_len(1 << 40)?;
    let work = async {
        for privilege in LOGINS {
            let client = Client::open(ClientConfig { max_sessions: Some(NonZero::<usize>::MIN), ..container.options.clone() }).await?;
            let (writer, root) = (Machine::from(client.clone()), home.path().join(format!("{privilege:?}")));
            let (path, bytes) = (root.join("unit"), vec![b'n'; 200_000]);
            let (_, later) = placed(&Machine::Local, &root, &[("unit", file(bytes.clone(), 0o604))], Privilege::User).await?;
            let (_, earlier) = placed(&writer, &root, &[], privilege).await?;
            for polls in 0.. {
                placed(&writer, &root, &[], privilege).await?;
                let is_done = abandoned(polls, writer.write(&path, &bytes, 0o604, privilege)).await.transpose()?.is_some();
                let found = listed(&writer, &root, privilege).await?;
                assert!(found == later || (found == earlier && !is_done), "{privilege:?}, dropped after {polls} polls, left {} bytes of listing", found.len());
                if is_done {
                    break;
                }
            }
            placed(&writer, &root, &[], privilege).await?;
            let mut staged = observer.lines(shell(STAGED, [&root]), Privilege::Root).await?;
            let leaving = async {
                let seen = staged.next().await.transpose();
                client.disconnect().await;
                seen
            };
            let (lost, seen) = tokio::join!(writer.upload(endless.path(), &path, 0o604, privilege), leaving);
            assert_eq!(seen?.as_deref(), Some(b"staged".as_slice()));
            assert_matches!(lost, Err(failure) if failure.is_connection_lost());
            assert_eq!((staged.next().await.transpose()?, listed(&observer, &root, Privilege::Root).await?), (None, earlier), "{privilege:?} placed a file that came in part");
        }
        Ok::<_, Box<dyn Error>>(())
    };
    timeout(Duration::from_secs(150), work).await?
}

#[tokio::test]
async fn a_login_tells_a_file_it_may_not_see_from_an_absent_one() -> Result<(), Box<dyn Error>> {
    let (_container, client) = Container::start().await?;
    let (machine, folder) = (Machine::from(client), Path::new("/etc/closed"));
    let [key, never] = ["app.key", "app.never"].map(|name| folder.join(name));
    machine.write(&key, b"key", 0o600, Privilege::Root).await?;
    machine.exec(["chmod", "700", "/etc/closed"], &[], Privilege::Root).await?;
    for hidden in [&key, &never] {
        assert_matches!(machine.read(hidden, Privilege::User).await, Err(MachineError::Io(denied)) if denied.kind() == ErrorKind::PermissionDenied);
    }
    assert_eq!(machine.read_all([key.as_path(), &never], Privilege::Root).await?, BTreeMap::from([(key.clone(), b"key".to_vec())]));
    machine.remove(folder, Privilege::Root).await?;
    assert_eq!(machine.read(&key, Privilege::User).await?, None);
    Ok(())
}
