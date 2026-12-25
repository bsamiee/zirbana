use core::assert_matches;
use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use futures::StreamExt;
use hmac_sha256::Hash;
use itertools::iproduct;
use tempfile::TempDir;
use tokio::time::timeout;
use zirbana_faults::abandoned;
use zirbana_machine::commands::{Privilege, shell};
use zirbana_machine::files::{Content, Entry, Placement};
use zirbana_machine::{Machine, MachineError};
use zirbana_ssh::{Client, ClientConfig};
use zirbana_ssh_tests::Container;

// --- [FIXTURES] ------------------------------------------------------------------------

const OWNERS: [(Privilege, &str); 2] = [(Privilege::User, "trial"), (Privilege::Root, "root")];

const FOLDER: &str = "/srv/new 'folder' $draft";

async fn earlier(machine: &Machine, owner: &str) -> Result<(), MachineError> {
    const EARLIER: &str = r#"PATH=/usr/bin
        rm -rf -- "$1" && install -d -o "$2" -- "$1" && cd "$1" && printf earlier >unit && chmod 640 unit && chown "$2" unit"#;
    machine.exec(shell(EARLIER, [FOLDER, owner]), &[], Privilege::Root).await.map(drop)
}

async fn held(machine: &Machine) -> Result<Vec<u8>, MachineError> {
    const HELD: &str = r#"PATH=/usr/bin; cd "$1" && find . -mindepth 1 -printf '%P %m\n' | sort && cat unit"#;
    machine.exec(shell(HELD, [FOLDER]), &[], Privilege::Root).await
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_placement_cut_at_any_step_leaves_each_file_whole() -> Result<(), Box<dyn Error>> {
    const STEPS: &str = r#"PATH=/usr/bin
        mkdir -m 777 /srv/steps && cd /srv/steps && touch cut taken && chmod 666 cut taken
        printf '%s\n' '#!/bin/sh' 'printf . >>/srv/steps/taken' 'test "$(/usr/bin/stat -c %s /srv/steps/taken)" != "$(/usr/bin/cat /srv/steps/cut)" || exit 1' 'exec "/usr/bin/${0##*/}" "$@"' >step
        chmod 755 step
        for program in $(dpkg -L coreutils | sed -n 's|^/usr/bin/||p'); do ln -s /srv/steps/step "/usr/sbin/$program"; done"#;
    let (_container, client) = Container::start().await?;
    let machine = Machine::from(client);
    machine.exec(shell(STEPS, [""; 0]), &[], Privilege::Root).await?;
    let at = |name: &str| Path::new(FOLDER).join(name);
    let unit = |name: &str| Placement { path: at(name), content: Content::File { bytes: b"later".to_vec(), mode: 0o604 } };
    let batch = [unit("unit"), Placement { path: at("link"), content: Content::Link("else where".into()) }, Placement { path: at("gone"), content: Content::Absent }];
    let single: &[&[u8]] = &[b"unit 640\nearlier", b"unit 604\nlater"];
    let joint: &[&[u8]] = &[b"unit 640\nearlier", b"unit 604\nlater", b"link 777\nunit 604\nlater"];
    let failing = async |cut: usize| machine.exec(["sh", "-c", r#": >/srv/steps/taken; echo "$1" >/srv/steps/cut"#, "sh", &cut.to_string()], &[], Privilege::User).await;
    for ((privilege, owner), is_batch) in iproduct!(OWNERS, [false, true]) {
        let states = if is_batch { joint } else { single };
        for cut in 1.. {
            earlier(&machine, owner).await?;
            failing(cut).await?;
            let outcome = if is_batch { machine.place(batch.to_vec(), privilege).await } else { machine.write(&at("unit"), b"later", 0o604, privilege).await };
            let taken = String::from_utf8(machine.exec(["/usr/bin/stat", "-c", "%s", "/srv/steps/taken"], &[], Privilege::User).await?)?.trim_end().parse::<usize>()?;
            let found = held(&machine).await?;
            assert!(states.contains(&found.as_slice()), "{privilege:?} cut at step {cut} left `{}`", found.escape_ascii());
            if outcome.is_ok() {
                assert_eq!(states.last(), Some(&found.as_slice()), "{privilege:?} passed when cut at step {cut}");
            }
            if taken < cut {
                assert_ne!(taken, 0, "the placement takes no step that is cut");
                outcome?;
                break;
            }
        }
        earlier(&machine, owner).await?;
        failing(0).await?;
        let refused = machine.place(vec![unit("unit"), unit("unit/beneath")], privilege).await;
        assert_matches!(refused, Err(MachineError::Command { .. }), "a file holds no other file");
        assert_eq!(held(&machine).await?, b"unit 640\nearlier", "a batch with a file that has no place changes nothing");
    }
    Ok(())
}

#[tokio::test]
async fn a_write_whose_caller_or_connection_goes_leaves_the_file_whole() -> Result<(), Box<dyn Error>> {
    const SEVER: &str = r#"PATH=/usr/bin
        staged() { find "$1" -mindepth 1 ! -name unit -size +0 | grep -q .; }
        echo watching
        until staged "$1"; do :; done
        kill -KILL "$2"
        while staged "$1"; do sleep 0.01; done"#;
    let (container, client) = Container::start().await?;
    let observer = Machine::from(client);
    let path = Path::new(FOLDER).join("unit");
    let (short, long) = (vec![b'n'; 200_000], vec![b'n'; 32 << 20]);
    let work = async {
        for (privilege, owner) in OWNERS {
            let writer = Machine::from(Client::open(ClientConfig { max_sessions: Some(NonZero::<usize>::MIN), ..container.options.clone() }).await?);
            for polls in 0.. {
                earlier(&writer, owner).await?;
                let is_done = abandoned(polls, writer.write(&path, &short, 0o604, privilege)).await.transpose()?.is_some();
                let found = held(&writer).await?;
                let is_whole = found == b"unit 640\nearlier" || found.strip_prefix(b"unit 604\n") == Some(short.as_slice());
                assert!(is_whole, "{privilege:?} dropped after {polls} polls left {} bytes: `{}`", found.len(), found.iter().take(80).copied().collect::<Vec<_>>().escape_ascii());
                if is_done {
                    break;
                }
            }

            earlier(&observer, owner).await?;
            let connection = String::from_utf8(writer.exec(["sh", "-c", "echo $PPID"], &[], Privilege::User).await?)?;
            let mut severing = observer.lines(shell(SEVER, [FOLDER, connection.trim_end()]), Privilege::Root).await?;
            assert_eq!(severing.next().await.transpose()?.as_deref(), Some(b"watching".as_slice()));
            let lost = writer.write(&path, &long, 0o604, privilege).await;
            assert_matches!(lost, Err(failure) if failure.is_connection_lost());
            assert_eq!(severing.next().await.transpose()?, None, "the staged file goes with its connection");
            assert_eq!(held(&observer).await?, b"unit 640\nearlier", "{privilege:?} placed a file that came in part");
        }
        Ok::<_, Box<dyn Error>>(())
    };
    timeout(Duration::from_secs(120), work).await?
}

#[tokio::test]
async fn a_write_replaces_the_name_it_was_given_and_nothing_behind_it() -> Result<(), Box<dyn Error>> {
    const HELD: &str = r#"
        mkdir -p "$1/kept" && cd "$1" && printf inside >kept/file && printf target >target && ln -s target link
        printf earlier >unit && ln unit generation && printf doomed >doomed"#;
    let (_container, client) = Container::start().await?;
    let source = tempfile::NamedTempFile::new()?;
    fs_err::write(&source, b"later \0\xFF\n")?;
    for (machine, privilege) in [(Machine::Local, Privilege::User), (Machine::from(client.clone()), Privilege::User), (Machine::from(client), Privilege::Root)] {
        let folder = TempDir::new_in("/tmp")?;
        let at = |name: &str| folder.path().join(name);
        machine.exec(shell(HELD, [folder.path()]), &[], privilege).await?;
        machine.upload(source.path(), &at("unit"), 0o604, privilege).await?;
        machine.write(&at("link"), b"later", 0o604, privilege).await?;
        let copies = [("copied", "kept"), ("doomed", "never")].map(|(name, from)| Placement { path: at(name), content: Content::Copy(at(from)) });
        machine.place(copies.into(), privilege).await?;
        let refused = [machine.write(&at("kept"), b"later", 0o604, privilege).await, machine.link(Path::new("target"), &at("kept"), privilege).await];
        assert_matches!(refused, [Err(_), Err(_)], "a folder stays where a file was to go");
        let listed = machine.read_folders([folder.path(), &at("kept"), &at("copied")], "", privilege).await?;
        let want = [("copied/file", "inside"), ("generation", "earlier"), ("kept/file", "inside"), ("link", "later"), ("target", "target"), ("unit", "later \0\u{FFFD}\n")];
        let read = listed.into_iter().map(|(path, entry)| match entry {
            Entry::File(bytes) => (path, String::from_utf8_lossy_owned(bytes)),
            Entry::Link(target) => (path, format!("link to {}", target.display())),
        });
        assert_eq!(read.collect::<BTreeMap<_, _>>(), BTreeMap::from(want.map(|(name, text)| (at(name), text.to_owned()))), "{machine:?} as {privilege:?}");
        let stated = String::from_utf8(machine.exec(["find".as_ref(), folder.path().as_os_str(), "-perm".as_ref(), "604".as_ref()], &[], privilege).await?)?;
        assert_eq!(stated.lines().map(PathBuf::from).collect::<BTreeSet<_>>(), BTreeSet::from(["link", "unit"].map(at)), "{machine:?} as {privilege:?}");
    }
    Ok(())
}

#[tokio::test]
async fn a_login_reads_files_of_root_through_root_alone_and_tells_a_hidden_file_from_an_absent_one() -> Result<(), Box<dyn Error>> {
    let (_container, client) = Container::start().await?;
    let machine = Machine::from(client);
    let folder = Path::new("/etc/example files");
    let (key, link, never) = (folder.join("app.key"), folder.join("app.link"), folder.join("app.never"));
    let placed = [
        Placement { path: key.clone(), content: Content::File { bytes: b"\0\xFFkey\n".to_vec(), mode: 0o600 } },
        Placement { path: link.clone(), content: Content::Link(PathBuf::from("app.key")) },
        Placement { path: folder.join("other"), content: Content::File { bytes: Vec::new(), mode: 0o600 } },
    ];
    machine.place(placed.into(), Privilege::Root).await?;
    machine.exec([Path::new("chmod"), Path::new("700"), folder], &[], Privilege::Root).await?;
    let entry = Entry::File(b"\0\xFFkey\n".to_vec());
    assert_eq!(machine.read_folders([folder], "app.", Privilege::Root).await?, BTreeMap::from([(key.clone(), entry), (link, Entry::Link(PathBuf::from("app.key")))]));
    assert_eq!(machine.read_all([key.as_path(), &never], Privilege::Root).await?, BTreeMap::from([(key.clone(), b"\0\xFFkey\n".to_vec())]));
    assert_eq!(machine.digests([key.as_path(), &never], false, Privilege::Root).await?, BTreeMap::from([(key.clone(), Hash::hash(b"\0\xFFkey\n"))]));
    for hidden in [&key, &never] {
        assert_matches!(machine.read(hidden, Privilege::User).await, Err(MachineError::Io(denied)) if denied.kind() == ErrorKind::PermissionDenied);
    }
    machine.remove(folder, Privilege::Root).await?;
    assert_eq!(machine.read(&key, Privilege::User).await?, None);
    Ok(())
}
