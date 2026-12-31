use core::{cmp::Reverse, fmt, net::IpAddr, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};

use ipnet::IpNet;
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use serde_with::serde_as;
use uuid::Uuid;
use zirbana_accounts::{Comparison, Difference, Observation, Refusal};
use zirbana_reachability::rules::{IngressRule, Protocol};

use super::compared;

// --- [TYPES] ---------------------------------------------------------------------------

#[serde_as]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Firewall {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub internet_gateway: Option<String>,
    pub subnets: Option<BTreeSet<IpNet>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub guards: BTreeMap<IpNet, String>,
    #[serde(default, skip_serializing_if = "core::ops::Not::not")]
    pub exposes_machines: bool,
    pub ingress: BTreeSet<IngressRule>,
    #[serde_as(as = "Vec<(_, _)>")]
    #[schemars(with = "Vec<(IngressRule, String)>")]
    pub blocked: BTreeMap<IngressRule, String>,
    pub unmanaged: BTreeSet<IngressRule>,
    pub undecoded: BTreeSet<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct FirewallRequest<'input> {
    pub owner: Uuid,
    pub network: &'input str,
    pub subnets: BTreeMap<IpNet, &'input str> = BTreeMap::new(),
    pub private: BTreeSet<IpNet> = BTreeSet::new(),
    pub ingress: BTreeSet<IngressRule>,
    pub internet: bool = false,
    pub closes: bool = false,
}

impl zirbana_accounts::Resource for Firewall {
    type Change<'input> = FirewallRequest<'input>;
    type Request<'input> = FirewallRequest<'input>;

    const KIND: &'static str = "firewall";

    fn compare(found: &Observation<Self>, wanted: &FirewallRequest<'_>, (): ()) -> Comparison {
        let (held, is_covered) = (&found.observed, found.observed.covers(wanted.subnets.keys()));
        let rows = [
            held.obstacle(wanted).map(|reason| (Difference::new("obstacle", None::<&str>, reason), Some(Refusal::State("another owner closes what it opens")))),
            held.exposes_machines.then(|| (Difference::new("exposesMachines", false, true), None)),
            (!is_covered && found.owner.is_none()).then(|| (Difference::new("firewall", true, false), None)),
            (wanted.internet && held.internet_gateway.is_none()).then(|| (Difference::new("internetGateway", true, false), None)),
            (!is_covered && !held.exposes_machines).then(|| (Difference::new("subnets", wanted.subnets.keys().collect::<Vec<_>>(), &held.subnets), None)),
            (!held.matches(wanted)).then(|| (Difference::new("ingress", &wanted.ingress, &held.ingress), None)),
        ];
        compared(!found.is_ready(), rows)
    }
}

impl Firewall {
    pub fn read(owner: Option<Uuid>, rules: impl IntoIterator<Item = NativeRule>, desired: &BTreeSet<IngressRule>, mut precedence: impl FnMut(&IngressRule) -> Option<i32>) -> Self {
        let rules = rules.into_iter().collect_vec();
        let is_own = |rule: &NativeRule| owner.is_some() && rule.mark == owner;
        let denials = rules.iter().filter(|rule| rule.verdict == Verdict::Deny && !is_own(rule)).collect_vec();
        let ahead = |place: i32| denials.iter().copied().filter(move |denial| denial.precedence <= place);
        let lists = denials.iter().map(|denial| &denial.list).collect::<BTreeSet<_>>();
        let obstacle = |rule: &IngressRule, place: i32| lists.iter().find_map(|list| NativeRule::denial(ahead(place).filter(|denial| &denial.list == *list), rule));
        let is_cut = |rule: &IngressRule, native: &NativeRule| {
            let blocks = |denial: &NativeRule| denial.traffic.as_ref().is_none_or(|closed| closed.iter().any(|closed| closed.meets(rule)));
            ahead(native.precedence).filter(|denial| denial.list == native.list || !desired.contains(rule)).any(blocks) || obstacle(rule, native.precedence).is_some()
        };
        let (own, others): (Vec<_>, Vec<_>) = rules.iter().filter(|rule| rule.verdict == Verdict::Allow).partition(|rule| is_own(rule));
        let own = own.into_iter().sorted_by_key(|rule| Reverse(rule.precedence));
        let opened = own.flat_map(|native| native.traffic.iter().flatten().map(move |rule| (*rule, native.precedence))).collect::<BTreeMap<_, _>>();
        let open = others.into_iter().flat_map(|native| native.traffic.iter().flatten().map(move |rule| (native, rule)));
        let (clear, cut): (Vec<_>, Vec<_>) = open.partition(|(native, rule)| !is_cut(rule, native));
        let unclear = rules.iter().filter(|rule| rule.verdict != Verdict::Allow || rule.traffic.is_none()).chain(cut.into_iter().map(|(native, _)| native));
        let observed = Self {
            ingress: opened.keys().copied().collect(),
            unmanaged: clear.into_iter().map(|(_, rule)| *rule).collect(),
            undecoded: unclear.map(|rule| rule.text.clone()).collect(),
            ..Self::default()
        };
        let planned = observed.missing(desired).filter_map(|rule| Some((rule, precedence(&rule)?)));
        let blocked = planned.chain(opened).filter_map(|(rule, place)| Some((rule, obstacle(&rule, place)?))).collect();
        Self { blocked, ..observed }
    }

