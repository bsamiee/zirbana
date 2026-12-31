#![feature(array_try_map, default_field_values, deref_patterns, type_changing_struct_update)]

use core::assert_matches;
use core::error::Error;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::Path;

use aws_credential_types::provider::error::CredentialsError;
use bollard::models::Volume;
use http::StatusCode;
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::nev;
use rand::{SeedableRng, rngs::StdRng};
use rstest::rstest;
use secrecy::{ExposeSecret, SecretString};
use serde_json::{Map, Value, json};
use uuid::Uuid;
use zirbana::literal;
use zirbana::reference::{Address, Id, Segment};
use zirbana_accounts::{Answer, Provider, ProviderError};
use zirbana_accounts_tests::{Cloud, Outcome, google_key, online};
use zirbana_declarations::{Backend, Capacity, Machine, MachineConnection, machine, ssh, ssh_agent};
use zirbana_deployment::accounts::AccountError;
use zirbana_deployment::accounts::credentials::Secret;
use zirbana_deployment::continuity::ArchiveError;
use zirbana_deployment::definition::target::Apps;
use zirbana_deployment::host::Run;
use zirbana_deployment::plan::{drift, report};
use zirbana_deployment::releases::runs::Action;
use zirbana_deployment::requests::backups::BackupList;
use zirbana_deployment::requests::installation::Init;
use zirbana_deployment::requests::releases::{Destroy, Plan};
use zirbana_deployment::requests::runs::RunRequest;
use zirbana_deployment::requests::state::{Inspect, Repair, Revisions, Settle};
use zirbana_deployment::requests::telemetry::Query;
use zirbana_deployment::requests::{Operation, Request, rollouts};
use zirbana_deployment::retirement::{Difference, RemovalError, Selection};
use zirbana_deployment::state::record::{CredentialKind, CredentialRequest, Instance, Location, Pooler, Record, ShareCredentials, assign_ports, draw_credentials, draw_secrets};
use zirbana_deployment::state::volumes::Loss;
use zirbana_deployment::state::work::continuity::Data;
use zirbana_deployment::{Cancel, Context, DeploymentError, Failure, FailureClass, RecordError, RunHandle, SuggestedArguments, SuggestedCall};
use zirbana_docker::{Conflict, ConflictReason, DockerError, Owner, Resource};
use zirbana_placement::catalog::Generated;
use zirbana_project_tests::document;
use zirbana_provisioning::errors::{ChangeError, Fault, LedgerError, Pending, StepError};
use zirbana_state::{KeyFault, StateFailure};

use crate::environments::{Checkout, WithImage, runtime};
use crate::suppliers::suppliers;

// --- [MODULES] -------------------------------------------------------------------------

mod accounts;
mod aliases;
mod cleanup;
mod connections;
mod containers;
mod controllers;
mod daemons;
mod definition;
mod delivery;
mod entrances;
mod environments;
mod filesystems;
mod fixtures;
mod grants;
mod guest;
#[cfg(target_os = "linux")]
mod host;
mod names;
mod ownership;
mod plan;
mod progress;
mod provisioning;
mod releases;
mod replication;
mod restores;
mod retirement;
mod rotation;
mod state;
mod suppliers;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Checkout {
    pub(crate) fn declaring(backend: &Backend) -> Outcome<Self> { Ok(Self::of(document(backend)?)?) }

    pub(crate) fn with_suppliers(backend: &Backend, run: impl AsyncFnOnce(Self) -> Outcome) -> Outcome { supplied(suppliers(|_| ()), async || run(Self::declaring(backend)?).await) }

    pub(crate) async fn planned(&self, apps: &Apps) -> Result<report::Plan, DeploymentError> {
        self.operate("plan", async |operator| Ok(operator.plan(&operator.intended().await?, apps).await?.plan)).await
    }

    pub(crate) async fn drift(&self) -> Result<drift::Report, DeploymentError> { self.operate("drift", async |operator| operator.drift().await).await }

