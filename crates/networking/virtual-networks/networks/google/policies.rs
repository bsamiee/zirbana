use std::collections::BTreeSet;

use futures::future::{join, join_all};
use google_cloud_compute_v1::client::{Networks, RegionNetworkFirewallPolicies};
use google_cloud_compute_v1::model::firewall_policy_rule::{Direction, TargetType};
use google_cloud_compute_v1::model::network::NetworkFirewallPolicyEnforcementOrder;
use google_cloud_compute_v1::model::{self, FirewallPolicyRule, Subnetwork};
use itertools::Itertools;
use zirbana_accounts::google::compute_engine::{Native, resource_path};
use zirbana_accounts::google::{Project, optional};
use zirbana_accounts::{ProviderError, Scope};

use crate::resources::{FirewallRequest, IngressRule, NativeRule, Verdict};

// --- [VALUES] --------------------------------------------------------------------------

const API: &str = "https://www.googleapis.com/compute/v1";

const BEFORE_NETWORK_RULES: i32 = i32::MIN;
const AFTER_NETWORK_RULES: i32 = 1 << u16::BITS;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Level {
    Hierarchy,
    System,
    Network,
    Region,
}

impl Level {
    fn read(name: Option<&str>) -> Self {
        match name {
            Some("NETWORK") => Self::Network,
            Some("NETWORK_REGIONAL") => Self::Region,
            Some("SYSTEM" | "SYSTEM_GLOBAL" | "SYSTEM_REGIONAL") => Self::System,
            _ => Self::Hierarchy,
        }
    }
}

struct Policy {
    level: Level,
    priority: Option<i32>,
    name: String,
    rules: Vec<FirewallPolicyRule>,
}

impl Policy {
    fn enforced(&self, network: &str, is_first: bool) -> impl Iterator<Item = NativeRule> {
        let precedence = if is_first || self.level <= Level::System { BEFORE_NETWORK_RULES } else { AFTER_NETWORK_RULES };
        let applies = |rule: &&FirewallPolicyRule| {
            let is_ingress = rule.disabled != Some(true) && rule.direction != Some(Direction::Egress) && rule.target_type != Some(TargetType::InternalManagedLb);
            is_ingress && (rule.target_resources.is_empty() || rule.target_resources.iter().any(|link| resource_path(link) == network))
        };
        self.rules.iter().filter(applies).sorted_by_key(|rule| rule.priority).map(move |rule| {
            let (action, traffic) = (rule.action.as_deref().unwrap_or_default(), traffic(rule));
            let verdict = match action {
                "allow" => Verdict::Allow,
                "deny" => Verdict::Deny,
                "goto_next" => Verdict::Next,
                _ => Verdict::Inspect,
            };
            let described = traffic.iter().format_with("", |traffic, line| line(&format_args!(": {}", traffic.iter().format(", "))));
            let text = format!("{action} by rule {} of {}{described}", rule.priority.unwrap_or_default(), self.name);
            NativeRule { precedence, verdict, traffic, text, .. }
        })
    }
}

#[derive(Debug, Default)]
pub(super) struct EffectiveFirewall {
    pub rules: Vec<model::Firewall>,
    pub policies: Vec<NativeRule>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

macro_rules! effective_firewall {
    ($answer:ident, $title:ident) => {{
        let policies = $answer.firewall_policys.into_iter().map(|native| Policy {
            level: Level::read(native.r#type.as_ref().and_then(|level| level.name())),
            priority: native.priority,
            name: native.$title.or(native.name).unwrap_or_else(|| "a firewall policy".to_owned()),
            rules: native.rules,
        });
        ($answer.firewalls, policies.sorted_by_key(|policy| (policy.level, policy.priority)).collect_vec())
    }};
}

pub(super) async fn effective(project: &Project, request: &FirewallRequest<'_>) -> Result<Vec<EffectiveFirewall>, ProviderError> {
    const READ: &str = "read the effective firewalls of the network";
    let network = request.network;
    let path = model::Network::path(project, project.location(), network)?;
    let subnets = request.subnets.values().map(|subnet| Ok(Subnetwork::path(project, project.location(), subnet)?.place.name()));
    let regions = subnets.collect::<Result<BTreeSet<_>, ProviderError>>()?;
    let answers = join_all(regions.into_iter().map(Some).pad_using(1, |_| None).map(async |region| match region {
        Some(region) => {
            let client = project.client.open(RegionNetworkFirewallPolicies::builder()).await?;
            let call = client.get_effective_firewalls().set_project(&project.id).set_region(region).set_network(format!("{API}/{network}"));
            Ok::<_, ProviderError>(optional(call.send().await, READ)?.map(|answer| effective_firewall!(answer, display_name)))
        }
        None => {
            let client = project.client.open(Networks::builder()).await?;
            let call = client.get_effective_firewalls().set_project(&project.id).set_network(path.name);
            Ok(optional(call.send().await, READ)?.map(|answer| effective_firewall!(answer, short_name)))
        }
    }));
    let (answers, native) = join(answers, model::Network::read(project, path)).await;
    let order = native?.and_then(|native| native.network_firewall_policy_enforcement_order);
    let is_first = order == Some(NetworkFirewallPolicyEnforcementOrder::BeforeClassicFirewall);
    let answers = answers.into_iter().collect::<Result<Vec<_>, ProviderError>>()?;
    let effective = answers.into_iter().map(|answer| {
        let (rules, policies) = answer.unwrap_or_default();
        let ordered = (0..).zip(NativeRule::evaluated(policies.iter().map(|policy| policy.enforced(network, is_first))));
        EffectiveFirewall { rules, policies: ordered.map(|(place, rule)| NativeRule { precedence: rule.precedence + place, ..rule }).collect() }
    });
    Ok(effective.collect())
}

fn traffic(rule: &FirewallPolicyRule) -> Option<BTreeSet<IngressRule>> {
    let matcher = rule.r#match.as_ref()?;
    let lists = [
        &rule.target_service_accounts,
        &matcher.src_address_groups,
        &matcher.src_fqdns,
        &matcher.src_networks,
        &matcher.src_region_codes,
        &matcher.src_threat_intelligences,
        &matcher.dest_address_groups,
        &matcher.dest_fqdns,
        &matcher.dest_ip_ranges,
        &matcher.dest_region_codes,
        &matcher.dest_threat_intelligences,
    ];
    let is_tagged = !(rule.target_secure_tags.is_empty() && matcher.src_secure_tags.is_empty());
    let is_placed = matcher.src_network_type.is_some() || matcher.src_network_context.is_some() || matcher.dest_network_type.is_some() || matcher.dest_network_context.is_some();
    (!is_tagged && !is_placed && lists.into_iter().all(Vec::is_empty)).then_some(())?;
    let everywhere = matcher.src_ip_ranges.is_empty().then_some("*");
    let sources = matcher.src_ip_ranges.iter().map(String::as_str).chain(everywhere);
    let rules = matcher.layer_4_configs.iter().map(|layer| IngressRule::read(layer.ip_protocol.as_deref().unwrap_or_default(), layer.ports.iter().map(String::as_str), sources.clone()));
    rules.collect::<Option<Vec<_>>>().map(|rules| rules.into_iter().flatten().collect())
}
