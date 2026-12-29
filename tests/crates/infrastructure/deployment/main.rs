#![feature(default_field_values, error_reporter, nonpoison_mutex, sync_nonpoison)]

use core::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use core::num::{NonZero, TryFromIntError};
use core::{assert_matches, error::Error};
use std::collections::{BTreeMap, BTreeSet};
use std::{io, net::TcpListener};

use aws_credential_types::provider::error::CredentialsError;
use bollard::models::Volume;
use jiff::Timestamp;
use proptest::array::{uniform2, uniform4};
use proptest::collection::{btree_map, btree_set};
use proptest::prelude::{ProptestConfig, Strategy, any, prop_assert, prop_assert_eq, prop_oneof};
use proptest::sample::{Index, select, subsequence};
use proptest::{option, property_test};
use rand::{SeedableRng, rngs::StdRng};
use rstest::rstest;
use secrecy::{ExposeSecret, SecretString};
use serde_json::json;
use zirbana::diagnostics::SourcePosition;
use zirbana::errors::{InvalidValue, Site};
use zirbana::reference::{Address, Segment};
use zirbana::{decoding::read, literal, names::Name, project::Document};
use zirbana_accounts::{Provider, ProviderError};
use zirbana_deployment::accounts::{AccountError, credentials::Secret};
use zirbana_deployment::record::{CredentialKind, CredentialRequest, Instance, Loss, Record, Retained, ShareCredentials, assign_ports, draw_credentials, draw_secrets};
use zirbana_deployment::requests::{self, SuggestedCall, releases::Destroy};
use zirbana_deployment::retirement::{Difference, RemovalError, Selection};
use zirbana_deployment::runs::RunHandle;
use zirbana_deployment::{Cancel, DefinitionError, DeploymentError, FailureClass, RecordError, site_configuration};
use zirbana_docker::{DockerError, containers::ports};
use zirbana_placement::catalog::Generated;
use zirbana_provisioning::execution::{ChangeError, Fault, Pending};
use zirbana_state::{KeyFault, StateFailure};

// --- [MODULES] -------------------------------------------------------------------------

mod accounts;
mod edits;
mod environments;
mod guest;
mod ownership;
mod peering;
mod provisioning;
mod releases;
mod retirement;

// --- [VALUES] --------------------------------------------------------------------------

const CREATED: Timestamp = Timestamp::constant(1_795_592_607, 0);

const REMADE: Timestamp = Timestamp::constant(1_795_593_018, 0);

const HOLDERS: [Holder; 4] = [Holder::Published, Holder::Refused, Holder::Stranger(IpAddr::V4(Ipv4Addr::LOCALHOST)), Holder::Stranger(IpAddr::V6(Ipv6Addr::LOCALHOST))];

const INSTANCES: [&str; 4] = ["blog", "docs", "shop", "wiki"];

const SECRETS: [Generated; 4] = [Generated::Password, Generated::AccessKeyId, Generated::SecretAccessKey, Generated::KeyEncryptionKey];