    pub(crate) fn local(&self) -> Result<report::Plan, DeploymentError> {
        let socket = format!("unix://{}", self.host.home.join("docker.sock").display());
        let planning = async {
            let run = Run::new("plan", self.host.started);
            Context::new(&run, &self.host, &self.document).plan_checkout().await
        };
        temp_env::with_vars([("DOCKER_CONTEXT", None), ("DOCKER_HOST", Some(socket))], || runtime()?.block_on(Box::pin(planning)))
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

// --- [SUPPLIERS]

pub(crate) fn supplied(cloud: impl Cloud + 'static, run: impl AsyncFnOnce() -> Outcome) -> Outcome {
    let logins = [
        ("AWS_ACCESS_KEY_ID", Some("trial".to_owned())),
        ("AWS_SECRET_ACCESS_KEY", Some("trial".to_owned())),
        ("AZURE_ACCESS_TOKEN", Some("token".to_owned())),
        ("AZURE_AUTHORITY_HOST", Some("login.microsoftonline.com".to_owned())),
        ("CLOUDFLARE_API_TOKEN", Some("token".to_owned())),
        ("DIGITALOCEAN_TOKEN", Some("token".to_owned())),
        ("GOOGLE_SERVICE_ACCOUNT_JSON", Some(google_key("shop")?)),
        ("HOSTINGER_API_TOKEN", Some("token".to_owned())),
        ("NEON_API_KEY", Some("token".to_owned())),
        ("SSH_AUTH_SOCK", None),
        ("SYNC_TOKEN", Some("token".to_owned())),
    ];
    temp_env::with_vars(logins, || online(WithImage(cloud), async |_| run().await))
}

pub(crate) fn server(name: &str, capacity: impl Into<Capacity>) -> Machine { machine(name, capacity).connection(MachineConnection::new().identity(ssh_agent())) }

pub(crate) fn unprivileged() -> MachineConnection { MachineConnection::new().user("deploy").identity(ssh_agent()) }

pub(crate) fn closed(name: &str) -> Machine { server(name, ssh("127.0.0.1").port(1)) }

// --- [RECORDS]

fn is_accepted(secret: Generated, text: &SecretString) -> bool {
    let is_allowed: fn(char) -> bool = match secret {
        Generated::Password | Generated::SecretAccessKey => |character| character.is_ascii_alphanumeric(),
        Generated::AccessKeyId => |character| character.is_ascii_digit() || character.is_ascii_uppercase(),
        Generated::KeyEncryptionKey => |character| character.is_ascii_alphanumeric() || matches!(character, '+' | '/' | '='),
    };
    text.expose_secret().len() >= 32 && text.expose_secret().chars().all(is_allowed)
}

fn web() -> Address { Segment::Machine(literal!(Name, "web")).into() }

fn production() -> Segment { Segment::Environment(literal!(Name, "production")) }

fn stopped(fault: Fault) -> DeploymentError { ChangeError { address: web(), request: None, fault }.into() }

fn conflict(reason: ConflictReason) -> DeploymentError { DockerError::from(Conflict { resource: Resource::Container("shop.web".to_owned()), reason }).into() }

fn held(partition: &str) -> DeploymentError { StateFailure::Held { partition: partition.to_owned(), address: None, holder: Box::new(environments::holder()) }.into() }

fn stale(selection: Selection) -> DeploymentError { RemovalError::Stale { environment: literal!(Name, "production"), difference: Difference::Observed, selection }.into() }

fn unread(source: Box<dyn Error + Send + Sync>) -> StateFailure { object_store::Error::Generic { store: "account", source }.into() }

fn answered(status: StatusCode) -> Box<dyn Error + Send + Sync> { Answer { status: Some(status), ..Answer::default() }.error(Provider::Aws, "read an object", "the store answered no object").into() }

fn made(second: i64) -> Volume { Volume { created_at: Some(Timestamp::constant(second, 0).to_string()), ..Volume::default() } }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [SECRETS]

#[test]
fn a_secret_is_drawn_once_and_never_over_a_volume_written_under_a_lost_one() -> Outcome {
    const EVERY: [Generated; 4] = [Generated::Password, Generated::AccessKeyId, Generated::SecretAccessKey, Generated::KeyEncryptionKey];
    let ledger = literal!(Name, "ledger");
    let drawn = |record: &Record, secrets, seed, volume| {
        let wanted = [CredentialRequest { instance: ledger.clone(), volume, secrets }];
        draw_secrets(record.clone(), &wanted, StdRng::seed_from_u64(seed))
    };
    let first = drawn(&Record::default(), &[Generated::Password], 1, None)?;
    let every = drawn(&first, &EVERY, 2, None)?;
    assert_matches!(drawn(&first, &EVERY, 3, Some("ledger")), Err(RecordError::Retained(reasons)) if reasons.len().get() == 1);
    let again = drawn(&every, &EVERY, 4, Some("ledger"))?;

    let texts = |record: &Record| {
        let held = record.instances.get(&ledger).map_or_default(|instance| instance.secrets.clone());
        held.into_iter().map(|(secret, text)| (secret, text.expose_secret().to_owned())).collect::<BTreeMap<_, _>>()
    };
    let (first, every) = (texts(&first), texts(&every));
    assert!(every.iter().all(|(secret, text)| is_accepted(*secret, &text.as_str().into())) && every.values().all_unique(), "{every:?}");
    assert_eq!((every.len(), first.get(&Generated::Password), texts(&again)), (4, every.get(&Generated::Password), every.clone()));
    Ok(())
}

#[test]
fn a_share_keeps_its_credential_and_data_until_its_app_asks_for_another_kind() -> Outcome {
    let (server, [blog, shop]) = (literal!(Name, "primary"), [1, 2].map(Uuid::from_u128));
    let shares = ["blog", "docs", "shop"].map(|share| (share.to_owned(), ShareCredentials::Key { id: "former".into(), secret: "former".into() }));
    let mut former = Instance { shares: shares.into(), ..Instance::default() };
    former.credentials.data = [("blog", blog), ("shop", shop)].map(|(share, data)| (share.to_owned(), data)).into();
    former.credentials.revoked = ["blog", "docs"].map(str::to_owned).into();
    let record = Record { instances: BTreeMap::from([(server.clone().into(), former)]) };
    let asked = [("blog", CredentialKind::Key), ("shop", CredentialKind::Login), ("wiki", CredentialKind::Key)];
    let mut record = draw_credentials(record, &server, asked, StdRng::seed_from_u64(1));
    let Instance { shares, credentials, .. } = record.instances.remove(&server).ok_or("the server is gone")?;

    let is_former = |share: &str| matches!(shares.get(share), Some(ShareCredentials::Key { id, .. }) if id.expose_secret() == "former");
    assert_eq!([is_former("blog"), is_former("docs"), is_former("shop")], [true, true, false]);
    assert_matches!(shares.get("shop"), Some(ShareCredentials::Login { password }) if is_accepted(Generated::Password, password));
    assert_matches!(shares.get("wiki"), Some(ShareCredentials::Key { id, secret }) if is_accepted(Generated::AccessKeyId, id) && is_accepted(Generated::SecretAccessKey, secret));
    let data = |share: &str| credentials.data.get(share).copied();
    assert_eq!((data("blog"), data("shop") == Some(shop), data("wiki").is_some()), (Some(blog), false, true), "another kind of credential opens other data");
    assert_eq!(credentials.revoked, BTreeSet::from(["docs".to_owned()]), "a login is open again once an app asks for it");
    Ok(())
}

// --- [PORTS]

#[rstest]
#[case::nobody_has_it(&[], &[], &[], [Some(1), Some(3)])]
#[case::its_own_container_has_it(&[1], &[], &[1], [Some(1), Some(3)])]
#[case::docker_refused_it(&[], &[1], &[], [Some(3), Some(4)])]
#[case::a_stranger_has_it(&[], &[], &[1, 3], [Some(4), Some(5)])]
fn a_recorded_port_moves_only_when_docker_or_a_stranger_has_it(#[case] published: &[u16], #[case] refused: &[u16], #[case] taken: &[u16], #[case] want: [Option<u16>; 2]) -> Outcome {
    let port = |number: &u16| NonZero::<u16>::try_from(*number);
    let ports = |numbers: &[u16]| numbers.iter().map(port).collect::<Result<BTreeSet<_>, _>>();
    let recorded = BTreeMap::from([("blog", port(&1)?), ("wiki", port(&2)?)]);
    let reserve = async |port: NonZero<u16>| Ok::<_, !>((!taken.contains(&port.get())).then_some(()));
    let (published, refused, candidates) = (ports(published)?, ports(refused)?, ports(&[1, 2, 3, 4, 5])?);
    let Ok((assigned, _)) = futures::executor::block_on(assign_ports(&recorded, ["blog", "shop"], &published, &refused, candidates, reserve));
    assert_eq!(["blog", "shop"].map(|slot| assigned.get(slot).copied().map(NonZero::get)), want, "the port of `wiki` stays free for it");
    Ok(())
}

#[test]
fn servers_recorded_on_one_port_part_and_a_pooler_holds_its_port_on_its_own_machine_alone() -> Outcome {
    let port = |number: u16| NonZero::<u16>::try_from(number);
    let (recorded, none) = (BTreeMap::from([("blog", port(1)?), ("shop", port(1)?)]), BTreeSet::new());
    let reserve = async |port: NonZero<u16>| Ok::<_, !>(Some(port));
    let Ok((assigned, _)) = futures::executor::block_on(assign_ports(&recorded, ["blog", "shop"], &none, &none, [port(1)?, port(2)?], reserve));
    assert_eq!(assigned, BTreeMap::from([("blog", port(1)?), ("shop", port(2)?)]));

    let poolers = [("web", 1), ("db", 2)].map(|(machine, number)| Ok::<_, Box<dyn Error>>((Location::Machine(Id::parse_name(machine)?), Pooler { port: port(number)?, is_ready: false })));
    let poolers = poolers.into_iter().collect::<Result<_, _>>()?;
    let record = Record { instances: BTreeMap::from([(literal!(Name, "ledger").into(), Instance { poolers, ..Instance::default() })]) };
    let held = ["web", "db", "api"].map(|machine| record.ports(machine.parse().ok().as_ref()).into_values().map(NonZero::get).collect_vec());
    assert_eq!(held, [vec![1], vec![2], Vec::new()]);
    Ok(())
}

// --- [FAILURES]

#[rstest]
#[case::its_time_passed(stopped(Fault::Unfinished(Pending::Expired)), FailureClass::Retry)]
#[case::its_supplier_waits_for_someone(stopped(Fault::Unfinished(Pending::Awaiting("the owner confirms the order".to_owned()))), FailureClass::Retry)]
#[case::another_run_came_first(stopped(Fault::Stale), FailureClass::Retry)]
#[case::another_holder_took_the_claim(stopped(Fault::Unrecorded(LedgerError::from(io::Error::from(StateFailure::Ended { partition: "production".to_owned() })))), FailureClass::Retry)]
#[case::the_supplier_refused(stopped(Fault::Rejected { reason: "no such size".to_owned(), waiting: None }), FailureClass::Refused)]
#[case::the_engine_lost_an_input(stopped(Fault::Unsupplied { producer: "disk:ledger".to_owned() }), FailureClass::Defect)]
#[case::nobody_knows_its_outcome(stopped(Fault::Unresolved("the supplier gave no answer".to_owned())), FailureClass::Refused)]
#[case::no_reader_of_a_sealed_file(AccountError::Unusable { target: "sealed file".to_owned(), source: StateFailure::Key(KeyFault::Excluded).into() }.into(), FailureClass::Forbidden)]
#[case::a_file_nobody_may_read(AccountError::Unusable { target: "sealed file".to_owned(), source: io::Error::from(io::ErrorKind::PermissionDenied).into() }.into(), FailureClass::Forbidden)]
#[case::no_reader_behind_a_docker_fence(
    bollard::errors::Error::IOError { err: io::Error::other(DockerError::Fenced(StateFailure::Key(KeyFault::Excluded).into())) }.into(),
    FailureClass::Forbidden
)]
#[case::a_session_has_its_name(conflict(ConflictReason::Session(Owner { home: "ann".to_owned(), session: "shop".to_owned(), engine: "1.4.2".to_owned() })), FailureClass::Retry)]
#[case::a_stranger_has_its_name(conflict(ConflictReason::Outside(None)), FailureClass::Refused)]
fn a_failure_says_whether_another_try_or_another_login_helps(#[case] failure: DeploymentError, #[case] want: FailureClass) {
    assert_eq!(failure.at(production()).during("start the services").class(), want);
}

