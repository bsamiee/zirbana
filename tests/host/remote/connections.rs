use core::assert_matches;
use core::error::Error;
use core::net::Ipv4Addr;

use itertools::Itertools;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use rstest::rstest;
use russh::keys::ssh_key::LineEnding;
use russh::keys::{Algorithm, PrivateKey};
use rustix::process::{Pid, Signal, kill_process};
use serde::Deserialize;
use serde_json::{Value, json};
use sysexits::ExitCode;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::time::timeout;
use zirbana::decoding::read;
use zirbana::literal;
use zirbana::reference::Address;
use zirbana_deployment::changes::comparison::{Field, Reading};
use zirbana_deployment::definition::disclosure::Disclose;
use zirbana_deployment::plan::drift::Report;
use zirbana_deployment::rotation::Rotated;
use zirbana_provisioning::graph::Graph;

use crate::support::machine::{Machine, WITHIN, answering, app, field, internet, with};
use crate::support::succeeded;

// --- [FIXTURES] ------------------------------------------------------------------------

fn another_address(machine: &Machine, name: &str) -> Result<Value, Box<dyn Error>> {
    let stated = machine.named(name);
    let port = stated.pointer("/capacity/ssh/port").and_then(Value::as_u64).ok_or("the fixture has no SSH port")?;
    fs_err::write(machine.path("sshd/private.conf"), format!("ListenAddress {}:{port}\n", machine.private))?;
    Ok(with(stated, &json!({ "capacity": { "ssh": { "host": machine.private, "port": port } } })))
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [DRIFT]

#[tokio::test]
async fn an_unapplied_file_edit_keeps_the_installed_mode_as_the_drift_baseline() -> Result<(), Box<dyn Error>> {
    #[derive(Deserialize)]
    struct Plan {
        changes: Graph<Address, Value>,
        drift: Report,
    }

    let machine = Machine::start("upkeep").await?;
    let runtime = "machine:web/runtime".parse::<Address>()?;
    let path = "/etc/banner";
    let declare = |mode: u16, content: &str| {
        let settings = json!({ "upkeep": { "files": { (path): { "content": content, "mode": format!("{mode:04o}") } } } });
        machine.define(&json!([]), &json!({ "machines": [with(machine.named("machine:web"), &settings)] }))
    };
    let (installed, requested, outside) = (0o640, 0o600, 0o644);
    let replacement = "Closed";
    declare(installed, "Welcome")?;
    machine.converge().await?;
    let state = machine.state().await?.disclosed();
    let applied = state.record(&runtime).and_then(|record| record.current.as_ref()?.work.pointer("/upkeep/files"));
    declare(requested, replacement)?;
    let Plan { changes, drift: edited } = Plan::deserialize(machine.plan().await?)?;
    let planned = changes.iter().find(|change| change.address == runtime).and_then(|change| change.work.pointer("/upkeep/files"));
    let visible = |mode: u16| json!({ (path): { "mode": format!("{mode:04o}") } });
    assert_eq!((applied, planned), (Some(&visible(installed)), Some(&visible(requested))));
    machine.exec(&["sh", "-c", r#"printf '%s' "$1" > "$2" && chmod "$3" "$2""#, "sh", replacement, path, &format!("{outside:o}")])?;
    let changed = machine.drift().await?;
    let contents = format!("upkeep.files.{path}.content");
    let before = field(&edited, &runtime, &contents).ok_or("missing file content comparison in the plan")?;
    let after = field(&changed, &runtime, &contents).ok_or("missing file content comparison after a host edit")?;
    assert_eq!((before.is_drifted(), &before.observed, after.is_drifted(), &after.observed), (false, &before.recorded, true, &before.declared));
    machine.define(&json!([]), &json!({}))?;
    let withdrawn = machine.drift().await?;
    machine.converge().await?;
    let released = machine.drift().await?;
    let name = format!("upkeep.files.{path}.mode");
    let [installed, requested, outside] = [installed, requested, outside].map(|mode| Reading::from(json!(format!("{mode:04o}"))));
    let modes = [&edited, &changed, &withdrawn, &released].map(|report| field(report, &runtime, &name).map(|field| (field.is_drifted(), &field.declared, &field.recorded, &field.observed)));
    assert_eq!(modes, [Some((false, &requested, &installed, &installed)), Some((true, &requested, &installed, &outside)), Some((true, &Reading::Absent, &installed, &outside)), None,],);
    Ok(())
}

#[tokio::test]
async fn restoring_a_withdrawn_kernel_profile_causes_drift_until_the_next_apply() -> Result<(), Box<dyn Error>> {
    let machine = Machine::start("sysctls").await?;
    let runtime = "machine:web/runtime".parse::<Address>()?;
    let hostname = machine.exec(&["cat", "/proc/sys/kernel/hostname"])?;
    let settings = json!({ "upkeep": { "sysctls": { "kernel.hostname": hostname } } });
    machine.define(&json!([]), &json!({ "machines": [with(machine.named("machine:web"), &settings)] }))?;
    machine.converge().await?;
    let entry = format!("kernel.hostname = {hostname}");
    let profile = machine.exec(&["grep", "-rlFx", &entry, "/etc/sysctl.d"])?;
    machine.define(&json!([]), &json!({}))?;
    machine.converge().await?;
    machine.exec(&["mkdir", &profile])?;
    let failed = timeout(WITHIN, machine.engine(&["drift", "--json", "production"]).envs(internet()).output()).await??;
    let unknown: Report = read(&failed.stdout)?;
    assert_matches!(
        (ExitCode::try_from(failed.status), unknown.is_drifted(), unknown.unread.as_slice()),
        (Ok(ExitCode::Unavailable), false, [unread]) if unread.address.as_ref() == Some(&runtime)
    );
    machine.exec(&["sh", "-c", r#"rmdir "$1" && printf '%s\n' "$2" > "$1""#, "sh", &profile, &entry])?;
    let report = machine.drift().await?;
    let difference = field(&report, &runtime, "upkeep.sysctlProfile");
    assert_matches!(difference, Some(Field { declared: Reading::Absent, recorded: Reading::Absent, observed: Reading::Value(_), .. }));
    machine.converge().await?;
    machine.exec(&["test", "!", "-e", &profile])?;
    Ok(())
}

// --- [SSH]

#[rstest]
#[case::same_endpoint(|machine: &Machine, name: &str| Ok(with(machine.named(name), &json!({ "connection": {} }))))]
#[case::pinned_host_key(another_address)]
#[tokio::test]
async fn rotation_preserves_the_login_of_a_declared_alias_before_its_first_enrollment(#[case] alias: impl FnOnce(&Machine, &str) -> Result<Value, Box<dyn Error>>) -> Result<(), Box<dyn Error>> {
    let machine = Machine::start("sharing").await?;
    let (web, edge) = ("machine:web", "machine:edge");
    let other = alias(&machine, edge)?;
    machine.use_authorized_keys()?;
    machine.define(&json!([]), &json!({}))?;
    machine.converge().await?;
    machine.define(&json!([]), &json!({ "machines": [machine.named(web), other] }))?;
    let rotated = timeout(WITHIN, machine.engine(&["rotate", "production", "--apply", web, "--json"]).output()).await??;
    let receipt: Rotated = read(&rotated.stdout)?;
    let refused = receipt.unsupported.keys().exactly_one().map_err(|_| receipt.to_string())?;
    assert_eq!((ExitCode::try_from(rotated.status), refused), (Ok(ExitCode::DataErr), &web.parse::<Address>()?), "{receipt}");
    succeeded(timeout(WITHIN, machine.engine(&["state", "adopt", "production", edge]).output()).await??)?;
    Ok(())
}

#[tokio::test]
async fn a_recorded_host_key_holds_until_known_hosts_revokes_it_and_states_the_next_one() -> Result<(), Box<dyn Error>> {
    let machine = Machine::start("revoked").await?;
    let apps = json!([app("web", &json!({}), &json!({ "serve": answering("first") }))]);
    machine.define(&apps, &json!({ "machines": [with(machine.named("machine:web"), &json!({ "connection": {} }))] }))?;
    let (served, known) = (machine.path("sshd/host"), machine.path("home/.ssh/known_hosts"));
    let (former, next) = (PrivateKey::read_openssh_file(&served)?, PrivateKey::random(&mut UnwrapErr(SysRng), Algorithm::Ed25519)?);
    let [first, second] = [former.public_key().to_openssh()?, next.public_key().to_openssh()?];
    fs_err::create_dir(machine.path("home/.ssh"))?;
    let steps = [
        ("the first key", &former, String::new(), (true, &first)),
        ("a revoked key", &former, format!("@revoked * {first}\n"), (false, &first)),
        ("another key that is known", &next, format!("* {second}\n"), (false, &first)),
        ("another key that nothing states", &next, format!("@revoked * {first}\n"), (false, &first)),
        ("the key stated after a revocation", &next, format!("@revoked * {first}\n* {second}\n"), (true, &second)),
    ];
    for (case, key, lines, (is_accepted, recorded)) in steps {
        key.write_openssh_file(&served, LineEnding::LF)?;
        machine.exec(&["sh", "-c", "systemctl reset-failed ssh.service && systemctl restart ssh.service"])?;
        fs_err::write(&known, lines)?;
        let ended = timeout(WITHIN, machine.engine(&["state", "adopt", "production", "machine:web"]).output()).await??;
        let state = machine.state().await?;
        assert_eq!((ended.status.success(), state.hosts.get(&literal!(Name, "web"))), (is_accepted, Some(recorded)), "{case}: {}", String::from_utf8_lossy(&ended.stderr));
    }
    Ok(())
}

#[tokio::test]
async fn an_interrupted_run_ends_its_remote_commands_before_it_exits() -> Result<(), Box<dyn Error>> {
    let machine = Machine::start("goodbye").await?;
    machine.define(&json!([app("web", &json!({}), &json!({ "serve": answering("first") }))]), &json!({}))?;
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let address = listener.local_addr()?;
    let script = format!(
        "cat > /usr/local/bin/ip <<'END'
#!/bin/bash
exec 3<>/dev/tcp/{}/{}
trap 'echo >&3; read -r release <&3; touch /run/ended; exit' TERM
echo >&3
read -r input <&3
END
chmod +x /usr/local/bin/ip",
        address.ip(),
        address.port()
    );
    machine.exec(&["sh", "-c", &script])?;
    let mut planning = machine.engine(&["plan", "production"]).spawn()?;
    let pid = planning.id().and_then(|id| Pid::from_raw(id.cast_signed())).ok_or("the engine has no process ID")?;
    let (mut command, _) = timeout(WITHIN, listener.accept()).await??;
    timeout(WITHIN, command.read_u8()).await??;
    kill_process(pid, Signal::INT)?;
    timeout(WITHIN, command.read_u8()).await??;
    assert_eq!(planning.try_wait()?, None, "the engine exited while its remote command was handling TERM");
    command.shutdown().await?;
    let stopped = timeout(WITHIN, planning.wait_with_output()).await??;
    machine.exec(&["test", "-e", "/run/ended"])?;
    assert_eq!(ExitCode::try_from(stopped.status), Ok(ExitCode::TempFail), "{stopped:?}");
    Ok(())
}
