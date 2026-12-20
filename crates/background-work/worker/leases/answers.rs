use core::ops::RangeBounds;
use core::time::Duration;

use tokio::time::Instant;

use super::{Answered, Channel, Command, Flight, Handler, Held, Idle, LEASE, Machine, Next, REST, Status};
use crate::error::WorkerError;
use crate::protocol::{Answer, Cancel, Lease, Reason};

pub(super) fn answered(machine: &mut Machine, result: Result<Answered, WorkerError>, commands: &mut Vec<Command>) {
    let complete = |state: &mut Machine, delivery: &str, outcome| {
        state.held.remove(delivery);
        state.replies.remove(delivery).map(|reply| Command::Completed { reply, result: outcome })
    };
    let flight = machine.flight.take();
    let asked = match flight {
        Some(Flight::Lease { at }) => at,
        Some(Flight::Renew | Flight::Settle(_) | Flight::Fire | Flight::Release) | None => machine.now,
    };
    match result {
        Ok(Answered::Leased { envelopes, again }) => {
            machine.idle = match (envelopes.is_empty(), again) {
                (false, _) => Idle::Ready,
                (true, Some(until)) => Idle::Until(until),
                (true, None) => Idle::Asleep,
            };
            envelopes.into_iter().for_each(|envelope| {
                let lease = envelope.lease.clone();
                let delivery = lease.delivery.clone();
                let mut held = Held { lease, since: asked, deadline: asked + LEASE, busy: None, handler: Handler::Buffered(envelope) };
                match (machine.stopping, machine.channel) {
                    (Some(_), Channel::Queue) => {
                        machine.owed.push_back(held.release());
                        machine.held.insert(delivery, held);
                    }
                    (Some(_), Channel::Stream) => {}
                    (None, _) => {
                        machine.buffered.push_back(delivery.clone());
                        machine.held.insert(delivery, held);
                    }
                }
            });
        }
        Ok(Answered::Renewed { at, statuses }) => statuses.into_iter().for_each(|(lease, status)| match (machine.held.get_mut(&lease.delivery).filter(|held| held.lease == lease), status) {
            (Some(held), Status::Applied) => (held.deadline, held.busy) = (held.deadline.max(at + LEASE), None),
            #[cfg(feature = "postgres")]
            (Some(held), Status::Busy) => held.busy = Some(machine.now + REST),
            (Some(held), Status::Lost) if matches!(held.handler, Handler::Settling) => held.deadline = held.deadline.min(machine.now),
            (Some(_), Status::Lost) => match machine.channel {
                Channel::Queue => lose(machine, .., &lease.delivery..=&lease.delivery),
                Channel::Stream => lose(machine, .., ..),
            },
            (None, _) => {}
        }),
        Ok(Answered::Settled(statuses)) => {
            machine.idle = Idle::Ready;
            statuses.into_iter().for_each(|(settlement, status)| {
                let Lease { id, delivery, attempt: _ } = &settlement.lease;
                match status {
                    #[cfg(feature = "postgres")]
                    Status::Busy => {
                        machine.held.get_mut(delivery).into_iter().for_each(|held| held.busy = Some(machine.now + REST));
                        machine.owed.push_back(settlement);
                    }
                    Status::Applied => commands.extend(complete(machine, delivery, Ok(()))),
                    Status::Lost => commands.extend(complete(machine, delivery, Err(WorkerError::Unheld { id: id.clone(), delivery: delivery.clone() }))),
                }
            });
        }
        Ok(Answered::Fired { slot }) => {
            machine.idle = Idle::Ready;
            machine.schedule.iter_mut().for_each(|(_, fired)| *fired = Some(slot));
        }
        Ok(Answered::Released) => machine.released = true,
        #[cfg(feature = "postgres")]
        Ok(Answered::RenewalDue) => match flight {
            Some(Flight::Settle(settlements)) => settlements.into_iter().rev().for_each(|settlement| machine.owed.push_front(settlement)),
            Some(Flight::Lease { .. } | Flight::Renew | Flight::Fire | Flight::Release) | None => {}
        },
        Err(failure) => {
            machine.rest = Some(machine.now + REST);
            match (flight, failure.transient()) {
                (Some(Flight::Settle(settlements)), true) => {
                    settlements.into_iter().rev().for_each(|settlement| {
                        let delivery = &settlement.lease.delivery;
                        let expired = machine.stopping.is_some() && settlement.next == Next::Retry(Duration::ZERO) && machine.held.get(delivery).is_none_or(|held| held.deadline <= machine.now);
                        match expired {
                            true => drop(machine.held.remove(delivery)),
                            false => machine.owed.push_front(settlement),
                        }
                    });
                }
                (Some(Flight::Settle(settlements)), false) => commands.extend(settlements.into_iter().filter_map(|settlement| complete(machine, &settlement.lease.delivery, Err(failure.clone())))),
                (Some(Flight::Release), transient) if !transient || machine.stopping.is_some_and(|until| until <= machine.now) => {
                    machine.released = true;
                    machine.answers.push_back(Err(failure));
                }
                (Some(Flight::Lease { at: _ } | Flight::Renew | Flight::Fire), false) => machine.answers.push_back(Err(failure)),
                (Some(Flight::Lease { at: _ } | Flight::Renew | Flight::Fire), true) | (Some(Flight::Release) | None, _) => {}
            }
        }
    }
}

pub(super) fn lose(machine: &mut Machine, deadlines: impl RangeBounds<Instant>, deliveries: impl RangeBounds<String>) {
    let losses = machine.held.extract_if(deliveries, |_, held| !matches!(held.handler, Handler::Settling) && deadlines.contains(&held.deadline));
    let buffered = losses.fold(false, |dropped, (_, held)| match held.handler {
        Handler::Running => {
            machine.answers.push_back(Ok(Answer::Cancel(Cancel { lease: held.lease, reason: Reason::Lost })));
            dropped
        }
        Handler::Buffered(_) => true,
        Handler::Cancelled | Handler::Settling => dropped,
    });
    buffered.then(|| machine.buffered.retain(|delivery| machine.held.contains_key(delivery)));
}