#[rstest]
#[case::its_token_was_refused(ProviderError::sdk(Provider::Aws, "issue credentials")(CredentialsError::not_loaded("the login ended")).into(), FailureClass::Forbidden)]
#[case::its_connection_was_lost("connection reset by peer".into(), FailureClass::Unavailable)]
#[case::it_was_asked_too_often(answered(StatusCode::TOO_MANY_REQUESTS), FailureClass::Retry)]
#[case::it_failed(answered(StatusCode::INTERNAL_SERVER_ERROR), FailureClass::Unavailable)]
fn an_unread_state_says_whether_a_credential_or_time_helps_also_behind_a_fence_or_a_ledger(
    #[case] cause: Box<dyn Error + Send + Sync>,
    #[case] class: FailureClass,
    #[values(
        |source| unread(source).into(),
        |source| DockerError::Fenced(unread(source).into()).into(),
        |source| stopped(Fault::Unrecorded(io::Error::from(unread(source)).into())),
        |source| AccountError::Unissued { target: "state".to_owned(), credential: Secret::Named(literal!(VariableName, "LOGIN")), source }.into()
    )]
    failed: fn(Box<dyn Error + Send + Sync>) -> DeploymentError,
) {
    let failure = failed(cause);
    assert_eq!(failure.class(), class, "{failure}");
}

