use core::error::Error;
use std::io;

use aws_credential_types::provider::error::CredentialsError;
use nonempty_collections::nev;
use rstest::rstest;
use serde_json::Value;
use uuid::Uuid;
use zirbana::literal;
use zirbana::reference::{Address, Segment};
use zirbana_accounts::{Answer, Provider, ProviderError, Status};
use zirbana_backup::Selection;
use zirbana_deployment::accounts::AccountError;
use zirbana_deployment::accounts::credentials::Secret;
use zirbana_deployment::continuity::ArchiveError;
use zirbana_deployment::state::work::continuity::Data;
use zirbana_deployment::{Cancel, DeploymentError, Ended, Failure, FailureClass, Regroup, RunHandle};
use zirbana_docker::{Conflict, ConflictReason, DockerError, Owner, Resource};
use zirbana_provisioning::errors::{ChangeError, Fault, Pending, StepError};
use zirbana_state::{KeyFault, StateFailure};

use crate::environments::holder;

// --- [FIXTURES] ------------------------------------------------------------------------

fn deploying(error: impl Into<DeploymentError>) -> DeploymentError { error.into().at(Segment::Environment(literal!(Name, "production"))).during("start the services") }

fn stopped(fault: Fault) -> DeploymentError { deploying(ChangeError { address: Segment::Machine(literal!(Name, "web")).into(), request: None, fault }) }

fn occupied(reason: ConflictReason) -> DeploymentError { deploying(DockerError::from(Conflict { resource: Resource::Container("shop.web".to_owned()), reason })) }

fn held(partition: &str) -> StateFailure { StateFailure::Held { partition: partition.to_owned(), address: None, holder: Box::new(holder()) } }

fn unread(source: impl Into<Box<dyn Error + Send + Sync>>) -> StateFailure { object_store::Error::Generic { store: "account", source: source.into() }.into() }

fn signed_out() -> ProviderError { ProviderError::sdk(Provider::Aws, "issue credentials")(CredentialsError::not_loaded("the login ended")) }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::once_its_time_has_passed(stopped(Fault::Unfinished(Pending::Expired)), FailureClass::Retry, None)]
#[case::once_another_run_came_first(stopped(Fault::Stale), FailureClass::Retry, Some("plan production"))]
#[case::beside_an_open_request(stopped(Fault::Open), FailureClass::Refused, Some("state repair production"))]
#[case::while_nobody_knows_its_outcome(stopped(Fault::Unresolved("the supplier gave no answer".to_owned())), FailureClass::Refused, Some("state inspect production"))]
#[case::after_a_refusal_of_the_supplier(stopped(Fault::Rejected { reason: "no such size".to_owned(), waiting: None }), FailureClass::Refused, None)]
#[case::that_the_engine_lost_an_input_of(stopped(Fault::Unsupplied { producer: "disk:ledger".to_owned() }), FailureClass::Defect, None)]
#[case::with_a_login_that_ended(
    deploying(AccountError::Unissued { target: "state".to_owned(), credential: Secret::Named(literal!(VariableName, "LOGIN")), source: signed_out().into() }),
    FailureClass::Forbidden,
    None
)]
#[case::at_a_file_nobody_may_read(
    deploying(AccountError::Unusable { target: "sealed file".to_owned(), source: io::Error::from(io::ErrorKind::PermissionDenied).into() }),
    FailureClass::Forbidden,
    None
)]
#[case::at_the_name_of_a_session(
    occupied(ConflictReason::Session(Owner { home: "ann".to_owned(), session: "shop".to_owned(), engine: "1.4.2".to_owned() })),
    FailureClass::Retry,
    None
)]
#[case::at_the_name_of_a_stranger(occupied(ConflictReason::Outside(None)), FailureClass::Refused, None)]
#[case::while_somebody_holds_the_environment(deploying(held("production")), FailureClass::Retry, Some("state inspect production"))]
#[case::while_somebody_holds_the_checkout(held("local").into(), FailureClass::Retry, Some("state inspect local"))]
#[case::while_somebody_holds_the_queue_of_deliveries(deploying(held("deliveries")), FailureClass::Retry, None)]
#[case::without_the_archive_beside_a_failed_neighbor(
    deploying(nev![
        DeploymentError::unresolved("a neighbor"),
        ArchiveError::Missing { data: Box::new(Data::KeyValue(literal!(Name, "cart").into())), selection: Selection::Latest }.into()
    ]),
    FailureClass::Refused,
    Some("backup list production")
)]
fn work_that_failed_says_what_helps_and_which_call_comes_next(#[case] failure: DeploymentError, #[case] class: FailureClass, #[case] next: Option<&str>) {
    assert_eq!((failure.class(), failure.advice().map(|call| call.to_string()).as_deref()), (class, next), "{failure}");
}

