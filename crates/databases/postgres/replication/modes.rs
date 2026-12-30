use core::{cmp::Ordering, fmt::Display, iter, ops::Range};
use std::collections::BTreeMap;

use itertools::Itertools;
use serde::{Deserialize, Serialize};

use super::{Lsn, Member, MemberName, Position, Role, Standby};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [MODES]

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, derive_more::Display, strum::EnumString)]
#[serde(rename_all = "camelCase")]
#[strum(serialize_all = "lowercase")]
#[display(rename_all = "lowercase")]
pub enum Mode {
    Writing,
    Waiting,
    Following,
    Diverged,
}

#[cfg(feature = "docker")]
impl Mode {
    pub(crate) fn of_signal(signal: Option<&str>) -> Self { signal.map_or(Self::Writing, |signal| signal.trim().parse().unwrap_or(Self::Following)) }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataDirectory {
    pub position: Position,
    pub ancestors: BTreeMap<u32, Lsn>,
    pub mode: Mode,
    pub is_running: bool,
}

// --- [VERDICTS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[serde(rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Verdict {
    #[display("no other member is ahead of it")]
    Latest,
    #[display("`{member}` is ahead of it")]
    Behind { member: MemberName },
    #[display("`{member}` does not have all that was written here")]
    Diverged { member: MemberName, fork: Option<Position> },
    #[display("{}", doubts.iter().format_with(", ", |(member, doubt), out| out(&format_args!("`{member}` {doubt}"))))]
    Undecided { doubts: BTreeMap<MemberName, Doubt> },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[serde(rename_all = "camelCase")]
pub enum Doubt {
    #[display("is silent: {_0}")]
    Silent(String),
    #[display("belongs to cluster {_0}")]
    Foreign(u64),
    #[display("still writes on a former timeline")]
    Writing,
    #[display("still replays the WAL it received")]
    Replaying,
    #[display("is held by another writer or an election")]
    Held,
}

impl DataDirectory {
    #[must_use]
    pub fn judge<E: Display>(&self, answers: &BTreeMap<MemberName, Result<Member, E>>) -> Verdict {
        let others = answers.iter().filter_map(|(name, answer)| Some((name, answer.as_ref().ok()?)));
        let ahead = others.filter(|(_, member)| self.is_passed_by(member)).max_by_key(|(_, member)| (member.position.timeline, member.is_writer(), member.position.lsn));
        match ahead.map(|(name, member)| (name.clone(), self.fork_from(member))) {
            Some((member, Some(fork))) if fork == self.position => Verdict::Behind { member },
            Some((member, fork)) => Verdict::Diverged { member, fork },
            None => {
                let doubts = answers.iter().filter_map(|(name, answer)| Some((name.clone(), self.doubt(answer)?))).collect::<BTreeMap<_, _>>();
                Some(doubts).filter(|doubts| !doubts.is_empty()).map_or(Verdict::Latest, |doubts| Verdict::Undecided { doubts })
            }
        }
    }

    #[must_use]
    pub const fn next(&self, verdict: &Verdict) -> Mode {
        match (self.mode, verdict) {
            (_, Verdict::Behind { .. }) | (Mode::Following, Verdict::Latest | Verdict::Undecided { .. }) => Mode::Following,
            (_, Verdict::Diverged { .. }) | (Mode::Diverged, Verdict::Latest | Verdict::Undecided { .. }) => Mode::Diverged,
            (Mode::Writing | Mode::Waiting, Verdict::Latest) => Mode::Writing,
            (Mode::Writing, Verdict::Undecided { .. }) if self.is_running => Mode::Writing,
            (Mode::Writing | Mode::Waiting, Verdict::Undecided { .. }) => Mode::Waiting,
        }
    }

    pub fn since(&self, fork: Position) -> impl Iterator<Item = (u32, Range<Lsn>)> {
        let own = iter::chain(self.ancestors.clone(), [(self.position.timeline, self.position.lsn)]).collect_vec();
        let starts = iter::chain([fork.lsn], own.iter().map(|&(_, end)| end)).collect_vec();
        let spans = iter::zip(starts, own).map(move |(start, (timeline, end))| (timeline, start.max(fork.lsn)..end));
        spans.filter(move |(timeline, span)| *timeline >= fork.timeline && span.start < span.end)
    }

    // --- [COMPARISON]

    fn is_passed_by(&self, member: &Member) -> bool {
        let (own, other) = (self.position, member.position);
        let has_written_alone = match self.mode {
            Mode::Writing => !self.is_running,
            Mode::Waiting | Mode::Diverged => true,
            Mode::Following => false,
        };
        other.system == own.system
            && match other.timeline.cmp(&own.timeline) {
                Ordering::Greater => true,
                Ordering::Equal => member.is_writer() || has_written_alone && replayed(member) > own.lsn,
                Ordering::Less => false,
            }
    }

    fn fork_from(&self, member: &Member) -> Option<Position> {
        let (own, other) = (self.position, member.position);
        let is_rival = own.timeline == other.timeline && member.is_writer() && self.mode != Mode::Following;
        let line = iter::chain(self.ancestors.clone(), (!is_rival).then_some((own.timeline, own.lsn)));
        let shared = iter::zip(line, iter::chain(member.ancestors.clone(), [(other.timeline, replayed(member))]));
        let shared = shared.map_while(|((timeline, end), (same, other))| (timeline == same).then_some((timeline, end, other)));
        let (timeline, end, other) = shared.take_while_inclusive(|(_, end, other)| end == other).last()?;
        Some(Position { timeline, lsn: end.min(other), ..own })
    }

    fn doubt<E: Display>(&self, answer: &Result<Member, E>) -> Option<Doubt> {
        let own = self.position;
        match answer {
            Err(reason) => Some(Doubt::Silent(reason.to_string())),
            Ok(Member { position, .. }) if position.system != own.system => Some(Doubt::Foreign(position.system)),
            Ok(Member { role: Role::Writer { .. }, .. }) => Some(Doubt::Writing),
            Ok(Member { is_held: true, .. }) => Some(Doubt::Held),
            Ok(Member { position, role: Role::Standby(Standby { awaits_wal, .. }), .. }) => (position.timeline == own.timeline && !awaits_wal && position.lsn > own.lsn).then_some(Doubt::Replaying),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Member {
    #[must_use]
    pub const fn is_writer(&self) -> bool { matches!(self.role, Role::Writer { .. }) }
}

const fn replayed(member: &Member) -> Lsn {
    match &member.role {
        Role::Writer { .. } => member.position.lsn,
        Role::Standby(Standby { replayed, .. }) => *replayed,
    }
}
