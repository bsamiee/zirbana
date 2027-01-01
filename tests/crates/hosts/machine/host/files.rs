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
use tokio::time::timeout;
use zirbana_faults::cancel_after;
use zirbana_machine::commands::shell;
use zirbana_machine::files::{Content, File, Node, Ownership, Source};
use zirbana_machine::{Machine, MachineError, Privilege};
use zirbana_ssh::{Client, ClientConfig};

use super::start;

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn listed(machine: &Machine, roots: &[PathBuf]) -> Result<Vec<String>, MachineError> {
    const LISTED: &str = r#"PATH=${PATH#*/usr/local/bin:}
        for root do
            cd "$root" || exit
            for turn in 1 2 3 4 5 6 7 8 9; do test -n "$(find . -name '.?*')" || break; sleep 0.3; done
            find . -mindepth 1 ! -type p | sort | while IFS= read -r path; do
                if test -L "$path"; then echo "$path is $(readlink "$path")"; elif test -d "$path"; then echo "$path"
                else echo "$path $(ls -ld "$path" | cut -c1-10) $(cksum <"$path")"; fi
            done
            printf '\0'
        done"#;
    let printed = machine.exec(shell(LISTED).args(roots)).await?;
    Ok(String::from_utf8_lossy(&printed).split_terminator('\0').map(str::to_owned).collect())
}