#[rstest]
#[case::one_part_waits_for_someone([Some(Pending::Stopped), Some(Pending::Awaiting("approval".to_owned()))], Some(Pending::Awaiting("approval".to_owned())))]
#[case::a_part_failed_when_the_run_stopped([Some(Pending::Stopped), None], None)]
#[case::a_part_failed_while_an_order_is_open([None, Some(Pending::Underway { until: None })], Some(Pending::Underway { until: None }))]
fn a_change_with_several_failures_is_as_unfinished_as_its_most_uncertain_part(#[case] parts: [Option<Pending>; 2], #[case] want: Option<Pending>) {
    let failures = parts.map(|part| part.map_or(DeploymentError::Unresolved("a neighbor"), |pending| stopped(Fault::Unfinished(pending))).during("start the services"));
    let failed = DeploymentError::all(failures).err();
    assert_eq!(failed.as_ref().and_then(StepError::<Address>::pending), want.as_ref());
}

#[rstest]
#[case::who_holds_the_environment(held("production").at(production()), Some("state inspect production"))]
#[case::who_holds_a_checkout(held("local"), Some("state inspect local"))]
#[case::nothing_for_the_queue_of_deliveries(held("deliveries").at(production()), None)]
#[case::nothing_for_the_queue_of_runs(held("runs"), None)]
#[case::another_plan(stopped(Fault::Stale).at(production()), Some("plan production"))]
#[case::a_repair_of_an_open_request(stopped(Fault::Open).at(production()), Some("state repair production"))]
#[case::the_archives_beside_a_failed_neighbor(
    DeploymentError::Failed(nev![DeploymentError::Unresolved("a neighbor"), ArchiveError::Missing(Box::new(Data::KeyValue(literal!(Name, "cart").into()))).into()]).at(production()),
    Some("backup list production")
)]
#[case::the_same_removal_of_workloads(stale(Selection::Workloads), Some("destroy production --workloads"))]
#[case::the_same_removal_of_data(
    stale(Selection::Obsolete { data: ["ledger", "media"].map(|name| Address::from(Segment::Volume(literal!(Name, name)))).into() }),
    Some("destroy production --delete volume:ledger --delete volume:media")
)]
fn a_failure_suggests(#[case] failure: DeploymentError, #[case] want: Option<&str>) {
    assert_eq!(failure.advice().map(|call| call.to_string()).as_deref(), want);
}

