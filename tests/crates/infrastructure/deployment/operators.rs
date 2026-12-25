use core::error::Error;
use core::num::NonZero;
use std::collections::BTreeMap;

use rstest::rstest;
use zirbana_deployment::network::internet_access::InternetAccess;
use zirbana_virtual_networks::resources::{Firewall, IngressRule, Protocol};

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::the_caller_is_left_out(&["198.51.100.0/24"], &["203.0.113.0/24"], &[], 22, true)]
#[case::a_narrower_range_still_holds_the_caller(&["198.51.100.0/24"], &["198.51.100.7/32"], &[], 22, false)]
#[case::somebody_else_admits_the_caller(&["198.51.100.0/24"], &["203.0.113.0/24"], &["0.0.0.0/0"], 22, false)]
#[case::the_former_rules_never_admitted_the_caller(&["192.0.2.0/24"], &["203.0.113.0/24"], &[], 22, false)]
#[case::ssh_on_another_port(&["198.51.100.0/24"], &["203.0.113.0/24"], &[], 2222, false)]
fn rules_that_would_shut_out_the_caller_are_noticed_before_they_close(
    #[case] held: &[&str],
    #[case] operators: &[&str],
    #[case] foreign: &[&str],
    #[case] port: u16,
    #[case] want: bool,
) -> Result<(), Box<dyn Error>> {
    let rules = |sources: &[&str]| sources.iter().map(|source| Ok(IngressRule { protocol: Protocol::Tcp(22.into()), source: source.parse()? })).collect::<Result<_, Box<dyn Error>>>();
    let observed = Firewall { ingress: rules(held)?, unmanaged: rules(foreign)?, ..Firewall::default() };
    let access = InternetAccess { operators: rules(operators)?, desired: rules(operators)?, ready: true, observed, guarded: BTreeMap::new() };
    assert_eq!(access.shuts_out("198.51.100.7".parse()?, NonZero::new(port).ok_or("a port")?), want, "{access:?}");
    Ok(())
}
