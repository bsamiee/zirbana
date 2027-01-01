use core::assert_matches;
use std::collections::{BTreeMap, BTreeSet};

use proptest::array::uniform3;
use proptest::collection::{btree_map, vec};
use proptest::option;
use proptest::prelude::Strategy;
use proptest::sample::select;
use tokio::time::{advance, sleep};
use zirbana_state::{Claim, Partition, Scope, StateFailure};
use zirbana_state_tests::holder;

use crate::{keeps_head_and_checkpoint, values};

// --- [VALUES] --------------------------------------------------------------------------

const ADDRESSES: [&str; 5] = ["", "app", "app/web", "app/website", "db"];

// --- [TYPES] ---------------------------------------------------------------------------

type State = BTreeMap<&'static str, u64>;
type Changes = BTreeMap<&'static str, Option<u64>>;

#[derive(Debug, Clone, Copy)]
pub(crate) enum End {
    Release,
    SleepBeforeRelease,
    Crash,
    TakeOver,
}

#[derive(Debug, Clone)]
pub(crate) struct Rivals {
    found: State,
    first: Rights,
    narrower: Rights,
    second: Rights,
    changes: [Changes; 3],
    end: End,
}

impl Rivals {
    const PRECISION_LIMIT: u64 = 1 << f64::MANTISSA_DIGITS;
    const ACCEPTED: u64 = Self::PRECISION_LIMIT + 2;

    pub(crate) fn ending(ends: &'static [End]) -> impl Strategy<Value = Self> {
        let (at, value) = (select(&ADDRESSES[..]), Self::PRECISION_LIMIT..Self::PRECISION_LIMIT + 3);
        let some = vec(at.clone(), 0..3);
        let rights = (at.clone(), some.clone(), some).prop_map(|(write, read, except)| Rights::new(write, &read, &except));
        let changes = btree_map(at.clone(), option::weighted(0.8, value.clone()), 1..3);
        let drawn = (btree_map(at, value, 0..=ADDRESSES.len()), uniform3(rights), uniform3(changes), select(ends));
        drawn.prop_map(|(found, [first, narrower, second], changes, end)| Self { found, first, narrower, second, changes, end })
    }