#[rstest]
#[case::once_the_claim_ended(StateFailure::Ended { partition: "production".to_owned() }, FailureClass::Retry)]
#[case::without_a_key_among_its_readers(StateFailure::Key(KeyFault::Excluded), FailureClass::Forbidden)]
#[case::with_a_login_that_ended(unread(signed_out()), FailureClass::Forbidden)]
#[case::over_a_lost_connection(unread("connection reset by peer"), FailureClass::Unavailable)]
#[case::at_a_store_that_was_asked_too_often(unread(Answer::from(Status::Throttled).error(Provider::Aws, "read an object", "the store answered no object")), FailureClass::Retry)]
fn a_state_nobody_can_use_says_what_helps_wherever_it_is_met(
    #[case] state: StateFailure,
    #[case] class: FailureClass,
    #[values(
        DeploymentError::from,
        |state: StateFailure| bollard::errors::Error::IOError { err: io::Error::other(DockerError::Fenced(state.into())) }.into(),
        |state: StateFailure| stopped(Fault::Unrecorded(io::Error::from(state).into())),
        |state: StateFailure| AccountError::Unusable { target: "sealed file".to_owned(), source: state.into() }.into()
    )]
    met: fn(StateFailure) -> DeploymentError,
) {
    let failure = met(state);
    assert_eq!(failure.class(), class, "{failure}");
}

#[rstest]
#[case::one_part_waits_for_someone([Fault::Unfinished(Pending::Stopped), Fault::Unfinished(Pending::Awaiting("approval".to_owned()))], Some(Pending::Awaiting("approval".to_owned())))]
#[case::a_part_failed_when_the_run_stopped([Fault::Unfinished(Pending::Stopped), Fault::Stale], None)]
#[case::a_part_failed_while_an_order_is_open([Fault::Stale, Fault::Unfinished(Pending::Underway { until: None })], Some(Pending::Underway { until: None }))]
fn a_change_with_several_failures_is_as_unfinished_as_its_most_uncertain_part(#[case] parts: [Fault; 2], #[case] want: Option<Pending>) {
    let failed = DeploymentError::all(parts.map(stopped)).err();
    assert_eq!(failed.as_ref().and_then(StepError::<Address>::pending), want.as_ref());
}

#[test]
fn a_reply_that_failed_keeps_the_run_it_was_about() {
    let run = RunHandle { environment: literal!(Name, "production"), id: Uuid::from_u128(1) };
    let ended = Failure::<Value> { run: Some(run), ..Failure::new(&stopped(Fault::Stale), None) };
    let told = Failure::<Value>::new(&nev![DeploymentError::from(ended), io::Error::from(io::ErrorKind::BrokenPipe).into()].into(), None);
    assert_eq!(told.run.map(|run| run.id), Some(Uuid::from_u128(1)));
}

#[test]
fn only_an_active_run_can_restart_to_join_the_docker_group() {
    let ended = || DeploymentError::from(Ended { command: "up", cancel: Cancel::Requested });
    let others = [DeploymentError::unresolved("a neighbor"), ended(), Failure::<Value>::new(&ended(), None).into()];
    let restarts = others.map(|other| DeploymentError::from(nev![other, deploying(Regroup)]).needs_group());
    assert_eq!(restarts, [true, false, false], "beside another failure, a cancelled command and a cancelled worker");
}