#[test]
fn a_suggested_call_is_a_call_of_the_operation_it_names() -> Outcome {
    fn called<O: Operation>(suggested: SuggestedCall) -> Outcome {
        let call = suggested.in_directory(Some(Path::new("site")));
        let Value::Object(mut encoded) = serde_json::to_value(&call)? else { return Err(call.to_string().into()) };
        let Some(Value::Object(arguments)) = encoded.remove("arguments") else { return Err(call.to_string().into()) };
        let Request { place, .. } = Request::<O>::read(arguments)?;
        assert_eq!((encoded.remove("name"), place.directory.as_deref(), call.to_string().starts_with(O::NAME)), (Some(json!(O::ID)), Some(Path::new("site")), true), "{call}");
        Ok(())
    }
    let run = RunHandle { environment: literal!(Name, "production"), id: Uuid::nil() };
    let environment = SuggestedArguments::from(run.environment.clone());
    called::<Plan>(SuggestedCall::Plan(environment.clone()))?;
    called::<Inspect>(SuggestedCall::StateInspect(environment.clone()))?;
    called::<Revisions>(SuggestedCall::StateHistory(environment.clone()))?;
    called::<Repair>(SuggestedCall::StateRepair(environment.clone()))?;
    called::<BackupList>(SuggestedCall::BackupList(environment.clone()))?;
    called::<rollouts::Progress>(SuggestedCall::ReleaseStatus(environment))?;
    called::<Destroy>(stale(Selection::Workloads).advice().ok_or("no call for a stale removal")?)?;
    called::<RunRequest<{ Action::Resume }>>(SuggestedCall::RunResume(run.clone().into()))?;
    called::<RunRequest<{ Action::Cancel }>>(SuggestedCall::RunCancel(run.into()))
}

