use core::assert_matches;
use core::error::Error;
use core::future::{pending, ready};
use core::iter::{self, repeat_with};
use core::net::{Ipv4Addr, SocketAddr};
use core::{num::NonZero, time::Duration};
use std::path::Path;
use std::sync::mpsc;

use futures::{StreamExt, future::join_all};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::runtime::Builder;
use tokio::sync::{Notify, oneshot};
use tokio::task::spawn_blocking;
use tokio::time::timeout;
use zirbana_machine::commands::shell;
use zirbana_machine::facts::network::{Interface, Route};
use zirbana_machine::files::Content;
use zirbana_machine::{Machine, MachineError, Privilege, ShellSession};
use zirbana_ssh::{Client, ClientConfig};
use zirbana_terminal::process::ExitStatus;

use super::start;

// --- [VALUES] --------------------------------------------------------------------------

const DEADLINE: Duration = Duration::from_secs(30);

// --- [TESTS] ---------------------------------------------------------------------------

// --- [REACH]

#[tokio::test]
async fn a_host_is_reached_at_its_loopback_and_leaves_through_an_interface_with_its_address() -> Result<(), Box<dyn Error>> {
    let (_container, machine) = start().await?;
    let mut greeting = [0; 4];
    let [open, closed] = [22, 9].map(|port| SocketAddr::from((Ipv4Addr::LOCALHOST, port)));
    let silent = machine.unreachable(&[open, closed].into(), Duration::from_secs(30)).await?;
    assert_matches!(
        silent.into_iter().collect::<Vec<_>>().as_slice(),
        [(endpoint, MachineError::Connection(refusal))] if *endpoint == closed && refusal.is_channel_refused(),
        "nothing listens on the port"
    );

    let forward = machine.forward(("localhost".to_owned(), 22)).await?;
    for turn in ["over the present connection", "over the one that follows it"] {
        TcpStream::connect(forward.address).await?.read_exact(&mut greeting).await?;
        assert_eq!(&greeting, b"SSH-", "a local address that leads to the host {turn}");
        machine.client().ok_or("the machine is reached over SSH")?.disconnect().await;
    }
    let machine = machine.current().await?;

    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let exposure = machine.expose(listener.local_addr()?).await?;
    let script = format!("cat < /dev/tcp/{}/{}", exposure.address.ip(), exposure.address.port());
    let answering = async {
        let (mut stream, _) = listener.accept().await?;
        stream.write_all(b"ready").await?;
        stream.shutdown().await
    };
    let (read, answered) = tokio::join!(machine.exec(["bash", "-c", &script]), answering);
    answered?;
    assert_eq!(read?, b"ready", "the host reaches a port of this computer");

    machine.ensure_program("ip", "iproute2", Duration::from_mins(2)).await?;
    let (route, interfaces) = tokio::join!(Route::to(&machine, Ipv4Addr::new(192, 0, 2, 1).into()), Interface::observe(&machine));
    let (route, interfaces) = (route?, interfaces?);
    let sources = interfaces.iter().filter(|interface| interface.name == route.interface).flat_map(Interface::routable_addresses).collect::<Vec<_>>();
    assert!(route.gateway.is_some() && route.source.is_some_and(|source| sources.contains(&source)), "{route:?} through {interfaces:?}");
    Ok(())
}

#[tokio::test]
async fn a_dropped_command_ends_there_with_every_process_it_started() -> Result<(), Box<dyn Error>> {
    let (_container, machine) = start().await?;
    machine.exec(["mkfifo", "open"]).await?;
    let command = shell("exec 9>open; sleep 60 & echo started >&9; wait");
    for privilege in [Privilege::User, Privilege::Root] {
        let (runner, mut open) = (machine.with_privilege(privilege), machine.lines(["cat", "open"]).await?);
        tokio::select! {
            ended = runner.run(&command) => return Err(format!("the command ended by itself: {ended:?}").into()),
            started = open.next() => assert_eq!(started.transpose()?.as_deref(), Some(b"started".as_slice())),
        }
        assert_matches!(timeout(DEADLINE, open.next()).await?, None, "a process of {privilege:?} still holds what it opened");
    }
    Ok(())
}

// --- [LOCKS]

#[tokio::test]
async fn one_worker_at_a_time_holds_a_lock_across_connections_users_and_programs() -> Result<(), Box<dyn Error>> {
    const ADD: &str = r#"read -r count <"$1"; sleep 0.05; echo "$((count + 1))" >"$1""#;
    const GUARDED: &str = r#"case $(uname -s) in Darwin) exec lockf -k "$@";; *) exec flock -- "$@";; esac"#;
    let (container, first) = start().await?;
    let (here, second, home) = (Machine::LOCAL, Machine::from(container.connect().await?), TempDir::new()?);
    let [first_root, second_root] = [&first, &second].map(Machine::root);
    let remote = [(&first, &first), (&first_root, &first), (&second, &second), (&second_root, &second)];
    for (folder, callers) in [(home.path(), [(&here, &here); 4]), (Path::new("/home/trial"), remote)] {
        let (lock, count, [(machine, _), ..]) = (folder.join("locks/host"), folder.join("count"), callers);
        machine.while_locked(&lock, machine.place([(count.as_path(), Content::file(b"0\n", 0o644))])).await??;
        let add = shell(ADD).args([&count]);
        let ours = callers.map(|(holder, worker)| holder.while_locked(&lock, worker.exec(&add)));
        let guarded = shell(GUARDED).args(iter::once(lock.clone().into_os_string()).chain(add.clone()));
        let theirs = repeat_with(|| machine.exec(&guarded)).take(4);
        let (ours, theirs) = timeout(DEADLINE, Box::pin(async { tokio::join!(join_all(ours), join_all(theirs)) })).await?;
        ours.into_iter().map(Result::flatten).chain(theirs).try_for_each(|added| added.map(drop))?;
        assert_eq!(machine.read(&count).await?.as_deref(), Some(b"8\n".as_slice()), "two held {} at once", lock.display());
    }
    Ok(())
}

