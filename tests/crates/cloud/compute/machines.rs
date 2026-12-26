#![feature(default_field_values)]

use rstest::rstest;
use zirbana_accounts::{Observation, Provider, Refusal, Resource, Standing};
use zirbana_compute::hardware::Hardware;
use zirbana_compute::machines::{Change, Machine, Power, PowerState, Removal, Size};

// --- [VALUES] --------------------------------------------------------------------------

const PENDING: Condition = Condition { is_ready: false, failure: None };
const READY: Condition = Condition { is_ready: true, failure: None };
const FAILED: Condition = Condition { is_ready: false, failure: Some("the image does not boot") };

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct Condition {
    is_ready: bool,
    failure: Option<&'static str>,
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn machine(power: PowerState, condition: Condition) -> Observation<Machine> {
    let observed = Machine { state: power.to_string(), power, size: "small".to_owned(), hardware: Hardware::default(), .. };
    Observation { failure: condition.failure.map(str::to_owned), ..Observation::new("web", "web", None, condition.is_ready, observed) }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::off_while_it_starts(PowerState::Starting, PENDING, Power::Off, Standing::Underway)]
#[case::on_while_it_stops(PowerState::Stopping, PENDING, Power::On, Standing::Underway)]
#[case::off_while_its_provider_works_on_it(PowerState::Running, PENDING, Power::Off, Standing::Underway)]
#[case::off_once_it_stopped_and_is_still_locked(PowerState::Stopped, PENDING, Power::Off, Standing::Underway)]
#[case::cut_waits_for_nobody(PowerState::Stopping, PENDING, Power::Cut, Standing::Differs)]
#[case::off_while_it_goes(PowerState::Deleting, PENDING, Power::Off, Standing::Settled)]
#[case::on_while_it_goes(PowerState::Deleting, PENDING, Power::On, Standing::Refused(Refusal::State("it is being deleted")))]
#[case::on_resumes_it(PowerState::Suspended, READY, Power::On, Standing::Differs)]
#[case::off_of_one_that_never_ran(PowerState::Unknown, FAILED, Power::Off, Standing::Settled)]
fn a_machine_is_waited_for_while_something_else_changes_it(#[case] power: PowerState, #[case] condition: Condition, #[case] change: Power, #[case] want: Standing) {
    assert_eq!(Machine::compare(&machine(power, condition), &Change::Power(change), Provider::Aws), want);
}

#[rstest]
#[case::stopped(PowerState::Stopped, READY, Standing::Differs)]
#[case::stopped_and_still_locked(PowerState::Stopped, PENDING, Standing::Underway)]
#[case::stopping(PowerState::Stopping, PENDING, Standing::Underway)]
#[case::running(PowerState::Running, READY, Standing::Refused(Refusal::State("it changes size while stopped")))]
fn a_machine_changes_size_only_once_its_provider_released_it(#[case] power: PowerState, #[case] condition: Condition, #[case] want: Standing) {
    assert_eq!(Machine::compare(&machine(power, condition), &Change::Resize(&Size::Named("large".to_owned())), Provider::Aws), want);
}

#[rstest]
#[case::stopped(PowerState::Stopped, READY, Standing::Differs)]
#[case::stopping(PowerState::Stopping, PENDING, Standing::Underway)]
#[case::one_that_never_ran(PowerState::Unknown, FAILED, Standing::Differs)]
#[case::one_nobody_can_read(PowerState::Unknown, PENDING, Standing::Refused(Refusal::State("it must be stopped first")))]
#[case::running(PowerState::Running, READY, Standing::Refused(Refusal::State("it must be stopped first")))]
fn a_machine_is_removed_once_it_stopped_or_if_it_never_ran(#[case] power: PowerState, #[case] condition: Condition, #[case] want: Standing) {
    assert_eq!(Machine::removal(&machine(power, condition)), want);
}

#[rstest]
#[case::running(PowerState::Running, READY, Standing::Differs)]
#[case::starting(PowerState::Starting, PENDING, Standing::Differs)]
#[case::stopping(PowerState::Stopping, PENDING, Standing::Underway)]
#[case::one_nobody_can_read(PowerState::Unknown, PENDING, Standing::Refused(Refusal::State("it must be stopped first")))]
fn a_machine_its_provider_cannot_stop_is_removed_as_it_runs(#[case] power: PowerState, #[case] condition: Condition, #[case] want: Standing) {
    let removals = [Removal::Running, Removal::TermEnd].map(|removal| Machine::removal(&machine(power, condition).map(|observed| Machine { removal, ..observed })));
    assert_eq!(removals, [want; 2]);
}