#[test]
fn a_reply_that_failed_keeps_the_run_it_was_about() {
    let id = Uuid::from_u128(1);
    let ended = Failure { run: Some(RunHandle { environment: literal!(Name, "production"), id }), ..Failure::new(&stopped(Fault::Stale), None) };
    let failed = DeploymentError::all([DeploymentError::Recorded(Box::new(ended)), io::Error::from(io::ErrorKind::BrokenPipe).into()]).err();
    assert_eq!(failed.and_then(|error| Failure::from_error(&error, None).run).map(|run| run.id), Some(id));
}

fn refusal<Input: clap::Args + serde::de::DeserializeOwned + schemars::JsonSchema>(stated: Map<String, Value>) -> Option<String> { Request::<Input>::read(stated).err().map(|error| error.to_string()) }

#[rstest]
#[case::one_of_two(refusal::<Settle>, json!({ "environment": "production", "request": Uuid::nil() }), "`absent`: state this, or `id` in its place")]
#[case::another(refusal::<Query>, json!({ "baseline": "1f0c" }), "`deployment`: another argument needs this stated too")]
#[case::needed_by_a_nested_one(refusal::<Init>, json!({ "remote": { "host": "web.example.org", "domain": "example.org" } }), "`port`: another argument needs this stated too")]
fn arguments_in_json_are_refused_under_the_names_they_have_there(#[case] refused: fn(Map<String, Value>) -> Option<String>, #[case] stated: Value, #[case] want: &str) -> Outcome {
    assert_eq!(refused(serde_path_to_error::deserialize(stated)?).as_deref(), Some(want));
    Ok(())
}

#[test]
fn only_an_active_run_can_restart_to_join_the_docker_group() {
    let neighbor = || DeploymentError::Unresolved("a neighbor");
    let ended = || DeploymentError::Ended { command: "up", cancel: Cancel::Requested };
    let worker = || DeploymentError::Recorded(Box::new(Failure::from_error(&ended(), None)));
    let is_joining = |other, failure: DeploymentError| DeploymentError::all([other, failure.at(web()).during("start the services")]).is_err_and(|failed| failed.needs_group());
    assert!(is_joining(neighbor(), DeploymentError::Regroup));
    assert_eq!([(neighbor(), neighbor()), (ended(), DeploymentError::Regroup), (worker(), DeploymentError::Regroup)].map(|(other, failure)| is_joining(other, failure)), [false; 3]);
}

// --- [VOLUMES]

#[rstest]
#[case::the_recorded_volume(Some(7), Some(made(7)), None)]
#[case::one_made_again_under_its_name(Some(7), Some(made(8)), Some(Loss::Remade { made: Some(Timestamp::constant(8, 0)), expected: Timestamp::constant(7, 0) }))]
#[case::one_without_a_date(Some(7), Some(Volume::default()), Some(Loss::Remade { made: None, expected: Timestamp::constant(7, 0) }))]
#[case::none_after_its_creation(Some(7), None, Some(Loss::Gone))]
#[case::one_seen_for_the_first_time(None, Some(made(7)), None)]
fn a_volume_is_the_recorded_one_by_its_creation(#[case] created: Option<i64>, #[case] observed: Option<Volume>, #[case] want: Option<Loss>) {
    assert_eq!(Loss::of(created.map(|second| Timestamp::constant(second, 0)), observed.as_ref()), want);
}