const SLOTS: [(&str, u16); 4] = [("blog", 8000), ("blog", 8443), ("shop", 8000), ("shop", 9090)];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error(transparent)]
    Refused(#[from] InvalidValue),
    #[error(transparent)]
    Zero(#[from] TryFromIntError),
    #[error(transparent)]
    Decoded(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    State(#[from] StateFailure),
    #[error(transparent)]
    Deployment(Box<DeploymentError>),
    #[error("{0} is missing")]
    Missing(&'static str),
}

impl From<DeploymentError> for Failure {
    fn from(error: DeploymentError) -> Self { Self::Deployment(Box::new(error)) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Holder {
    Published,
    Refused,
    Stranger(IpAddr),
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn instances() -> impl Strategy<Value = Instance> {
    let text = || "[a-z]{4}".prop_map(SecretString::from);
    let share = prop_oneof![text().prop_map(|password| ShareCredentials::Login { password }), (text(), text()).prop_map(|(id, secret)| ShareCredentials::Key { id, secret })];
    let ports = btree_map(any::<NonZero<u16>>(), any::<NonZero<u16>>(), 0..3);
    (btree_map(select(&SECRETS[..]), text(), 0..3), ports, btree_map(select(&INSTANCES[..]).prop_map(str::to_owned), share, 0..3)).prop_map(|(secrets, ports, shares)| Instance {
        secrets,
        ports,
        shares,
        ..Instance::default()
    })
}

fn formed(secret: Generated, text: &SecretString) -> bool {
    let (length, class): (usize, fn(char) -> bool) = match secret {
        Generated::Password | Generated::SecretAccessKey => (32, |character| character.is_ascii_alphanumeric()),
        Generated::AccessKeyId => (32, |character| character.is_ascii_digit() || character.is_ascii_uppercase()),
        Generated::KeyEncryptionKey => (44, |character| character.is_ascii_alphanumeric() || matches!(character, '+' | '/' | '=')),
    };
    text.expose_secret().len() == length && text.expose_secret().chars().all(class)
}

fn volume(created: Option<Timestamp>) -> Volume { Volume { created_at: created.map(|created| created.to_string()), ..Volume::default() } }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [SECRETS]

#[property_test]
fn a_secret_is_drawn_once_and_never_over_a_volume_written_under_a_lost_one(
    #[strategy = btree_map(select(&INSTANCES[..]), instances(), 0..4)] held: BTreeMap<&'static str, Instance>,
    #[strategy = btree_map(select(&INSTANCES[..]), subsequence(&SECRETS[..], 0..=SECRETS.len()), 0..4)] wanted: BTreeMap<&'static str, Vec<Generated>>,
    #[strategy = btree_set(select(&INSTANCES[..]), 0..4)] stored: BTreeSet<&'static str>,
    #[strategy = any::<u64>()] seed: u64,
) {
    let record = Record { instances: held.iter().map(|(name, instance)| Ok((Name::try_new(*name)?, instance.clone()))).collect::<Result<_, InvalidValue>>()? };
    let before = serde_json::to_value(&record)?;
    let asked = wanted.iter().map(|(name, secrets)| Ok(CredentialRequest { instance: Name::try_new(*name)?, volume: Some(*name), secrets }));
    let asked = asked.collect::<Result<Vec<_>, InvalidValue>>()?;
    let pairs = wanted.iter().flat_map(|(name, secrets)| secrets.iter().map(move |secret| (*name, *secret)));
    let lacked = pairs.filter(|(name, secret)| held.get(name).is_none_or(|instance| !instance.secrets.contains_key(secret))).collect::<BTreeSet<_>>();
    let lost = lacked.iter().map(|(name, _)| name).filter(|name| stored.contains(*name)).collect::<BTreeSet<_>>().len();
    match draw_secrets(record, &asked, &stored.iter().map(|name| (*name).to_owned()).collect(), StdRng::seed_from_u64(seed)) {
        Err(RecordError::Retained(reasons)) => prop_assert_eq!(reasons.len().get(), lost, "one refusal for each volume whose secret is lost"),
        drawn => {
            let mut after = drawn?;
            prop_assert_eq!(lost, 0, "a volume keeps data nobody can read");
            let mut fresh = BTreeSet::new();
            for (name, secret) in &lacked {
                let text = after.instances.get_mut(&Name::try_new(*name)?).and_then(|instance| instance.secrets.remove(secret)).ok_or(Failure::Missing("a wanted secret"))?;
                prop_assert!(formed(*secret, &text) && fresh.insert(text.expose_secret().to_owned()), "{} of {} has its own value in the form its reader accepts", secret, name);
            }
            after.instances.retain(|name, _| held.contains_key::<str>(name.as_ref()));
            prop_assert_eq!(serde_json::to_value(&after)?, before, "everything held stays");
        }
    }
}

#[property_test]
fn a_share_keeps_a_credential_of_the_kind_its_app_asks_for(
    #[strategy = instances()] held: Instance,
    #[strategy = btree_map(select(&INSTANCES[..]), select(vec![CredentialKind::Login, CredentialKind::Key]), 0..4)] asked: BTreeMap<&'static str, CredentialKind>,
    #[strategy = any::<u64>()] seed: u64,
) {
    let (server, before) = (Name::try_new("primary")?, serde_json::to_value(&held)?);
    let record = Record { instances: BTreeMap::from([(server.clone(), held.clone())]) };
    let mut record = draw_credentials(record, &server, asked.iter().map(|(share, kind)| (*share, *kind)), StdRng::seed_from_u64(seed));
    let mut after = record.instances.remove(&server).ok_or(Failure::Missing("the server"))?;
    for (share, kind) in asked.iter().filter(|(share, kind)| held.shares.get(**share).map(CredentialKind::from) != Some(**kind)) {
        let is_formed = match (after.shares.remove(*share), kind) {
            (Some(ShareCredentials::Login { password }), CredentialKind::Login) => formed(Generated::Password, &password),
            (Some(ShareCredentials::Key { id, secret }), CredentialKind::Key) => formed(Generated::AccessKeyId, &id) && formed(Generated::SecretAccessKey, &secret),
            _ => false,
        };
        prop_assert!(is_formed, "{} gets a {:?}", share, kind);
        after.shares.extend(held.shares.get(*share).map(|earlier| ((*share).to_owned(), earlier.clone())));
    }
    prop_assert_eq!((serde_json::to_value(&after)?, record.is_empty()), (before, true), "every other credential stays");
}

#[test]
fn a_file_server_publishes_no_password_and_refuses_a_secret_setting() -> Result<(), Failure> {
    let declared = |settings: &str| {
        let version = env!("CARGO_PKG_VERSION");
        let app = format!(r#"{{"id":"app:docs","source":{{"files":{{"folder":"public"}}}},"resources":{{"db":{{"postgres":{{}}}}}},"settings":{{{settings}}}}}"#);
        read::<Document>(format!(r#"{{"schema":"{version}","backend":"tools","apps":[{app}]}}"#).as_bytes())?.apps.pop().ok_or(Failure::Missing("the app"))
    };
    let values = || Ok::<_, InvalidValue>([("ZIRBANA_DB_HOST".parse()?, "db.internal".into()), ("ZIRBANA_DB_PASSWORD".parse()?, "q8Lr2V".into()), ("ZIRBANA_DB_URL".parse()?, "q8Lr2V".into())]);
    let published = read::<BTreeMap<String, String>>(&site_configuration(&declared(r#""title":"public website""#)?, None, values()?)?)?;
    assert_eq!(published, BTreeMap::from([("ZIRBANA_DB_HOST".to_owned(), "db.internal".to_owned()), ("ZIRBANA_TITLE".to_owned(), "public website".to_owned())]));

    let private = declared(r#""privateKey":{"secret":{}}"#)?;
    let setting = Site::from(&private.id).keys(&["settings", "privateKey"]);
    let refused = site_configuration(&private, None, values()?);
    assert_matches!(refused, Err(DeploymentError::Refused { refusals, .. }) if refusals.iter().all(|refusal| refusal.at == setting));
    Ok(())
}

// --- [PORTS]

#[property_test(config = ProptestConfig::with_cases(64))]
fn a_wanted_port_moves_only_when_docker_a_stranger_or_a_neighbor_has_it(
    #[strategy = uniform2(select(&HOLDERS[..]))] holders: [Holder; 2],
    #[strategy = uniform4(option::of(any::<Index>()))] recorded: [Option<Index>; 4],
    #[strategy = subsequence(&SLOTS[..], 0..=SLOTS.len())] wanted: Vec<(&'static str, u16)>,
) {
    let parsed = |(name, port): (&str, u16)| Ok::<_, Failure>((Name::try_new(name)?, NonZero::<u16>::try_from(port)?));
    let taken = holders.into_iter().map(|holder| {
        let listener = TcpListener::bind((if let Holder::Stranger(address) = holder { address } else { Ipv4Addr::LOCALHOST.into() }, 0))?;
        Ok::<_, Failure>((NonZero::<u16>::try_from(listener.local_addr()?.port())?, (holder, listener)))
    });
    let taken = taken.collect::<Result<BTreeMap<_, _>, _>>()?;
    let held_by = |port: &NonZero<u16>| taken.get(port).map(|(holder, _)| *holder);
    let among = |kinds: &[Holder]| taken.keys().copied().filter(|port| held_by(port).is_some_and(|holder| kinds.contains(&holder))).collect::<BTreeSet<_>>();
    let natives = taken.keys().copied().collect::<Vec<_>>();
    let before = SLOTS.into_iter().zip(recorded).filter_map(|(stated, index)| {
        let native = *index?.get(&natives);
        Some(parsed(stated).map(|slot| (slot, native)))
    });
    let before = before.collect::<Result<BTreeMap<_, _>, _>>()?;
    let mut record = Record::default();
    for ((name, port), native) in &before {
        record.instances.entry(name.clone()).or_default().ports.insert(*port, *native);
    }
    let asked = wanted.into_iter().map(parsed).collect::<Result<BTreeSet<_>, _>>()?;

    let reserve = async |port: Option<NonZero<u16>>| match port {
        Some(port) => ports::reserve(port).map(|held| held.map(|held| (port, held))),
        None => ports::unused(&BTreeSet::new()).next().transpose(),
    };
    let (published, refused) = (among(&[Holder::Published, Holder::Refused]), among(&[Holder::Refused]));
    let (assigned, replaced, _) = futures::executor::block_on(assign_ports(record, asked.iter().map(|(name, port)| (name, *port)), &published, &refused, reserve))?;
    let after = assigned.instances.iter().flat_map(|(name, held)| held.ports.iter().map(move |(port, native)| ((name.clone(), *port), *native))).collect::<BTreeMap<_, _>>();
    prop_assert_eq!(after.keys().collect::<BTreeSet<_>>(), before.keys().chain(&asked).collect::<BTreeSet<_>>(), "each recorded or wanted slot has a port");
    let moved = before.iter().filter(|(slot, native)| after.get(*slot) != Some(*native)).map(|(slot, native)| (slot.clone(), *native)).collect::<BTreeMap<_, _>>();
    prop_assert_eq!(&replaced, &moved, "the caller learns every slot that moved, with its earlier port");

    let sharing = |ports: &BTreeMap<(Name, NonZero<u16>), NonZero<u16>>, native: &NonZero<u16>| ports.iter().filter(|(_, held)| *held == native).map(|(slot, _)| slot.clone()).collect::<BTreeSet<_>>();
    for slot in &asked {
        let native = after.get(slot).ok_or(Failure::Missing("a wanted port"))?;
        let is_usable = held_by(native).is_none_or(|holder| holder == Holder::Published && before.get(slot) == Some(native));
        prop_assert!(is_usable && (&sharing(&after, native) & &asked).len() == 1, "{:?} has {} for itself", slot, native);
    }
    for (slot, native) in &moved {
        let is_published = held_by(native) == Some(Holder::Published);
        prop_assert!(asked.contains(slot) && (!is_published || sharing(&before, native).len() > 1), "{:?} left {} without a reason", slot, native);
        prop_assert!(!is_published || !sharing(&after, native).is_empty(), "nobody kept the published {}", native);
    }
}

// --- [FAILURES]

#[test]
fn a_failed_reply_keeps_the_run_and_definition_position() -> Result<(), Failure> {
    let id = uuid::Uuid::from_u128(1);
    let line = NonZero::<u32>::MIN;
    let source = read::<Document>(b"null").err().ok_or(Failure::Missing("malformed definition error"))?;
    let malformed = DefinitionError::Malformed { source, position: Some(SourcePosition("backend.ts".into(), line)) };
    let retained = requests::Failure { run: Some(RunHandle { environment: literal!(Name, "production"), id }), ..requests::Failure::new(&malformed.into(), None, None) };
    let worker = DeploymentError::RunFailed { id, failure: Box::new(retained) };
    let error = DeploymentError::all([worker, io::Error::from(io::ErrorKind::BrokenPipe).into()]).err().ok_or(Failure::Missing("reply error"))?;
    let failure = requests::Failure::from_error(&error, None, None);
    assert_matches!(failure.diagnostics.as_slice(), [diagnostic] if diagnostic.position.as_ref().is_some_and(|position| position.line == line));
    assert_eq!(failure.run.map(|run| run.id), Some(id));
    Ok(())
}

#[rstest]
#[case::its_time_passed(Fault::Unfinished(Pending::Expired), FailureClass::Retry)]
#[case::its_supplier_waits_for_someone(Fault::Unfinished(Pending::Awaiting("the owner confirms the order".to_owned())), FailureClass::Retry)]
#[case::another_run_came_first(Fault::Stale, FailureClass::Retry)]
#[case::another_holder_took_the_claim(Fault::Unrecorded(Box::new(StateFailure::Ended { environment: "production".to_owned() })), FailureClass::Retry)]
#[case::the_supplier_refused(Fault::Rejected("no such size".to_owned()), FailureClass::Refused)]
#[case::the_engine_lost_an_input(Fault::Unusable { name: "disk".to_owned(), source: None }, FailureClass::Defect)]
#[case::nobody_knows_its_outcome(Fault::Unresolved("the supplier gave no answer".to_owned()), FailureClass::Refused)]
fn what_stopped_a_change_decides_whether_a_later_run_continues_it(#[case] fault: Fault, #[case] want: FailureClass) {
    let machine = Address::from(Segment::Machine(literal!(Name, "web")));
    let stopped = DeploymentError::from(ChangeError { address: machine, request: None, fault });
    assert_eq!(stopped.at(Segment::Environment(literal!(Name, "production"))).class(), want);
}

#[test]
fn removal_advice_cannot_redirect_workloads_to_obsolete_resources() {
    let call = json!({"name": "destroy", "arguments": {"environment": "production", "workloads": false}});
    assert_matches!(serde_path_to_error::deserialize::<_, SuggestedCall>(call), Err(error) if error.inner().is_data());
}

#[rstest]
#[case::workloads(Selection::Workloads)]
#[case::selected_data(Selection::Obsolete { data: BTreeSet::from(["volume:ledger".to_owned(), "volume:media".to_owned()]) })]
fn a_stale_removal_suggests_reviewing_the_same_selection(#[case] selection: Selection) -> Result<(), Box<dyn Error>> {
    let target = literal!(Name, "production");
    let stale = RemovalError::Stale { difference: Difference::Observed, selection: selection.clone() };
    let failure = DeploymentError::from(stale).at(Segment::Environment(target.clone()));
    let Some(SuggestedCall::Destroy { arguments, .. }) = failure.advice() else { return Err(Box::new(failure)) };
    let Destroy { environment, workloads, delete, review } = serde_path_to_error::deserialize(serde_json::to_value(arguments)?)?;
    let selected = match selection {
        Selection::Obsolete { data } => (false, data),
        Selection::Workloads => (true, BTreeSet::new()),
    };
    assert_eq!((environment, review.apply, (workloads, delete.into_iter().collect::<BTreeSet<_>>())), (target, false, selected));
    Ok(())
}

#[test]
fn only_an_active_run_can_restart_to_join_the_docker_group() {
    let machine = Segment::Machine(literal!(Name, "local"));
    let neighbor = || DeploymentError::Unresolved("a neighbor");
    let stopped = || DeploymentError::Ended { command: "up", cancel: Cancel::Requested };
    let beside = |other, failure: DeploymentError| DeploymentError::all([other, failure.at(machine.clone()).during("start the services")]).is_err_and(|failed| failed.needs_group());
    assert!(beside(neighbor(), DeploymentError::Regroup));
    assert!(!beside(neighbor(), neighbor()));
    assert!(!beside(stopped(), DeploymentError::Regroup));
    assert!(!beside(DeploymentError::Regroup, stopped()));
    let failure = Box::new(requests::Failure::from_error(&stopped(), None, None));
    assert!(!beside(DeploymentError::Regroup, DeploymentError::RunFailed { id: uuid::Uuid::nil(), failure }));
}

#[rstest]
#[case::excluded_reader(StateFailure::Key(KeyFault::Excluded).into())]
#[case::unreadable_identity(io::Error::from(io::ErrorKind::PermissionDenied).into())]
fn denied_access_to_a_sealed_source_is_distinct_from_malformed_input(#[case] source: Box<dyn Error + Send + Sync>) {
    let error = AccountError::Unusable { target: "sealed file".to_owned(), source };
    assert_eq!(DeploymentError::from(error).class(), FailureClass::Forbidden);
}

#[test]
fn a_docker_fence_cannot_retry_with_an_excluded_reader() {
    let fence = DockerError::Fenced(StateFailure::Key(KeyFault::Excluded).into());
    let error = bollard::errors::Error::IOError { err: io::Error::other(fence) };
    assert_eq!(DeploymentError::from(error).class(), FailureClass::Forbidden);
}

#[rstest]
#[case::its_token_was_refused(ProviderError::sdk(Provider::Aws, "issue credentials")(CredentialsError::not_loaded("the login ended")).into(), FailureClass::Forbidden)]
#[case::its_connection_was_lost("connection reset by peer".into(), FailureClass::Unavailable)]
fn an_unread_state_says_whether_a_credential_or_time_helps(
    #[case] cause: Box<dyn Error + Send + Sync>,
    #[case] class: FailureClass,
    #[values(
        |source| StateFailure::from(object_store::Error::Generic { store: "account", source }).into(),
        |source| AccountError::Unissued { target: "state".to_owned(), credential: Secret::Named(literal!(VariableName, "LOGIN")), source }.into()
    )]
    failed: fn(Box<dyn Error + Send + Sync>) -> DeploymentError,
) {
    let failure = failed(cause);
    assert_eq!(failure.class(), class, "{failure}");
}

// --- [VOLUMES]

#[rstest]
#[case::the_recorded_volume(Some(CREATED), Some(volume(Some(CREATED))), None)]
#[case::one_made_again_under_its_name(Some(CREATED), Some(volume(Some(REMADE))), Some(Loss::Remade { made: Some(REMADE), expected: CREATED }))]
#[case::one_without_a_date(Some(CREATED), Some(volume(None)), Some(Loss::Remade { made: None, expected: CREATED }))]
#[case::none_after_its_creation(Some(CREATED), None, Some(Loss::Gone))]
#[case::none_before_it_was_made(None, None, None)]
#[case::one_seen_for_the_first_time(None, Some(volume(Some(CREATED))), None)]
fn a_volume_is_the_recorded_one_by_its_creation(#[case] created: Option<Timestamp>, #[case] found: Option<Volume>, #[case] want: Option<Loss>) {
    let kept = Retained { volume: "studio.postgres".to_owned(), created, .. };
    assert_eq!(kept.loss(found.as_ref()), want, "recorded {created:?}, found {found:?}");
}
