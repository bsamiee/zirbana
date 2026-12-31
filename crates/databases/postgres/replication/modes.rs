use core::{cmp::Ordering, fmt::Display, iter, ops::Range};
use std::collections::BTreeMap;

use itertools::Itertools;
use serde::{Deserialize, Serialize};

use super::{Lsn, Member, MemberName, Objection, Position, Role, Standby};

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
    #[display("writes")]
    Writing,
    #[display("is following, as `{ahead}` is ahead of it")]
    Behind { ahead: MemberName },
    #[display("is diverged, as `{ahead}` does not have all that was written here")]
    Diverged { ahead: MemberName, fork: Option<Position> },
    #[display(
        "is {mode}, as {}{}",
        if objections.is_empty() { "no other member is ahead of it" } else { "" },
        objections.iter().format_with(", ", |(member, objection), out| out(&format_args!("`{member}` {objection}")))
    )]
    Undecided { mode: Mode, objections: BTreeMap<MemberName, Objection> },
}

impl Verdict {
    pub const fn mode(&self) -> Mode {
        match self {
            Self::Writing => Mode::Writing,
            Self::Behind { .. } => Mode::Following,
            Self::Diverged { .. } => Mode::Diverged,
            Self::Undecided { mode, .. } => *mode,
        }
    }
}

impl DataDirectory {
    pub fn judge<E: Display>(&self, answers: &BTreeMap<MemberName, Result<Member, E>>) -> Verdict {
        let others = answers.iter().filter_map(|(name, answer)| Some((name, answer.as_ref().ok()?)));
        let ahead = others.filter(|(_, member)| self.is_passed_by(member)).max_by_key(|(_, member)| member.precedence());
        let objections = || answers.iter().filter_map(|(name, answer)| Some((name.clone(), self.objection(answer)?))).collect::<BTreeMap<_, _>>();
        match (ahead.map(|(name, member)| (name.clone(), self.fork_from(member))), self.mode) {
            (Some((ahead, Some(fork))), _) if fork == self.position => Verdict::Behind { ahead },
            (Some((ahead, fork)), _) => Verdict::Diverged { ahead, fork },
            (None, Mode::Writing) if self.is_running => Verdict::Writing,
            (None, Mode::Writing | Mode::Waiting) =>
                Some(objections()).filter(|objections| !objections.is_empty()).map_or(Verdict::Writing, |objections| Verdict::Undecided { mode: Mode::Waiting, objections }),
            (None, mode @ (Mode::Following | Mode::Diverged)) => Verdict::Undecided { mode, objections: objections() },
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
                Ordering::Equal => member.is_writer() || has_written_alone && member.replayed() > own.lsn,
                Ordering::Less => false,
            }
    }

    fn fork_from(&self, member: &Member) -> Option<Position> {
        let (own, other) = (self.position, member.position);
        let is_rival = own.timeline == other.timeline && member.is_writer() && self.mode != Mode::Following;
        let line = iter::chain(self.ancestors.clone(), (!is_rival).then_some((own.timeline, own.lsn)));
        let shared = iter::zip(line, iter::chain(member.ancestors.clone(), [(other.timeline, member.replayed())]));
        let shared = shared.map_while(|((timeline, end), (same, other))| (timeline == same).then_some((timeline, end, other)));
        let (timeline, end, other) = shared.take_while_inclusive(|(_, end, other)| end == other).last()?;
        Some(Position { timeline, lsn: end.min(other), ..own })
    }

    fn objection<E: Display>(&self, answer: &Result<Member, E>) -> Option<Objection> {
        let own = self.position;
        match answer {
            Err(reason) => Some(Objection::Silent(reason.to_string())),
            Ok(Member { position, .. }) if position.system != own.system => Some(Objection::Foreign(position.system)),
            Ok(Member { role: Role::Writer { .. }, .. }) => Some(Objection::Writing),
            Ok(Member { is_held: true, .. }) => Some(Objection::Held),
            Ok(Member { position, role: Role::Standby(Standby { awaits_wal, .. }), .. }) =>
                (position.timeline == own.timeline && !awaits_wal && position.lsn > own.lsn).then_some(Objection::Replaying),
        }
    }
}
