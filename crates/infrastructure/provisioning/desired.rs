use std::collections::BTreeSet;

use nonempty_collections::NEBTreeSet;

use crate::graph::{Action, Change, Conflict, Reason};
use crate::record::{Record, Request};
use crate::resources::Resources;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ObservedState {
    Absent,
    Current,
    Differs(NEBTreeSet<String>),
    Unread(String),
}

impl From<BTreeSet<String>> for ObservedState {
    fn from(fields: BTreeSet<String>) -> Self { NEBTreeSet::try_from_set(fields).map_or(Self::Current, Self::Differs) }
}

impl From<Result<BTreeSet<String>, String>> for ObservedState {
    fn from(reviewed: Result<BTreeSet<String>, String>) -> Self { reviewed.map_or_else(Self::Unread, Self::from) }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Management {
    Supplied(Action),
    Placed(Action),
    Performed(Action, Reason),
    Withdrawn,
}

#[expect(unevaluated_default_field_value, reason = "the defaults are the same for all resources")]
#[derive(Debug, Clone)]
pub struct Desired<R: Resources> {
    pub address: R::Address,
    pub management: Management,
    pub work: R::Work,
    pub recorded: bool = false,
    pub conflict: Conflict = Conflict::Refuse,
    pub protected: bool = false,
    pub part_of: Option<R::Address> = None,
    pub needs: BTreeSet<R::Address> = BTreeSet::new(),
    pub after: BTreeSet<R::Address> = BTreeSet::new(),
    pub references: BTreeSet<R::Address> = BTreeSet::new(),
    pub scope: Option<R::Scope> = None,
}

impl<R: Resources<Work: Default>> Desired<R> {
    pub fn step(address: R::Address, action: Action) -> Self { Self { address, management: Management::Performed(action, reason(action)), work: R::Work::default(), .. } }

    pub fn withdrawn(address: R::Address) -> Self { Self { address, management: Management::Withdrawn, work: R::Work::default(), .. } }
}

impl<R: Resources> Desired<R> {
    // --- [CONSTRUCTION]

    pub const fn supplied(address: R::Address, first: Action, work: R::Work) -> Self { Self { address, management: Management::Supplied(first), work, .. } }

    pub const fn placed(address: R::Address, work: R::Work) -> Self { Self { address, management: Management::Placed(Action::Create), work, .. } }

    pub fn recorded(address: R::Address, work: R::Work) -> Self { Self { recorded: true, ..Self::placed(address, work) } }

    pub fn within(self, whole: &R::Address) -> Self { Self { part_of: Some(whole.clone()), ..self } }

    pub fn needing(mut self, needs: impl IntoIterator<Item = R::Address>) -> Self {
        self.needs.extend(needs);
        self
    }

    pub fn following(mut self, earlier: impl IntoIterator<Item = R::Address>) -> Self {
        self.after.extend(earlier);
        self
    }

    // --- [QUESTIONS]

    pub const fn is_leaving(&self) -> bool { matches!(self.management, Management::Withdrawn | Management::Performed(Action::Remove, _)) }

    pub fn change(self, record: Option<&Record<R>>, observed: Option<&ObservedState>) -> Change<R> {
        let is_step = !self.recorded && matches!(self.management, Management::Performed(..));
        let record = record.filter(|_| !is_step);
        let (action, reason) = self.decision(record.and_then(|record| record.current.as_ref()), observed);
        let Self { address, management, work, recorded, conflict, protected, part_of, needs, after, references, scope } = self;
        let (open, is_withdrawn) = (record.and_then(Record::open), management == Management::Withdrawn);
        let work = open.filter(|_| recorded && R::conflict(&address, action, &work) != Conflict::Supersede).map_or(work, |open| open.work.clone());
        let change = Change::over(record, address, action, work);
        Change {
            reason: if open.is_some() { change.reason } else { reason },
            dependencies: needs.into_iter().map(|need| (need, BTreeSet::new())).collect(),
            after,
            references,
            part_of,
            scope,
            protected: protected && !is_step && !is_withdrawn,
            recorded: !is_step && (recorded || is_withdrawn || change.action != Action::Check),
            conflict: conflict.max(change.conflict),
            ..change
        }
    }

    fn decision(&self, current: Option<&Request<R>>, observed: Option<&ObservedState>) -> (Action, Reason) {
        let (first, is_supplied) = match &self.management {
            Management::Performed(action, reason) => return (*action, reason.clone()),
            Management::Withdrawn => return (Action::Remove, Reason::Undeclared),
            Management::Supplied(first) => (*first, true),
            Management::Placed(first) => (*first, false),
        };
        let revision = if first == Action::Read { Action::Read } else { Action::Update };
        let differing = |current: &Request<R>| {
            let protection = (current.protected != self.protected).then(|| "protect".to_owned());
            R::differences(&self.work, &current.work).into_iter().chain(protection).collect::<BTreeSet<_>>()
        };
        match (current.map(differing), observed) {
            (None, Some(ObservedState::Current | ObservedState::Differs(_))) if !is_supplied && first != Action::Read => (Action::Update, Reason::Unrecorded),
            (None, _) => (first, if matches!(first, Action::Read | Action::Adopt) { Reason::Unrecorded } else { Reason::Missing }),
            (Some(_), Some(ObservedState::Absent)) => (Action::Create, Reason::Missing),
            (Some(declared), _) if !declared.is_empty() => (revision, Reason::Declared(declared)),
            (Some(_), Some(ObservedState::Differs(fields))) => (revision, Reason::Drifted(fields.iter().cloned().collect())),
            (Some(_), Some(ObservedState::Current)) if is_supplied => (Action::Keep, Reason::Standing),
            (Some(_), Some(ObservedState::Unread(_)) | None) if is_supplied => (revision, Reason::Drifted(BTreeSet::from([self.address.to_string()]))),
            (Some(_), Some(ObservedState::Current | ObservedState::Unread(_)) | None) => (Action::Check, Reason::Standing),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<R: Resources> Change<R> {
    pub fn over(record: Option<&Record<R>>, address: R::Address, action: Action, work: R::Work) -> Self {
        let conflict = R::conflict(&address, action, &work);
        let is_resumed = |open: &Request<R>| conflict != Conflict::Supersede || open.work == work && (open.action == Action::Remove) == (action == Action::Remove);
        let (action, reason) = match record.and_then(Record::open) {
            None => (action, reason(action)),
            Some(open) if is_resumed(open) => (open.action, Reason::Unfinished),
            Some(_) => (if action.is_change() { action } else { Action::Update }, Reason::Unfinished),
        };
        let within = R::within(&address);
        Self { address, action, reason, work, basis: record.and_then(Record::basis), conflict, within, .. }
    }
}

const fn reason(action: Action) -> Reason {
    match action {
        Action::Keep | Action::Check => Reason::Standing,
        Action::Create => Reason::Missing,
        Action::Remove => Reason::Undeclared,
        Action::Read | Action::Adopt | Action::Update | Action::Replace | Action::Run => Reason::Requested,
    }
}