#[tokio::test]
async fn a_lock_returns_when_its_holder_breaks_off_leaves_or_falls_silent_and_no_work_runs_without_it() -> Result<(), Box<dyn Error>> {
    const SEVER: &str = r#"
        for process in /proc/[0-9]*; do
            test "$process/fd/9" -ef "$1" || continue
            parent=$(sed -n 's/^PPid:[[:space:]]*//p' "$process/status")
            case $(cat "/proc/$parent/comm") in sshd*) kill -KILL "$parent";; esac
        done"#;
    let (container, machine) = start().await?;
    let (lock, holder) = (Path::new("locks/host"), Machine::from(container.connect().await?));
    let next = async || timeout(DEADLINE, machine.while_locked(lock, ready(Ok::<_, MachineError>(())))).await;
    let severed = async {
        machine.root().exec(shell(SEVER).args(["/home/trial/locks/host"])).await?;
        pending::<Result<(), MachineError>>().await
    };
    let lost = timeout(DEADLINE, holder.while_locked(lock, severed)).await?;
    assert_matches!(lost, Err(failure) if failure.is_connection_lost());
    next().await???;

    let entered = Notify::new();
    let endless = async {
        entered.notify_one();
        pending::<Result<(), MachineError>>().await
    };
    tokio::select! {
        ended = machine.while_locked(lock, endless) => return Err(format!("the work ended: {ended:?}").into()),
        () = entered.notified() => (),
    }
    next().await???;

    let config = ClientConfig { keepalive: Some(Duration::from_secs(1)), unanswered: NonZero::<u32>::MIN, ..container.options.clone() };
    let ((entered, holding), (resume, resumed)) = (oneshot::channel(), mpsc::channel::<()>());
    let silent = spawn_blocking(move || {
        Builder::new_current_thread().enable_all().build()?.block_on(async {
            let computing = async {
                _ = entered.send(());
                _ = resumed.recv();
                Ok(())
            };
            Machine::from(Client::open(config).await?).while_locked(lock, computing).await.flatten()
        })
    });
    holding.await?;
    next().await???;
    drop(resume);
    assert_matches!(silent.await?, Err(_), "it worked on without its lock and was not told");

    let unheld = machine.while_locked(Path::new("/etc/hostname/lock"), ready(Ok::<_, MachineError>(()))).await;
    assert_matches!(unheld, Err(MachineError::Command { .. }), "the work ran without its lock");
    Ok(())
}

#[tokio::test]
async fn a_shell_runs_one_command_after_the_other_with_what_its_wrapper_opened_and_none_once_it_is_gone() -> Result<(), Box<dyn Error>> {
    const OPEN: &str = r#"exec 9<>"$1"; shift; exec "$@""#;
    const WRITE: &str = r#"printf %s "$1" >&9"#;
    const KILL: &str = r#"for process in /proc/[0-9]*; do test ! "$process/fd/9" -ef "$1" || kill -KILL "${process#/proc/}"; done"#;
    let (_container, remote) = start().await?;
    let (home, file, large) = (TempDir::new()?, Path::new("/home/trial/opened"), "x".repeat(200_000));
    for (machine, file) in [(&Machine::LOCAL, home.path().join("opened")), (&remote, file.to_owned())] {
        let writing = async |session: ShellSession| {
            session.exec(shell(WRITE).args(["first"])).await?;
            let refused = session.exec(shell("echo reason >&2; exit 3")).await;
            session.exec(shell(WRITE).args([&large])).await?;
            Ok::<_, MachineError>((refused, session.exec(shell(r#"cat -- "$1""#).args([&file])).await?))
        };
        let (refused, read) = timeout(DEADLINE, machine.with_shell(shell(OPEN).args([&file]), writing)).await???;
        assert_matches!(refused, Err(MachineError::Command { source, .. }) if (source.status, source.diagnostic.as_str()) == (ExitStatus::Exited(3), "reason"));
        assert_eq!(read, format!("first{large}").into_bytes(), "{}", file.display());
    }
    let late = async |session: ShellSession| {
        remote.root().exec(shell(KILL).args([file])).await?;
        session.exec(shell(WRITE).args(["late"])).await
    };
    let lost = timeout(DEADLINE, remote.with_shell(shell(OPEN).args([file]), late)).await?.flatten();
    assert_eq!((lost.is_err(), remote.read(file).await?), (true, Some(format!("first{large}").into_bytes())), "{lost:?}");
    Ok(())
}