    pub fn across(parts: impl IntoIterator<Item = Self>) -> Self {
        let parts = parts.into_iter().collect_vec();
        let unmanaged = parts.iter().map(|part| part.unmanaged.clone()).reduce(|left, right| &left & &right).unwrap_or_default();
        let partial = parts.iter().flat_map(|part| part.unmanaged.difference(&unmanaged)).map(|rule| format!("{rule} in a part of the network"));
        let undecoded = parts.iter().flat_map(|part| &part.undecoded).cloned().chain(partial).collect();
        Self {
            ingress: parts.iter().flat_map(|part| &part.ingress).copied().collect(),
            blocked: parts.iter().flat_map(|part| &part.blocked).map(|(rule, reason)| (*rule, reason.clone())).collect(),
            unmanaged,
            undecoded,
            ..Self::default()
        }
    }

    pub fn admits(&self, rule: &IngressRule) -> bool { self.is_open(rule) || self.ingress.iter().any(|open| open.covers(rule) && !self.blocked.contains_key(open)) }

    fn is_open(&self, rule: &IngressRule) -> bool { self.unmanaged.iter().any(|open| open.covers(rule)) }

    pub(crate) fn obstacle(&self, request: &FirewallRequest<'_>) -> Option<String> {
        let guarded = request.subnets.keys().find_map(|range| Some(format!("{} stands in front of {range}", self.guards.get(range)?)));
        let closed = |rule: &IngressRule| Some(format!("{rule} is closed by `{}`", self.blocked.get(rule).filter(|_| !self.is_open(rule))?));
        guarded.or_else(|| request.ingress.iter().find_map(closed)).filter(|_| !request.closes)
    }

    pub fn covers<'range>(&self, subnets: impl IntoIterator<Item = &'range IpNet>) -> bool {
        !self.exposes_machines && self.subnets.as_ref().is_none_or(|guarded| subnets.into_iter().all(|range| guarded.contains(range)))
    }

    fn missing<'rules>(&'rules self, desired: &'rules BTreeSet<IngressRule>) -> impl Iterator<Item = IngressRule> + 'rules {
        desired.difference(&self.ingress).filter(move |rule| !self.is_open(rule)).copied()
    }

    pub(crate) fn managed(&self, request: &FirewallRequest<'_>) -> BTreeSet<IngressRule> {
        let kept = self.ingress.iter().filter(|rule| !request.closes || request.ingress.contains(rule)).copied();
        kept.chain(self.missing(&request.ingress)).collect()
    }

    pub(crate) fn matches(&self, request: &FirewallRequest<'_>) -> bool { self.managed(request) == self.ingress }
}

// --- [ACCESS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct InternetAccess {
    pub operators: BTreeSet<IngressRule>,
    pub desired: BTreeSet<IngressRule>,
    pub ready: bool,
    pub observed: Firewall,
}

impl InternetAccess {
    pub fn admits_operators(&self, port: NonZero<u16>) -> bool {
        let login = Protocol::Tcp(port.get().into());
        self.operators.iter().filter(|rule| rule.protocol.covers(login)).all(|rule| self.is_open(rule))
    }

    pub fn shuts_out(&self, caller: IpAddr, port: NonZero<u16>) -> bool {
        let login = IngressRule { protocol: Protocol::Tcp(port.get().into()), source: caller.to_canonical().into() };
        let closed = Firewall { ingress: self.desired.clone(), ..self.observed.clone() };
        self.observed.admits(&login) && !closed.admits(&login)
    }

