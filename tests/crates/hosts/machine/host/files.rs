use core::{assert_matches, error::Error, iter, num::NonZero, time::Duration};
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::process::Command;

use futures::{StreamExt, future::join_all};
use proptest::strategy::{Just, Strategy, ValueTree};
use proptest::test_runner::TestRunner;
use proptest::{arbitrary::any, collection::vec, prop_oneof, sample::select};
use tempfile::{NamedTempFile, TempDir};
use tokio::time::{sleep, timeout};
use zirbana_faults::abandoned;
use zirbana_machine::commands::{Privilege, shell};
use zirbana_machine::files::{Content, Node, Placement, Source};
use zirbana_machine::{Machine, MachineError};
use zirbana_ssh::{Client, ClientConfig};
use zirbana_ssh_tests::Container;

// --- [FIXTURES] ------------------------------------------------------------------------

fn batches() -> impl Strategy<Value = Vec<(&'static str, Content)>> {
    const PATHS: [&str; 8] = ["unit", "link", "box", "box/other", "box/new", "new/er/file", "unit/under", r"-it's $HOME \ x"];
    let copy = select(vec!["kept", "kept/file", "never"]).prop_map(|source| Content::Copy(source.into()));
    let written = (vec(any::<u8>(), 0..40), select(vec![0o600, 0o755, 0o4711])).prop_map(|(bytes, mode)| Content::file(bytes, mode));
    vec((select(PATHS.to_vec()), prop_oneof![Just(Content::Absent), written, Just(Content::Link("else where".into())), copy]), 1..5)
}

fn rooted(root: &Path, batch: &[(&str, Content)]) -> Vec<Placement> {
    let within = |content: &Content| if let Content::Copy(source) = content { Content::Copy(root.join(source)) } else { content.clone() };
    batch.iter().map(|(path, content)| Placement { path: root.join(path), content: within(content) }).collect()
}

async fn plant(machine: &Machine, roots: &[PathBuf], privilege: Privilege) -> Result<(), MachineError> {
    const TREE: &str = r#"set -e; umask 022; PATH=${PATH#*/usr/local/bin:}
        for root do
            mkdir -p "$root/box" "$root/kept/deep"; cd "$root"; ln -s 'else where' link
            printf earlier >unit; chmod 640 unit; printf out >box/other; printf in >kept/file
        done"#;
    machine.exec(shell(TREE, roots), &[], privilege).await.map(drop)
}

