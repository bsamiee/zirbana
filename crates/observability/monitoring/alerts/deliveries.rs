use core::cmp::max_by_key;
use core::{fmt, iter, num::NonZero, time::Duration};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::receivers::{DeliveryError, Notice, Receipt, Route};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Recipient {
    #[serde(flatten)]
    pub route: Route,
    pub firing: Delivery,
    pub recovery: Option<Delivery>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Delivery {
    #[serde(rename = "delivery")]
    pub id: Uuid,
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub queued: Timestamp,
    pub attempts: u32,
    pub completed_parts: u32,
    pub in_doubt: bool,
    pub state: DeliveryState,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display, strum::IntoStaticStr)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum DeliveryState {
    #[display("pending {retry_at}{}", reason(failure.as_deref()))]
    Pending {
        #[cfg_attr(feature = "schema", schemars(with = "String"))]
        retry_at: Timestamp,
        failure: Option<String>,
        notice: Notice,
    },
    #[display("sending until {until}")]
    Sending {
        #[cfg_attr(feature = "schema", schemars(with = "String"))]
        until: Timestamp,
        notice: Notice,
    },
    #[display("refused, offered again {retry_at}{}", reason(Some(failure)))]
    Refused {
        #[cfg_attr(feature = "schema", schemars(with = "String"))]
        retry_at: Timestamp,
        failure: String,
        notice: Notice,
    },
    #[display("suppressed {at}{}", reason(failure.as_deref()))]
    Suppressed {
        #[cfg_attr(feature = "schema", schemars(with = "String"))]
        at: Timestamp,
        failure: Option<String>,
    },
    #[display("accepted {at}")]
    Accepted {
        #[cfg_attr(feature = "schema", schemars(with = "String"))]
        at: Timestamp,
        receipt: String,
    },
}

impl DeliveryState {
    pub(super) const fn at(&self) -> Timestamp {
        match self {
            Self::Pending { retry_at: at, .. } | Self::Sending { until: at, .. } | Self::Refused { retry_at: at, .. } | Self::Suppressed { at, .. } | Self::Accepted { at, .. } => *at,
        }
    }

    pub(super) const fn notice(&self) -> Option<&Notice> {
        match self {
            Self::Pending { notice, .. } | Self::Sending { notice, .. } | Self::Refused { notice, .. } => Some(notice),
            Self::Suppressed { .. } | Self::Accepted { .. } => None,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [RECIPIENTS]

impl Recipient {
    pub(super) fn new(occurrence: Uuid, route: Route, notice: Notice) -> Self {
        let firing = Delivery::new(occurrence, &route, true, notice);
        Self { route, firing, recovery: None }
    }

    pub fn deliveries(&self) -> impl Iterator<Item = (bool, &Delivery)> { iter::once((true, &self.firing)).chain(self.recovery.iter().map(|recovery| (false, recovery))) }

    pub(super) fn next(&self) -> Option<(bool, &Delivery)> { self.deliveries().find(|(_, delivery)| !delivery.is_settled()) }

    pub(super) fn merged(self, other: Self) -> Self {
        let recovery = self.recovery.into_iter().chain(other.recovery).reduce(Delivery::merged);
        Self { route: self.route, firing: self.firing.merged(other.firing), recovery }
    }
}

// --- [PROGRESS]

impl Delivery {
    pub(super) fn new(occurrence: Uuid, Route { receiver, endpoint_id }: &Route, firing: bool, notice: Notice) -> Self {
        let id = Uuid::new_v5(&occurrence, format!("{endpoint_id}/{firing}/{receiver}").as_bytes());
        let queued = notice.through;
        Self { id, queued, attempts: 0, completed_parts: 0, in_doubt: false, state: DeliveryState::Pending { retry_at: queued, failure: None, notice } }
    }

    #[must_use]
    pub const fn part(&self) -> u32 { self.completed_parts + 1 }

    pub(super) const fn is_accepted(&self) -> bool { matches!(self.state, DeliveryState::Accepted { .. }) }

    pub(super) const fn is_settled(&self) -> bool { self.state.notice().is_none() }

    pub(super) const fn is_heard(&self) -> bool { self.completed_parts > 0 || self.in_doubt }

    #[must_use]
    pub fn progress(&self) -> impl fmt::Display {
        let completed = NonZero::new(self.completed_parts).filter(|_| !self.is_accepted());
        let uncertain = self.in_doubt.then(|| self.part());
        fmt::from_fn(move |out| {
            completed.map_or(Ok(()), |part| write!(out, " · confirmed through part {part}"))?;
            uncertain.map_or(Ok(()), |part| write!(out, " · part {part} may have arrived, and a retry sends it again"))
        })
    }
}

// --- [TRANSITIONS]

impl Delivery {
    pub(super) fn sending(&self, until: Timestamp, notice: Notice) -> Self {
        Self { attempts: self.attempts.saturating_add(1), in_doubt: true, state: DeliveryState::Sending { until, notice }, ..self.clone() }
    }

    pub(super) fn settled(&self, outcome: &Result<Receipt, DeliveryError>, notice: Notice, now: Timestamp) -> Self {
        const LONGEST_WAIT: Duration = Duration::from_mins(5);
        const REFUSAL_WAIT: Duration = Duration::from_mins(15);
        let after = |wait: Duration| now.saturating_add(wait).unwrap_or(Timestamp::MAX);
        let sent = Self { attempts: self.attempts.saturating_add(1), ..self.clone() };
        match outcome {
            Ok(Receipt { text, is_last }) => {
                let state = if *is_last { DeliveryState::Accepted { at: now, receipt: text.clone() } } else { DeliveryState::Pending { retry_at: now, failure: None, notice } };
                Self { completed_parts: self.part(), in_doubt: false, state, ..sent }
            }
            Err(error) if error.is_refusal() => Self { state: DeliveryState::Refused { retry_at: after(REFUSAL_WAIT), failure: error.to_string(), notice }, ..sent },
            Err(error) => {
                let failed = self.attempts.saturating_sub(self.completed_parts);
                let wait = Duration::from_secs(1_u64.checked_shl(failed).unwrap_or(u64::MAX)).min(LONGEST_WAIT).max(error.retry_after().unwrap_or_default());
                Self { in_doubt: self.in_doubt || error.leaves_doubt(), state: DeliveryState::Pending { retry_at: after(wait), failure: Some(error.to_string()), notice }, ..sent }
            }
        }
    }

    pub(super) fn suppressed(self, at: Timestamp) -> Self {
        let failure = match self.state {
            DeliveryState::Pending { failure, .. } | DeliveryState::Suppressed { failure, .. } => failure,
            DeliveryState::Refused { failure, .. } => Some(failure),
            DeliveryState::Sending { .. } | DeliveryState::Accepted { .. } => None,
        };
        Self { state: DeliveryState::Suppressed { at, failure }, ..self }
    }

    fn merged(self, other: Self) -> Self {
        let completed_parts = self.completed_parts.max(other.completed_parts);
        let in_doubt = [&self, &other].iter().any(|delivery| delivery.in_doubt && delivery.completed_parts == completed_parts);
        let further = max_by_key(self, other, |delivery| (delivery.is_accepted(), delivery.is_settled(), delivery.completed_parts, delivery.in_doubt, delivery.attempts, delivery.state.at()));
        Self { completed_parts, in_doubt, ..further }
    }
}

fn reason(failure: Option<&str>) -> impl fmt::Display { fmt::from_fn(move |out| failure.map_or(Ok(()), |text| write!(out, "  {text}"))) }
