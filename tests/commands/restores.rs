use core::assert_matches;
use core::num::NonZero;

use http::StatusCode;
use serde_json::json;
use sysexits::ExitCode;
use uuid::Uuid;
use zirbana::decoding::read;
use zirbana::literal;
use zirbana::reference::{Address, Origin};
use zirbana_accounts::{Identity, ObjectReference};
use zirbana_accounts_tests::{Cloud, Outcome, Shelf, online, reply};
use zirbana_declarations::{Process, ResourceKind, app, backend, digitalocean, environment, instance, machine, node, postgres, ssh};
use zirbana_deployment::continuity::recovery::RestoreResult;
use zirbana_deployment::requests::backups::RestorePlan;
use zirbana_deployment::state::Snapshot;
use zirbana_deployment::state::work::Supplied;
use zirbana_deployment::state::work::servers::{HostedDetails, HostedServer, ReplacementStage};
use zirbana_project_tests::document;
use zirbana_provisioning::record::{Record, Request};

use super::{Invocation, Project, Variant, WITHIN};

// --- [FIXTURES] ------------------------------------------------------------------------

const OWNER: Uuid = Uuid::from_u128(1);
const SERVER: Uuid = Uuid::max();

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
#[cfg_attr(target_os = "macos", ignore = "macOS trusts the authorities of its keychain alone")]
fn a_hosted_restore_reuses_its_order_and_is_given_up_with_the_original_in_service() -> Outcome {
    let web = app("web", node("./web")).resources("db", postgres()).processes("web", Process::new().entry(["node", "server.ts"]));
    let rows = instance(ResourceKind::Postgres, "rows").serves(&web).hosted(digitalocean::postgres("nyc3", "db-s-2vcpu-4gb"));
    let declared = backend("tools").apps(web).environments(environment("production").machines(machine("web", ssh("127.0.0.1").port(1))).instances(rows));
    let project = Project::declaring(&declared)?;
    let provider = document(&declared)?.environments.iter().flat_map(|environment| &environment.instances).find_map(|instance| instance.hosted.clone()).ok_or("no hosted server is declared")?;
    let major = const { NonZero::new(18).unwrap() };
    let serving = HostedServer { instance: literal!(Name, "rows").into(), resource: "db-rows".to_owned(), provider, major, consumers: [].into(), origin: Origin::Create, .. };
    let source = ObjectReference { kind: "database server".into(), identity: Identity { id: SERVER.to_string(), immutable: SERVER.to_string() }, owner: Some(OWNER), account: None, scope: None };
    let [runtime, order] = ["instance:rows/runtime", "instance:rows/backup"].try_map(str::parse::<Address>)?;

    let servers = Shelf::digitalocean(|objects| {
        let connection = json!({ "host": "127.0.0.1", "port": 1, "user": "doadmin", "password": "trial", "database": "defaultdb" });
        objects.publish("databases", &json!({ "region": "nyc3", "status": "online", "version": "18", "rules": [], "connection": connection }));
        objects.stock(&format!("databases/{SERVER}"), &json!({ "tags": [format!("owning-request:{OWNER}")] }));
        objects.stock(&format!("databases/{SERVER}/backups/1"), &json!({ "created_at": "2026-12-24T03:00:00Z", "size_gigabytes": 1.5 }));
    });
    let restricted = servers.answering(usize::MAX, |request| request.uri().path().ends_with("/ca").then(|| reply(StatusCode::FORBIDDEN, "{}")));
    online(restricted.in_real_time(), async |internet| {
        let recorded = Request::completed(serving, Supplied { object: source.clone(), origin: Origin::Create, details: HostedDetails { .. } });
        project.update_state("production", |state| state.place(&runtime, recorded)).await?;
        let store = project.store("production")?;
        let state = async || store.read(&literal!(Name, "production")).await;
        let preparing = |state: &Snapshot| match state.record(&order).and_then(Record::stage) {
            Some(ReplacementStage::Preparing(replacement)) => Ok(replacement),
            stage => Err(format!("the replacement has no administrator yet: {stage:?}")),
        };
        let run = async |arguments: &[&str], status: ExitCode, writes: usize| {
            let output = project.engine(arguments).env("DIGITALOCEAN_TOKEN", "token").within(WITHIN).await?;
            let ended = (ExitCode::try_from(output.status)?, internet.written());
            (ended == (status, writes)).ok_or_else(|| format!("{status:?} after {writes} writes is expected of {arguments:?}: {ended:?}, {output:?}"))?;
            Outcome::Ok(output.stdout)
        };
        let restore = async |arguments: &[&str], status, writes| run(&[&["backup", "restore", "production", "rows", "--json"], arguments].concat(), status, writes).await;

        let RestorePlan::HostedBackups(listed) = read(&restore(&[], ExitCode::Ok, 0).await?)? else { return Err("the command lists no backups".into()) };
        let [backup] = listed.backups.as_slice() else { return Err(format!("expected one backup in {listed:?}").into()) };
        restore(&[&backup.id, "--out", "restore.json"], ExitCode::Ok, 0).await?;
        restore(&["2026-12-23T03:00:00Z", "--apply"], ExitCode::DataErr, 0).await?;

        restore(&[&backup.id, "--apply"], ExitCode::NoPerm, 2).await?;
        let pending = state().await?;
        let replacement = preparing(&pending)?;
        assert_ne!(replacement.identity, source.identity);
        assert_eq!(pending.object(&runtime), Some(&source), "apps stay on the original until somebody can administer the replacement");
        run(&["apply", "--plan", "restore.json", "--json"], ExitCode::NoPerm, 1).await?;
        let retried = state().await?;
        assert_eq!((retried.object(&runtime), &preparing(&retried)?), (Some(&source), &replacement), "the order goes on, with the password of its administrator alone");

        restore(&["--at", "2026-12-24T03:00:00Z", "--apply"], ExitCode::DataErr, 0).await?;
        restore(&["--withdraw"], ExitCode::Ok, 0).await?;
        assert_eq!(preparing(&state().await?)?, replacement, "a preview gives nothing up");
        let withdrawn = read::<Variant<RestoreResult>>(&restore(&["--withdraw", "--apply"], ExitCode::Ok, 1).await?)?.value;
        assert_matches!(&withdrawn, RestoreResult::Withdrawn { server, .. } if *server == source.identity.id, "the server the service stays on: {withdrawn:?}");
        let ended = state().await?;
        assert_eq!((ended.record(&order).and_then(Record::open), ended.object(&runtime)), (None, Some(&source)), "the replacement alone goes");
        restore(&["--withdraw", "--apply"], ExitCode::DataErr, 0).await.map(drop)
    })
}
