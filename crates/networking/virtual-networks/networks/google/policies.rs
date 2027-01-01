use std::collections::BTreeSet;

use futures::future::{join, join_all};
use google_cloud_compute_v1::client::RegionNetworkFirewallPolicies;
use google_cloud_compute_v1::model::firewall_policy_rule::{Direction, TargetType};
use google_cloud_compute_v1::model::network::NetworkFirewallPolicyEnforcementOrder;
use google_cloud_compute_v1::model::region_network_firewall_policies_get_effective_firewalls_response_effective_firewall_policy::Type;
use google_cloud_compute_v1::model::{self, FirewallPolicyRule, FirewallPolicyRuleMatcher, Subnetwork};
use itertools::Itertools;
use zirbana_accounts::google::compute_engine::{Native, resource_path};
use zirbana_accounts::google::{Project, optional};
use zirbana_accounts::{ProviderError, Scope};

use super::list_in_network;
use crate::resources::{FirewallRequest, IngressRule, NativeRule, Verdict};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn effective(project: &Project, request: &FirewallRequest<'_>) -> Result<(Vec<model::Firewall>, Vec<Vec<NativeRule>>), ProviderError> {
    const API: &str = "https://www.googleapis.com/compute/v1";
    let network = request.network;
    let observed = request.subnets.values().map(|subnet| Ok(Subnetwork::path(project, project.location(), subnet)?.place.name()));
    let planned = request.planned.iter().map(|location| location.map_or_else(|| project.region(), Ok));
    let regions = observed.chain(planned).collect::<Result<BTreeSet<_>, ProviderError>>()?;
    if regions.is_empty() {
        return Ok((list_in_network(project, network).await?, vec![Vec::new()]));
    }
    let answers = join_all(regions.into_iter().map(async |region| {
        let client = project.client.open(RegionNetworkFirewallPolicies::builder()).await?;
        let call = client.get_effective_firewalls().set_project(&project.id).set_region(region).set_network(format!("{API}/{network}"));
        optional(call.send().await, "read the effective firewalls of the network")
    }));
    let (answers, native) = join(answers, model::Network::read(project, model::Network::path(project, project.location(), network)?)).await;
    let order = native?.and_then(|native| native.network_firewall_policy_enforcement_order);
    let own = if order == Some(NetworkFirewallPolicyEnforcementOrder::BeforeClassicFirewall) { i32::MIN } else { 1 << u16::BITS };
    let evaluated = |policy: Option<&Type>| match policy {
        Some(Type::SystemGlobal | Type::SystemRegional) => (1, i32::MIN),
        Some(Type::Network) => (2, own),
        Some(Type::NetworkRegional) => (3, own),
        _ => (0, i32::MIN),
    };
    let applies = |rule: &FirewallPolicyRule| {
        let is_ingress = rule.disabled != Some(true) && rule.direction != Some(Direction::Egress) && rule.target_type != Some(TargetType::InternalManagedLb);
        is_ingress && (rule.target_resources.is_empty() || rule.target_resources.iter().any(|link| resource_path(link) == network))
    };
    let effective = answers.into_iter().map(|answer| {
        let answer = answer?.unwrap_or_default();
        let policies = answer.firewall_policys.into_iter().map(|policy| (evaluated(policy.r#type.as_ref()), policy)).sorted_by_key(|((level, _), policy)| (*level, policy.priority));
        let lists = policies.map(|((_, precedence), policy)| {
            let name = policy.display_name.or(policy.name).unwrap_or_else(|| "a firewall policy".to_owned());
            policy.rules.into_iter().filter(applies).sorted_by_key(|rule| rule.priority).map(move |rule| native_rule(&rule, &name, precedence))
        });
        let policies = (0..).zip(NativeRule::evaluated(lists)).map(|(place, rule)| NativeRule { precedence: rule.precedence + place, ..rule });
        Ok::<_, ProviderError>((answer.firewalls, policies.collect()))
    });
    let (rules, policies) = effective.collect::<Result<(Vec<_>, Vec<_>), _>>()?;
    Ok((rules.into_iter().next().unwrap_or_default(), policies))
}

fn native_rule(rule: &FirewallPolicyRule, policy: &str, precedence: i32) -> NativeRule {
    let (action, traffic) = (rule.action.as_deref().unwrap_or_default(), traffic(rule));
    let verdict = match action {
        "allow" => Verdict::Allow,
        "deny" => Verdict::Deny,
        "goto_next" => Verdict::Next,
        _ => Verdict::Inspect,
    };
    let described = traffic.iter().format_with("", |traffic, line| line(&format_args!(": {}", traffic.iter().format(", "))));
    let text = format!("{action} by rule {} of {policy}{described}", rule.priority.unwrap_or_default());
    NativeRule { precedence, verdict, traffic, text, .. }
}

fn traffic(rule: &FirewallPolicyRule) -> Option<BTreeSet<IngressRule>> {
    let matcher = rule.r#match.as_ref()?;
    let understood = FirewallPolicyRuleMatcher::new().set_src_ip_ranges(&matcher.src_ip_ranges).set_layer_4_configs(matcher.layer_4_configs.iter().cloned());
    (rule.target_service_accounts.is_empty() && rule.target_secure_tags.is_empty() && *matcher == understood).then_some(())?;
    let everywhere = matcher.src_ip_ranges.is_empty().then_some("*");
    let sources = matcher.src_ip_ranges.iter().map(String::as_str).chain(everywhere);
    let rules = matcher.layer_4_configs.iter().map(|layer| IngressRule::read(layer.ip_protocol.as_deref().unwrap_or_default(), layer.ports.iter().map(String::as_str), sources.clone()));
    rules.collect::<Option<Vec<_>>>().map(|rules| rules.into_iter().flatten().collect())
}