async fn listed(machine: &Machine, roots: &[PathBuf], privilege: Privilege) -> Result<Vec<String>, MachineError> {
    const LISTED: &str = r#"PATH=${PATH#*/usr/local/bin:}
        for root do
            cd "$root" || exit
            for turn in 1 2 3 4 5 6 7 8 9; do test -n "$(find . -name '.?*')" || break; sleep 0.3; done
            find . -mindepth 1 | sort | while IFS= read -r path; do
                if test -L "$path"; then echo "$path is $(readlink "$path")"; elif test -d "$path"; then echo "$path"
                else echo "$path $(ls -ld "$path" | cut -c1-10) $(cksum <"$path")"; fi
            done
            printf '\0'
        done"#;
    let printed = machine.exec(shell(LISTED, roots), &[], privilege).await?;
    Ok(String::from_utf8_lossy(&printed).split_terminator('\0').map(str::to_owned).collect())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_batch_over_ssh_ends_and_reads_back_as_it_does_here() -> Result<(), Box<dyn Error>> {
    let (_container, client) = Container::start().await?;
    let (there, home) = (Machine::from(client), TempDir::new_in("/tmp")?);
    let crowd = (0..500).map(|index| format!("{index:0>248}\n\u{1}\u{7f}Á\"'")).collect::<Vec<_>>();
    let crowded = crowd.iter().map(|name| (name.as_str(), Content::file(name.clone().into_bytes(), 0o755))).collect::<Vec<_>>();
    let drawn = vec(batches(), 32).new_tree(&mut TestRunner::deterministic()).map_err(|reason| reason.to_string())?.current();
    let through = |content| vec![("way", Content::Link("kept".into())), ("way/file", content)];
    let own = [("unit", "unit"), ("kept/deep/in", "kept")].map(|(path, source)| vec![(path, Content::Copy(source.into()))]);
    let drawn = drawn.into_iter().chain(own).chain([through(Content::file(b"leak", 0o600)), through(Content::Absent), crowded]).collect::<Vec<_>>();
    for privilege in [Privilege::User, Privilege::Root] {
        let roots = (0..drawn.len()).map(|case| home.path().join(format!("{privilege:?} {case}"))).collect::<Vec<_>>();
        let held = async |machine: &Machine, login| {
            plant(machine, &roots, login).await?;
            let placed = join_all(iter::zip(&roots, &drawn).map(|(root, batch)| machine.place(rooted(root, batch), login))).await;
            let ends = iter::zip(placed, listed(machine, &roots, login).await?).collect::<Vec<_>>();
            let entries = machine.read_folders(roots.iter().map(PathBuf::as_path), "", login).await?;
            let nodes = machine.observe::<[u8; 32]>(entries.keys().map(PathBuf::as_path), login).await?;
            let files = nodes.into_iter().filter_map(|(path, node)| if let Node::File(file) = node { Some((path, (file.mode, file.content))) } else { None });
            Ok::<_, MachineError>((ends, (entries, files.collect::<BTreeMap<_, _>>())))
        };
        let ((want, known), (got, read)) = (held(&Machine::Local, Privilege::User).await?, held(&there, privilege).await?);
        for (batch, ((remote, actual), (local, expected))) in iter::zip(&drawn, iter::zip(got, want)) {
            assert_eq!((remote.as_ref().ok(), actual), (local.as_ref().ok(), expected), "{privilege:?} placing {batch:?} over SSH {remote:?}, locally {local:?}");
        }
        assert_eq!(read, known, "{privilege:?} reading");
    }
    Ok(())
}

#[tokio::test]
async fn a_placed_file_has_its_owner_and_a_path_is_observed_as_what_stands_there() -> Result<(), Box<dyn Error>> {
    const NUMBERS: &str = r#"printf '%s' "$(id -u games):$(getent group adm | cut -d: -f3)""#;
    const OTHERS: &str = r#"cd "$1" && mkdir folder && ln -s key link && ln -s never dangling && mkfifo pipe"#;
    const MOVED: &str = r#"cd "$1" && mkdir kept && ln -s kept way && printf moved >one"#;
    let (_container, client) = Container::start().await?;
    let (there, root) = (Machine::from(client), Path::new("/srv/owned"));
    let numbers = String::from_utf8(there.exec(shell(NUMBERS, [""; 0]), &[], Privilege::User).await?)?;
    let owned = |owner: &str| Ok::<_, io::Error>(Content::File { source: Source::Bytes(b"key".to_vec().into()), mode: 0o4640, owner: Some(owner.parse()?) });
    let place = async |content| there.place(vec![Placement { path: root.join("key"), content }], Privilege::Root).await;
    let observed = async || Ok::<_, MachineError>(there.observe::<[u8; 32]>([root.join("key").as_path()], Privilege::Root).await?.into_values().next());
    let first = owned("games:adm")?;
    place(first.clone()).await?;
    for (content, is_same) in [
        (first, true),
        (owned(&numbers)?, true),
        (owned("games")?, false),
        (Content::file(b"key", 0o4640), false),
        (owned("games:games")?, false),
        (owned("root")?, false),
        (Content::file(b"key", 0o640), false),
        (Content::file(b"other", 0o4640), false),
        (Content::Link("key".into()), false),
    ] {
        assert_eq!(observed().await?.map(|node| node.matches(&content)), Some(is_same), "{content:?}");
    }
    for content in [owned("games")?, owned("4000")?, Content::file(b"key", 0o4640), owned("games:adm")?] {
        let changes = [place(content.clone()).await?.len(), place(content.clone()).await?.len()];
        assert_eq!((changes, observed().await?.map(|node| node.matches(&content))), ([1, 0], Some(true)), "{content:?}");
    }
    let before = observed().await?;
    assert_matches!(place(owned("nobody-here")?).await, Err(MachineError::Command { .. }));
    assert_eq!(observed().await?, before, "a refused owner changed the file");

    there.exec(shell(OTHERS, [root]), &[], Privilege::Root).await?;
    let paths = ["dangling", "folder", "key", "link", "never", "pipe"].map(|name| root.join(name));
    let nodes = there.observe::<Vec<u8>>(paths.iter().map(PathBuf::as_path), Privilege::Root).await?.into_values().collect::<Vec<_>>();
    assert_matches!(
        nodes.as_slice(),
        [Node::Link { node: None, .. }, Node::Folder, Node::File(key), Node::Link { target, node: Some(linked) }, Node::Other]
            if target == Path::new("key") && key.content == b"key" && **linked == Node::File(key.clone()),
        "{nodes:?}"
    );
    there.exec(shell(MOVED, [root]), &[], Privilege::Root).await?;
    let moved = [("kept", Content::Absent), ("one", Content::Absent), ("way/one", Content::Copy("one".into()))];
    assert_matches!(there.place(rooted(root, &moved), Privilege::Root).await, Err(MachineError::Command { .. }));
    there.exec([OsStr::new("grep"), OsStr::new("-rqx"), OsStr::new("moved"), root.as_os_str()], &[], Privilege::Root).await?;
    let pipe = TempDir::new()?;
    Command::new("mkfifo").arg(pipe.path().join("pipe")).status()?;
    for machine in [&Machine::Local, &there] {
        let folder = TempDir::new_in("/tmp")?;
        for source in [pipe.path().join("pipe"), "/proc/self/status".into()] {
            let path = folder.path().join("uploaded");
            let placed = timeout(Duration::from_secs(10), machine.place([(path.as_path(), Content::File { source: Source::File(source.clone()), mode: 0o600, .. })], Privilege::User)).await?;
            let node = machine.observe::<()>([path.as_path()], Privilege::User).await?.remove(&path);
            assert!(placed.is_err() && node.is_none(), "{} has no length to rely on and left {node:?}: {placed:?}", source.display());
        }
    }
    let [key, never] = ["/etc/closed/key", "/etc/closed/never"].map(Path::new);
    there.place([(key, Content::file(b"key", 0o600))], Privilege::Root).await?;
    there.exec(["chmod", "700", "/etc/closed"], &[], Privilege::Root).await?;
    for hidden in [key, never] {
        assert_matches!(there.read(hidden, Privilege::User).await, Err(MachineError::Io(denied)) if denied.kind() == ErrorKind::PermissionDenied);
    }
    Ok(())
}

#[tokio::test]
async fn a_batch_cut_at_any_step_leaves_its_first_paths_whole_and_the_others_as_they_were() -> Result<(), Box<dyn Error>> {
    const STEPS: &str = r#"cd /usr/local/bin && printf '%s\n' '#!/bin/sh' 'printf . >>"$HOME/taken"' \
            'test "$(/usr/bin/stat -c %s "$HOME/taken")" != "$(/usr/bin/cat "$HOME/cut")" || exit 1' 'exec "/usr/bin/${0##*/}" "$@"' >step
        chmod 755 step
        for program in $(dpkg -L coreutils findutils | sed -n 's|^/usr/bin/||p' | grep -vx rm); do ln -s step "$program"; done"#;
    let (_container, client) = Container::start().await?;
    let (there, home) = (Machine::from(client), TempDir::new_in("/tmp")?);
    let copied = Content::Copy("kept".into());
    let batch = [("unit", Content::file(b"later", 0o604)), ("link", Content::Link("there".into())), ("box", copied), ("kept", Content::Absent)];
    let prefixes = (0..=batch.len()).map(|end| home.path().join(end.to_string())).collect::<Vec<_>>();
    plant(&Machine::Local, &prefixes, Privilege::User).await?;
    for (end, root) in prefixes.iter().enumerate() {
        Machine::Local.place(rooted(root, batch.get(..end).unwrap_or_default()), Privilege::User).await?;
    }
    let stages = listed(&Machine::Local, &prefixes, Privilege::User).await?;
    there.exec(shell(STEPS, [""; 0]), &[], Privilege::Root).await?;
    for cut in 1.. {
        let roots = [home.path().join(format!("cut {cut}"))];
        plant(&there, &roots, Privilege::User).await?;
        there.exec(["sh", "-c", r#": >taken; echo "$0" >cut"#, &cut.to_string()], &[], Privilege::User).await?;
        let is_placed = there.place(roots.iter().flat_map(|root| rooted(root, &batch)), Privilege::User).await.is_ok();
        let taken = there.exec(["/usr/bin/cat", "taken"], &[], Privilege::User).await?.len();
        let found = listed(&there, &roots, Privilege::User).await?.concat();
        let reached = stages.iter().position(|stage| *stage == found);
        let is_whole = if is_placed { reached == Some(batch.len()) } else { reached.is_some() && taken >= cut };
        assert!(is_whole, "cut at step {cut} of {taken}, placed: {is_placed}, left\n{found}");
        if taken < cut {
            assert_ne!(taken, 0, "no step of the script is cut");
            break;
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_write_whose_caller_or_connection_goes_leaves_the_file_whole() -> Result<(), Box<dyn Error>> {
    const STAGED: &str = r#"cd "$1"; until find . -path './.*/unit' -size +0 | grep -q .; do sleep 0.01; done; echo staged
        while find . -mindepth 1 -name '.*' | grep -q .; do sleep 0.01; done"#;
    const SLOW: &str = r#"printf '%s\n' '#!/bin/sh' 'sleep 1' 'exec /usr/bin/rm "$@"' >/usr/local/bin/rm; chmod 755 /usr/local/bin/rm
        until test "$(stat -c %s "$1/unit")" = 200000; do sleep 0.01; done; echo placed"#;
    let (container, connected) = Container::start().await?;
    let (observer, home, endless) = (Machine::from(connected), TempDir::new_in("/tmp")?, NamedTempFile::new()?);
    let (here, bytes) = (Machine::Local, vec![b'n'; 200_000]);
    endless.as_file().set_len(1 << 40)?;
    for privilege in [Privilege::User, Privilege::Root] {
        let client = Client::open(ClientConfig { max_sessions: NonZero::<usize>::MIN, ..container.options.clone() }).await?;
        let (writer, root) = (Machine::from(client.clone()), home.path().join(format!("{privilege:?}")));
        let (path, roots) = (root.join("unit"), [root]);
        plant(&here, &roots, Privilege::User).await?;
        let unit = |text: &[u8]| [(path.clone(), Content::file(text.to_vec(), 0o604))];
        here.place(unit(&bytes), Privilege::User).await?;
        plant(&writer, &roots, privilege).await?;
        writer.place(unit(b"earlier"), privilege).await?;
        let (earlier, later) = (listed(&writer, &roots, privilege).await?, listed(&here, &roots, Privilege::User).await?);
        for polls in 0.. {
            let is_done = abandoned(polls, writer.place(unit(&bytes), privilege)).await.transpose()?.is_some();
            let found = listed(&writer, &roots, privilege).await?;
            assert!(found == later || (found == earlier && !is_done), "{privilege:?}, dropped after {polls} polls, left {found:?}");
            writer.place(unit(b"earlier"), privilege).await?;
            if is_done {
                break;
            }
        }
        let mut cleaning = observer.lines(shell(SLOW, &roots), Privilege::Root).await?;
        tokio::select! {
            ended = async { sleep(Duration::from_millis(300)).await; writer.place(unit(&bytes), privilege).await } => return Err(format!("the write ended before its caller left: {ended:?}").into()),
            placed = cleaning.next() => assert_eq!(placed.transpose()?.as_deref(), Some(b"placed".as_slice())),
        }
        assert_eq!(listed(&writer, &roots, privilege).await?, later, "{privilege:?} left what it staged");
        observer.exec(["/usr/bin/rm", "/usr/local/bin/rm"], &[], Privilege::Root).await?;
        let mut staged = observer.lines(shell(STAGED, &roots), Privilege::Root).await?;
        let leaving = async {
            let seen = staged.next().await.transpose();
            client.disconnect().await;
            seen
        };
        let (lost, seen) = tokio::join!(writer.place([(path.as_path(), Content::File { source: Source::File(endless.path().into()), mode: 0o600, .. })], privilege), leaving);
        assert_eq!(seen?.as_deref(), Some(b"staged".as_slice()));
        assert_matches!(lost, Err(failure) if failure.is_connection_lost());
        assert_eq!(staged.next().await.transpose()?, None, "what was staged goes with its connection");
        assert_eq!(listed(&observer, &roots, Privilege::Root).await?, later, "{privilege:?} placed a file that came in part");
    }
    Ok(())
}