fn unowned(node: Node<[u8; 32]>) -> Node<[u8; 32]> {
    let owner = Ownership { user: 0, user_name: String::new(), group: 0, group_name: String::new(), login_group: 0, is_own: true };
    match node {
        Node::File(file) => Node::File(File { owner, ..file }),
        Node::Link { target, node } => Node::Link { target, node: node.map(|node| Box::new(unowned(*node))) },
        kind @ (Node::Folder | Node::Other) => kind,
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn batches() -> impl Strategy<Value = Vec<(&'static str, Content)>> {
    const PATHS: [&str; 8] = ["unit", "link", "box", "box/other", "box/new", "new/er/file", "unit/under", r"-it's $HOME \ x"];
    let copy = select(vec!["kept", "kept/file", "never"]).prop_map(|source| Content::Copy(source.into()));
    let written = (vec(any::<u8>(), 0..40), select(vec![0o600, 0o755, 0o4711])).prop_map(|(bytes, mode)| Content::file(bytes, mode));
    vec((select(PATHS.to_vec()), prop_oneof![Just(Content::Absent), written, Just(Content::Link("else where".into())), copy]), 1..5)
}

fn rooted(root: &Path, batch: &[(&str, Content)]) -> Vec<(PathBuf, Content)> {
    let within = |content: &Content| if let Content::Copy(source) = content { Content::Copy(root.join(source)) } else { content.clone() };
    batch.iter().map(|(path, content)| (root.join(path), within(content))).collect()
}

async fn plant(machine: &Machine, roots: &[PathBuf]) -> Result<(), MachineError> {
    const TREE: &str = r#"set -e; umask 022; PATH=${PATH#*/usr/local/bin:}
        for root do
            mkdir -p "$root/box" "$root/kept/deep"; cd "$root"; ln -s 'else where' link
            ln -s circle circle; mkfifo pipe; printf earlier >unit; chmod 640 unit; printf out >box/other; printf in >kept/file
        done"#;
    machine.exec(shell(TREE).args(roots)).await.map(drop)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_batch_over_ssh_ends_and_reads_back_as_it_does_here() -> Result<(), Box<dyn Error>> {
    const MUSL: &str = r#"#!/bin/sh
        words=$(/usr/bin/ls "$@" 2>&1 >/dev/null) && exit
        printf '%s\n' "$words" | sed 's/Too many levels of symbolic links/Symbolic link loop/' >&2
        exit 2"#;
    let (_container, there) = start().await?;
    let home = TempDir::new_in("/tmp")?;
    let crowd = (0..500).map(|index| format!("{index:0>248}\n\u{1}\u{7f}Á\"'")).collect::<Vec<_>>();
    let crowded = crowd.iter().map(|name| (name.as_str(), Content::file(name.clone().into_bytes(), 0o755))).collect::<Vec<_>>();
    let drawn = vec(batches(), 32).new_tree(&mut TestRunner::deterministic()).map_err(|reason| reason.to_string())?.current();
    let through = |content| vec![("way", Content::Link("kept".into())), ("way/file", content)];
    let own = [("unit", "unit"), ("kept/deep/in", "kept")].map(|(path, source)| vec![(path, Content::Copy(source.into()))]);
    let drawn = drawn.into_iter().chain(own).chain([through(Content::file(b"leak", 0o600)), through(Content::Absent), crowded]).collect::<Vec<_>>();
    for privilege in [Privilege::User, Privilege::Root] {
        let roots = (0..drawn.len()).map(|case| home.path().join(format!("{privilege:?} {case}"))).collect::<Vec<_>>();
        let outcome = async |machine: &Machine| {
            plant(machine, &roots).await?;
            let placed = join_all(iter::zip(&roots, &drawn).map(|(root, batch)| machine.place(rooted(root, batch)))).await;
            let ends = iter::zip(placed, listed(machine, &roots).await?).collect::<Vec<_>>();
            let crowd = roots.last().zip(drawn.last()).map_or_default(|(root, batch)| rooted(root, batch));
            assert!(machine.are_placed(&crowd).await?, "files without an owner belong to who placed them");
            let entries = machine.read_folders(roots.iter(), "").await?;
            let paths = iter::chain(entries.keys().cloned(), roots.iter().map(|root| root.join("pipe")));
            let nodes = machine.observe::<[u8; 32]>(paths).await?.into_iter().map(|(path, node)| (path, unowned(node))).collect::<BTreeMap<_, _>>();
            let contents = entries.into_iter().map(|(path, content)| (path, content.bytes().map(<[u8]>::to_vec).ok_or(content))).collect::<BTreeMap<_, _>>();
            Ok::<_, MachineError>((ends, (contents, nodes)))
        };
        let ((want, known), (got, read)) = (outcome(&Machine::LOCAL).await?, outcome(&there.with_privilege(privilege)).await?);
        for (batch, ((remote, actual), (local, expected))) in iter::zip(&drawn, iter::zip(got, want)) {
            assert_eq!((remote.as_ref().ok(), actual), (local.as_ref().ok(), expected), "{privilege:?} placing {batch:?} over SSH {remote:?}, locally {local:?}");
        }
        assert_eq!(read, known, "{privilege:?} reading");
        there.root().place([("/usr/local/bin/ls", Content::file(MUSL, 0o755))]).await?;
    }
    Ok(())
}

#[tokio::test]
async fn a_placed_file_has_its_owner_and_what_cannot_be_placed_leaves_all_as_it_was() -> Result<(), Box<dyn Error>> {
    const NUMBERS: &str = r#"printf '%s' "$(id -u games):$(getent group adm | cut -d: -f3)""#;
    const MOVED: &str = r#"cd "$1" && mkdir box kept spare && ln -s kept way && printf moved >one && printf replaced >box/file"#;
    const READ_ONLY: &str = "mkdir /srv/read-only && mount -t tmpfs tmpfs /srv/read-only && echo earlier >/srv/read-only/file && mount -o remount,ro /srv/read-only";
    let (_container, there) = start().await?;
    let root = Path::new("/srv/owned");
    let numbers = String::from_utf8(there.exec(shell(NUMBERS)).await?)?;
    let owned = |owner: &str| Ok::<_, io::Error>(Content::File { source: Source::Bytes(b"key".to_vec().into()), mode: 0o4640, owner: Some(owner.parse()?) });
    let place = async |content| there.root().place([(root.join("key"), content)]).await;
    let observed = async || Ok::<_, MachineError>(there.root().observe::<[u8; 32]>([&root.join("key")]).await?.into_values().next());
    for (content, is_same) in [
        (owned("games:adm")?, false),
        (owned(&numbers)?, true),
        (owned("games")?, false),
        (owned("games:games")?, true),
        (owned("4000")?, false),
        (Content::file(b"key", 0o4640), false),
        (owned("root")?, true),
    ] {
        let is_there = async || Ok::<_, MachineError>(observed().await?.is_some_and(|node| node.matches(&content)));
        assert_eq!((is_there().await?, place(content.clone()).await?.len(), is_there().await?), (is_same, usize::from(!is_same), true), "{content:?} after the one before it");
    }
    let before = observed().await?;
    assert_matches!(place(owned("nobody-here")?).await, Err(MachineError::Command { .. }));
    assert_eq!(observed().await?, before, "a refused owner changed the file");

    let empty = root.join("folder");
    there.root().exec([OsStr::new("mkdir"), empty.as_os_str()]).await?;
    there.root().remove_empty([empty.as_path(), root]).await?;
    assert_eq!(there.root().observe::<()>([empty.as_path(), root]).await?, [(root.to_owned(), Node::Folder)].into(), "a folder that holds something stays");
    there.root().exec(shell(MOVED).args([root])).await?;
    let moved = [("kept", Content::Absent), ("box", Content::Copy("spare".into())), ("one", Content::Absent), ("way/one", Content::Copy("one".into()))];
    assert_matches!(there.root().place(rooted(root, &moved)).await, Err(lost) if lost.kind() == ErrorKind::NotFound);
    for content in ["moved", "replaced"] {
        there.root().exec([OsStr::new("grep"), OsStr::new("-rqx"), OsStr::new(content), root.as_os_str()]).await?;
    }
    let pipe = TempDir::new()?;
    Command::new("mkfifo").arg(pipe.path().join("pipe")).status()?;
    for machine in [&Machine::LOCAL, &there] {
        let folder = TempDir::new_in("/tmp")?;
        for source in [pipe.path().join("pipe"), "/proc/self/status".into()] {
            let path = folder.path().join("uploaded");
            let placed = timeout(Duration::from_secs(10), machine.place([(path.as_path(), Content::File { source: Source::File(source.clone()), mode: 0o600, .. })])).await?;
            let node = machine.observe::<()>([&path]).await?.remove(&path);
            assert!(placed.is_err() && node.is_none(), "{} has no length to rely on and left {node:?}: {placed:?}", source.display());
        }
    }
    let [key, never] = ["/etc/closed/key", "/etc/closed/never"].map(Path::new);
    there.root().place([(key, Content::file(b"key", 0o600))]).await?;
    there.root().exec(["chmod", "700", "/etc/closed"]).await?;
    for hidden in [key, never] {
        let (read, placed) = (there.read(hidden).await, there.place([(hidden, Content::file(b"key", 0o600))]).await);
        assert_eq!([read.map(drop), placed.map(drop)].map(|refused| refused.map_err(|denied| denied.kind())), [Err(ErrorKind::PermissionDenied); 2], "{}", hidden.display());
    }
    there.root().exec(shell(READ_ONLY)).await?;
    for content in [Content::file(b"later", 0o644), Content::Absent] {
        let refused = there.root().place([("/srv/read-only/file", content.clone())]).await;
        assert_eq!(refused.map_err(|failure| failure.kind()), Err(ErrorKind::ReadOnlyFilesystem), "{content:?}");
    }
    Ok(())
}

#[tokio::test]
async fn a_batch_cut_at_any_step_leaves_its_first_paths_whole_and_the_others_as_they_were() -> Result<(), Box<dyn Error>> {
    const STEPS: &str = r#"cd /usr/local/bin && printf '%s\n' '#!/bin/sh' 'printf . >>"$HOME/taken"' \
            'test "$(/usr/bin/stat -c %s "$HOME/taken")" != "$(/usr/bin/cat "$HOME/cut")" || exit 1' 'exec "/usr/bin/${0##*/}" "$@"' >step
        chmod 755 step
        for program in $(dpkg -L coreutils findutils | sed -n 's|^/usr/bin/||p' | grep -vx rm); do ln -s step "$program"; done"#;
    let (_container, there) = start().await?;
    let home = TempDir::new_in("/tmp")?;
    let copied = Content::Copy("kept".into());
    let batch = [("unit", Content::file(b"later", 0o604)), ("link", Content::Link("there".into())), ("box", copied), ("kept", Content::Absent)];
    let prefixes = (0..=batch.len()).map(|end| home.path().join(end.to_string())).collect::<Vec<_>>();
    plant(&Machine::LOCAL, &prefixes).await?;
    for (end, root) in prefixes.iter().enumerate() {
        Machine::LOCAL.place(rooted(root, batch.get(..end).unwrap_or_default())).await?;
    }
    let stages = listed(&Machine::LOCAL, &prefixes).await?;
    there.root().exec(shell(STEPS)).await?;
    for cut in 1.. {
        let roots = [home.path().join(format!("cut {cut}"))];
        plant(&there, &roots).await?;
        there.exec(["sh", "-c", r#": >taken; echo "$0" >cut"#, &cut.to_string()]).await?;
        let is_placed = there.place(roots.iter().flat_map(|root| rooted(root, &batch))).await.is_ok();
        let taken = there.exec(["/usr/bin/cat", "taken"]).await?.len();
        let state = listed(&there, &roots).await?.concat();
        let (hidden, shown): (Vec<_>, Vec<_>) = state.lines().partition(|entry| entry.starts_with("./."));
        let reached = stages.iter().position(|stage| stage.lines().eq(shown.iter().copied()));
        let is_former = hidden.iter().all(|entry| entry.contains(".gone"));
        let is_whole = if is_placed { reached == Some(batch.len()) && hidden.is_empty() } else { reached.is_some() && is_former && taken >= cut };
        assert!(is_whole, "cut at step {cut} of {taken}, placed: {is_placed}, left\n{state}");
        if taken < cut {
            assert_ne!(taken, 0, "no step of the script is cut");
            break;
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_batch_whose_caller_or_connection_goes_is_placed_whole_or_not_at_all() -> Result<(), Box<dyn Error>> {
    const SLOW: &str = "#!/bin/sh\nsleep 0.1\nexec \"/usr/bin/${0##*/}\" \"$@\"\n";
    const REACHED: &str = r#"cd "$1"; until eval "$2"; do sleep 0.01; done; echo reached"#;
    const STAGED: &str = "find . -path './.*/third' -size +0 | grep -q .";
    const BEGUN: &str = "grep -q later first && ! grep -q later third";
    let ((container, observer), endless) = (start().await?, NamedTempFile::new()?);
    endless.as_file().set_len(1 << 40)?;
    observer.root().place(["mv", "rm"].map(|name| (Path::new("/usr/local/bin").join(name), Content::file(SLOW, 0o755)))).await?;
    for privilege in [Privilege::User, Privilege::Root] {
        let roots = [PathBuf::from(format!("/home/trial/{privilege:?}"))];
        let [root] = &roots;
        let batch = |text: &str| ["first", "second", "third"].map(|name| (root.join(name), Content::file(text.repeat(10_000), 0o604)));
        let placed = async |text: &str| {
            observer.with_privilege(privilege).place(batch(text)).await?;
            listed(&observer.root(), &roots).await
        };
        let open = async || Client::open(ClientConfig { max_sessions: NonZero::<usize>::MIN, ..container.options.clone() }).await;
        let [later, earlier] = [placed("later").await?, placed("earlier").await?];
        let writer = Machine::from(open().await?).with_privilege(privilege);
        for polls in 0.. {
            let is_done = cancel_after(polls, writer.place(batch("later"))).await.transpose()?.is_some();
            let state = listed(&observer.root(), &roots).await?;
            assert!(state == later || (state == earlier && !is_done), "{privilege:?}, dropped after {polls} polls, left {state:?}");
            placed("earlier").await?;
            if is_done {
                break;
            }
        }
        let third = Content::File { source: Source::File(endless.path().into()), mode: 0o604, .. };
        for (moment, third, want) in [(STAGED, third, &earlier), (BEGUN, Content::file("later".repeat(10_000), 0o604), &later)] {
            let (client, [first, second, _]) = (open().await?, batch("later"));
            let writer = Machine::from(client.clone()).with_privilege(privilege);
            let mut watching = observer.root().lines(shell(REACHED).args([root.as_os_str(), moment.as_ref()])).await?;
            let leaving = async {
                let reached = watching.next().await.transpose();
                client.disconnect().await;
                reached
            };
            let (lost, reached) = tokio::join!(writer.place([first, second, (root.join("third"), third)]), leaving);
            assert_eq!(reached?.as_deref(), Some(b"reached".as_slice()));
            assert_matches!(lost, Err(failure) if failure.is_connection_lost(), "{privilege:?} at `{moment}`");
            assert_eq!(listed(&observer.root(), &roots).await?, *want, "{privilege:?} at `{moment}`");
        }
    }
    Ok(())
}