    pub fn effective(&self, recorded: Option<&BTreeSet<IngressRule>>) -> BTreeSet<IngressRule> {
        let covered = recorded.unwrap_or(&self.desired).difference(&self.observed.ingress).filter(|rule| self.observed.admits(rule));
        self.observed.ingress.iter().chain(covered).copied().collect()
    }

    fn is_open(&self, rule: &IngressRule) -> bool { self.ready && self.observed.admits(rule) }
}

impl fmt::Display for InternetAccess {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { operators, desired, observed, .. } = self;
        let is_login = |rule: &&IngressRule| operators.iter().any(|operator| rule.protocol.covers(operator.protocol));
        let others = observed.unmanaged.iter().filter(is_login).map(|rule| rule.source).filter(|source| operators.iter().all(|rule| !rule.source.contains(source))).collect::<BTreeSet<_>>();
        let sources = operators.iter().map(|rule| rule.source).chain(others.iter().copied()).unique().join(", ");
        writeln!(out, "SSH answers {}", if sources.is_empty() { "private addresses alone" } else { &sources })?;
        others.iter().try_for_each(|source| writeln!(out, "  another owner opened SSH to {source}"))?;
        desired.iter().try_for_each(|rule| writeln!(out, "  {} {rule}", if self.is_open(rule) { "keep" } else { "open" }))?;
        observed.ingress.difference(desired).try_for_each(|rule| writeln!(out, "  close {rule}"))?;
        observed.unmanaged.difference(desired).try_for_each(|rule| writeln!(out, "  keep {rule}, opened by another owner"))?;
        observed.undecoded.iter().try_for_each(|rule| writeln!(out, "  keep `{rule}` of another owner. It can change who reaches SSH"))
    }
}

// --- [NATIVE_RULES]

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Verdict {
    #[default]
    Allow,
    Deny,
    Inspect,
    Next,
}

#[derive(Debug, Clone)]
pub struct NativeRule {
    pub mark: Option<Uuid> = None,
    pub precedence: i32 = 0,
    pub verdict: Verdict = Verdict::Allow,
    pub list: Option<String> = None,
    pub traffic: Option<BTreeSet<IngressRule>>,
    pub text: String,
}

impl NativeRule {
    pub(crate) fn denial<'native>(ahead: impl IntoIterator<Item = &'native Self>, rule: &IngressRule) -> Option<String> {
        let met = ahead.into_iter().filter(|denial| denial.traffic.iter().flatten().any(|closed| closed.meets(rule))).collect_vec();
        let closed = met.iter().flat_map(|denial| &denial.traffic).flatten().copied().collect_vec();
        rule.without(&closed).next().is_none().then(|| met.iter().map(|denial| &denial.text).join(" and "))
    }

    pub fn evaluated(lists: impl IntoIterator<Item = impl IntoIterator<Item = Self>>) -> impl Iterator<Item = Self> {
        let effective = lists.into_iter().scan(Vec::new(), |decided: &mut Vec<IngressRule>, list| {
            let list = list.into_iter().collect_vec();
            let skipping = list.iter().position(|rule| rule.verdict == Verdict::Next && rule.traffic.is_none());
            let left = list.into_iter().enumerate().scan(decided.clone(), |taken, (place, rule)| {
                let left = rule.traffic.as_ref().map(|traffic| traffic.iter().flat_map(|part| part.without(taken)).collect::<BTreeSet<_>>());
                let is_spent = left.as_ref().zip(rule.traffic.as_ref()).is_some_and(|(left, traffic)| left.is_empty() && !traffic.is_empty());
                let is_certain = rule.verdict != Verdict::Allow || skipping.is_none_or(|skipping| place < skipping);
                taken.extend(left.iter().flatten());
                Some((!is_spent && rule.verdict != Verdict::Next).then(|| Self { traffic: left.filter(|_| is_certain), ..rule }))
            });
            let left = left.flatten().collect_vec();
            decided.extend(left.iter().flat_map(|rule| rule.traffic.iter().flatten()));
            Some(left)
        });
        effective.flatten().map(|rule| if rule.verdict == Verdict::Inspect { Self { traffic: None, ..rule } } else { rule })
    }
}
