use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use std::path::Path;
use std::process::Output;

use russh::keys::ssh_key::LineEnding;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::process::Command;
use zirbana::daemon::BACKUP;
use zirbana::names::Name;
use zirbana::project::Project;
use zirbana_deployment::host::SYSTEM;
use zirbana_deployment::machines::daemons::{manager, service, service_prefix};
use zirbana_deployment::ownership;
use zirbana_machine::Machine;
use zirbana_placement::resources::resolved;
use zirbana_placement::services::NativeNames;
use zirbana_service_manager::supervision::{Period, Scope};
use zirbana_service_manager::{Schedule, Service, ServiceId, Timing};
use zirbana_ssh::authentication::Auth;
use zirbana_ssh_tests::Container;

use crate::support::{home, unique};

// --- [FIXTURES] ------------------------------------------------------------------------

fn listed(text: &str, change: &str) -> Option<String> {
    let lines = text.split_inclusive('\n').skip_while(|line| !line.starts_with(change)).enumerate();
    let block = lines.take_while(|(index, line)| *index == 0 || line.starts_with(' ')).map(|(_, line)| line).collect::<String>();
    (!block.is_empty()).then_some(block)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_review_and_a_status_read_the_units_of_a_host_by_the_names_an_apply_gives_them() -> Result<(), Box<dyn Error>> {
    let ((container, client), folder, checkout) = (Container::start().await?, home()?, TempDir::new_in(env!("CARGO_TARGET_TMPDIR"))?);
    let Auth::Key(login) = &container.options.auth else { return Err("the container takes a key".into()) };
    let (backend, environment) = (Name::try_new(unique("daemons"))?, Name::try_new("production")?);
    let daemon = |name: &str, seconds: &str| json!({ "id": format!("daemon:{name}"), "command": ["sleep", seconds], "scope": "system" });
    let definition = |daemons: &[Value]| {
        let capacity = json!({ "ssh": { "host": "127.0.0.1", "port": container.options.port, "user": "trial" } });
        let machine = json!({ "id": "machine:web", "capacity": capacity, "connection": { "host": { "hostKey": container.host_key.to_openssh()? } } });
        let environments = json!([{ "id": format!("environment:{environment}"), "machines": [machine], "daemons": daemons }]);
        Ok::<_, Box<dyn Error>>(json!({ "schema": env!("CARGO_PKG_VERSION"), "backend": backend, "environments": environments }))
    };
    let run = async |arguments: &[&str]| -> Result<String, Box<dyn Error>> {
        let mut command = Command::new(env!("CARGO_BIN_EXE_zirbana"));
        command.env_clear().envs(std::env::var_os("PATH").map(|path| ("PATH", path))).env("HOME", folder.path());
        command.env("ZIRBANA_MACHINE_WEB_KEY", login.to_openssh(LineEnding::LF)?.as_str()).current_dir(checkout.path());
        let Output { stdout, stderr, .. } = command.args(arguments).output().await?;
        Ok(format!("{}{}", String::from_utf8(stdout)?, String::from_utf8(stderr)?))
    };
    let planned = async |daemons: &[Value]| {
        fs_err::write(checkout.path().join("backend.ts"), format!("export default {};\n", definition(daemons)?))?;
        run(&["plan", environment.as_ref()]).await
    };

    let absent = planned(&[daemon("agent", "600")]).await?;
    assert!(listed(&absent, "create daemon:agent, as it does not exist").is_some_and(|change| change.contains("interruption: none")), "{absent}");

    let machine = Machine::from(client);
    let services = manager(machine.clone(), &machine.home().await?);
    let prefix = service_prefix(&ownership::project(&backend, &environment));
    let document = json!({ "schema": env!("CARGO_PKG_VERSION"), "backend": backend, "local": { "daemons": [daemon("agent", "600"), daemon("former", "600")] } });
    let project = Project::from_json(&serde_json::to_vec(&document)?)?;
    let installed = resolved(project.document(), SYSTEM, &NativeNames::default()).map_err(|refusals| refusals.first().to_string())?.daemons;
    let installed = installed.iter().map(|stated| Service { program: "/usr/bin/sleep".to_owned(), ..service(&prefix, stated, &services.home, Path::new("/")) });
    let daily = Schedule { timing: Timing::Interval(Period::from_mins(24 * 60).ok_or("a day has slots")?), within: Duration::from_mins(5) };
    let archive = Service { id: ServiceId::new(format!("{prefix}{BACKUP}"), Scope::System), program: "/usr/bin/true".to_owned(), schedule: Some(daily), .. };
    services.reconcile(&prefix, &installed.chain([archive]).collect::<Vec<_>>(), NonZero::<usize>::MIN).await.map_err(|failures| failures.first().to_string())?;

    let held = planned(&[daemon("agent", "600")]).await?;
    let agent = listed(&held, "update daemon:agent, as nothing records it here").ok_or_else(|| held.clone())?;
    assert!(!agent.contains("differs") && agent.contains("interruption: none"), "a unit that is as declared needs its record alone: {agent}");
    let former = listed(&held, "remove daemon:former, as nothing declares it").ok_or_else(|| held.clone())?;
    assert!(former.contains("interruption: service"), "{former}");
    assert!(listed(&held, "remove machine:web/daemon:backup, as nothing declares it").is_some(), "no database asks for the timer: {held}");
    for (named, is_installed) in [("daemon:agent", true), ("daemon:backup", true), ("daemon:absent", false)] {
        let status = run(&["daemon", "status", named, environment.as_ref()]).await?;
        assert_eq!(status.contains("  web · system · systemd · "), is_installed, "{status}");
    }

    let changed = planned(&[daemon("agent", "700"), daemon("former", "600")]).await?;
    let edited = listed(&changed, "update daemon:agent, as nothing records it here").ok_or_else(|| changed.clone())?;
    let digest = container.exec(&["sha256sum", "/usr/bin/sleep"])?;
    let program = format!("  installed: {}\n", digest.split_whitespace().next().unwrap_or_default());
    assert!(["  differs:\n    ExecStart\n", "  process: running\n", "  interruption: service", &program].iter().all(|line| edited.contains(line)), "{edited}");
    Ok(())
}