    pub(crate) async fn hold(&self, environment: &Partition) -> Result<(), StateFailure> {
        let Self { found, first: rights, narrower, second: others, changes: [early, next, late], end } = self;
        let claiming = async |scope: &Scope, user: &str| environment.claim::<String, u64>(scope.clone(), &holder(user)).await;
        let mut state = found.clone();
        let filling = claiming(&Scope::everything(), "eve").await?;
        filling.update(|state| found.iter().for_each(|(address, value)| state.set((*address).to_owned(), Some(*value)))).await?;
        filling.release().await?;

        let first = claiming(&rights.scope, "ann").await?;
        let planned = first.state();
        rights.write(&first, &mut state, early).await;
        let named = match first.require_basis(&planned.basis()?, |_, value| *value == Self::ACCEPTED).await {
            Err(StateFailure::Changed { address, .. }) => Some(address),
            unchanged => unchanged.map(|()| None)?,
        };
        let has_changed = |address: &&&str| values(&planned).get(**address) != state.get(**address) && state.get(**address) != Some(&Self::ACCEPTED);
        assert_eq!(named.as_deref(), rights.covers.iter().find(has_changed).copied(), "the first address of {rights:?} that {early:?} changed");
        let is_within = narrower.writes.is_subset(&rights.writes) && narrower.covers.is_subset(&rights.covers);
        assert_matches!((first.narrow(narrower.scope.clone()).await, is_within), (Ok(()), true) | (Err(StateFailure::Conflict { .. }), false), "{narrower:?} within {rights:?}");
        let rights = if is_within { narrower } else { rights };
        assert_eq!(values(&first.state()), rights.visible(&state), "what {rights:?} show at last");

        let second = match claiming(&others.scope, "bob").await {
            Ok(second) => {
                assert!(!rights.conflict(others), "{others:?} were given beside {rights:?}");
                others.write(&second, &mut state, next).await;
                rights.write(&first, &mut state, late).await;
                assert_eq!(values(&second.state()), others.visible(&state), "what {others:?} show beside {rights:?}");
                assert!(environment.take_over(&rights.scope).await?.iter().all(|ended| ended.user == "ann"), "{rights:?} ended {others:?}");
                drop(first.release().await);
                second
            }
            Err(StateFailure::Held { holder: rival, address, .. }) => {
                let is_contested = others.covers.contains(address.as_deref().unwrap_or_default()) || address.is_none() && rights.are_everything();
                assert!(rights.conflict(others) && is_contested && rival.user == "ann", "{others:?} were refused at {address:?} for {rival}, beside {rights:?}");
                let ended = match end {
                    End::Release => first.release().await.map(|()| Some(first))?,
                    End::SleepBeforeRelease => {
                        advance(environment.lease * 2).await;
                        first.release().await.map(|()| Some(first))?
                    }
                    End::Crash => {
                        drop(first);
                        sleep(environment.lease * 2).await;
                        None
                    }
                    End::TakeOver => {
                        assert_eq!(environment.take_over(&others.scope).await?, [*rival], "whom {others:?} end");
                        Some(first)
                    }
                };
                for (ended, address) in ended.iter().flat_map(|ended| ADDRESSES.map(|address| (ended, address))) {
                    assert_matches!(ended.set(address.to_owned(), Some(Self::ACCEPTED)).await, Err(StateFailure::Ended { .. } | StateFailure::Conflict { .. }), "{address} after {end:?}");
                }
                assert_eq!(values(&environment.read(&Scope::everything()).await?), state, "what {end:?} leaves");
                let second = claiming(&others.scope, "bob").await?;
                others.write(&second, &mut state, next).await;
                second
            }
            Err(failure) => return Err(failure),
        };

        for within in ADDRESSES {
            assert_eq!(values(&environment.read(&Scope::write([within])).await?), Rights::new(within, &[], &[]).visible(&state), "what is read of `{within}`");
        }
        second.release().await?;
        assert_matches!(second.set(String::new(), None).await, Err(StateFailure::Ended { .. }), "a released claim writes nothing");
        let left = environment.inspect::<String, u64>().await?;
        assert_eq!((values(&left.state), left.claims), (state, Vec::new()), "what both leave");
        keeps_head_and_checkpoint(environment).await
    }
}

#[derive(Debug, Clone)]
struct Rights {
    scope: Scope,
    writes: BTreeSet<&'static str>,
    covers: BTreeSet<&'static str>,
}

impl Rights {
    fn new(write: &'static str, read: &[&'static str], except: &[&'static str]) -> Self {
        let within = |parents: &[&str]| ADDRESSES.into_iter().filter(|address| parents.iter().any(|parent| is_within(parent, address))).collect::<BTreeSet<_>>();
        let (written, excepted) = (within(&[write]), within(except));
        Self { scope: Scope::write([write]).reading(read).except(except), writes: &written - &excepted, covers: &(&written | &within(read)) - &excepted }
    }

    fn are_everything(&self) -> bool { self.writes.len() == ADDRESSES.len() }
    fn conflict(&self, other: &Self) -> bool { self.are_everything() || other.are_everything() || !self.writes.is_disjoint(&other.covers) || !self.covers.is_disjoint(&other.writes) }
    fn visible(&self, state: &State) -> State { state.iter().filter(|(address, _)| self.covers.contains(*address)).map(|(&address, &value)| (address, value)).collect() }

    async fn write(&self, claim: &Claim<String, u64>, state: &mut State, changes: &Changes) {
        let visible = self.visible(state);
        let is_admitted = changes.iter().all(|(address, value)| self.writes.contains(address) || value.as_ref() == visible.get(address));
        let answer = claim.update(|state| changes.iter().for_each(|(address, value)| state.set((*address).to_owned(), *value))).await;
        assert_matches!((&answer, is_admitted), (Ok(()), true) | (Err(StateFailure::Conflict { .. }), false), "{changes:?} by {self:?}");
        for (address, value) in changes.iter().filter(|(address, _)| is_admitted && self.writes.contains(*address)) {
            state.remove(address);
            state.extend(value.map(|value| (*address, value)));
        }
        assert_eq!(values(&claim.state()), self.visible(state), "what {self:?} show after {changes:?}");
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn is_within(parent: &str, address: &str) -> bool { parent.is_empty() || address == parent || address.strip_prefix(parent).is_some_and(|suffix| suffix.starts_with('/')) }
