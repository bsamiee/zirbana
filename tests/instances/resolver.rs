use core::num::NonZero;
use std::collections::BTreeMap;

use itertools::Itertools;
use nonempty_collections::{nebts, nev};
use rstest::rstest;
use zirbana_document::catalog::{Member, MemberOverride};
use zirbana_document::category::Category;
use zirbana_document::definition::Document;
use zirbana_document::definition::DocumentError;
use zirbana_document::error::{Refusal, Subject};
use zirbana_document::host::{Os, Scope};
use zirbana_document::local::Binary;
use zirbana_document::measure::Size;
use zirbana_document::process::{Attempts, Keep, Lifetime, Probe, Ready, Renew, Restart, Signal, Start, Stop};
use zirbana_plan::resources::resolved;

use super::{Failure, process};
use crate::document::decode;

fn ported(api: u16, more: &str) -> Result<Document, DocumentError> {
    decode(&format!(
        r#"{{"schema":"<version>","backend":"tools","apps":[
        {{"id":"app:portfolio","source":{{"node":{{"folder":"./apps/portfolio"}}}},"needs":{{"db":{{"postgres":{{}}}},"cache":"cache"}},
            "processes":{{"web":{{"port":3000}},"work":{{}}{more}}}}},
        {{"id":"app:api","source":{{"node":{{"folder":"./apps/api"}}}},"needs":{{"cache":"cache"}},"processes":{{"web":{{"port":{api}}}}}}},
        {{"id":"app:docs","source":{{"node":{{"folder":"./apps/docs"}}}}}}]}}"#
    ))
}

// --- [SUPERVISION] ---------------------------------------------------------------------

#[rstest]
fn local_defaults_follow_the_native_lifetime_and_job_scope(#[values(Os::Macos, Os::Linux)] system: Os) -> Result<(), Failure> {
    let document = decode(include_str!("../fixtures/definitions/local-bare/document.json"))?;
    let resources = resolved(&document, system).map_err(Failure::Declaration)?;
    let actual_containers = resources
        .containers
        .iter()
        .map(|search| (search.id.name().as_ref(), search.image.to_string(), &search.lifetime, search.keep.start, search.keep.restart))
        .collect::<Vec<_>>();
    assert_eq!(actual_containers, [("search", "docker.io/library/busybox:1.37.0".to_owned(), &Lifetime::Stable, Start::Boot, Restart::Always)]);
    let actual_daemons = resources
        .daemons
        .iter()
        .map(|sync| (sync.id.name().as_ref(), sync.scope, sync.keep.start, sync.keep.restart, sync.command.program.as_ref(), sync.command.arguments.as_slice()))
        .collect::<Vec<_>>();
    assert_eq!(actual_daemons, [("sync", Scope::User, Start::Login, Restart::OnFailure, "sync", [].as_slice())]);
    Ok(())
}

#[test]
fn systemd_keeps_the_declared_limits_readiness_and_stop_behavior() -> Result<(), Failure> {
    let document = decode(include_str!("../fixtures/definitions/local-full/document.json"))?;
    let resources = resolved(&document, Os::Linux).map_err(Failure::Declaration)?;
    let [search] = resources.containers.as_slice() else {
        assert_eq!(resources.containers.iter().map(|container| container.id.name().as_ref()).collect::<Vec<_>>(), ["search"], "expected the search container: {resources:?}");
        return Err(Failure::Missing("the search container"));
    };
    let jobs = resources.daemons.iter().map(|daemon| (daemon.id.name().as_ref(), daemon)).collect::<BTreeMap<_, _>>();
    assert_eq!(jobs.keys().copied().collect::<Vec<_>>(), ["net", "sync"]);
    let sync = jobs.get("sync").copied().ok_or(Failure::Missing("the sync daemon"))?;
    let net = jobs.get("net").copied().ok_or(Failure::Missing("the net daemon"))?;
    assert_eq!(sync.scope, Scope::System);
    assert_eq!(sync.command.program, "/opt/sync/sync".parse()?);
    assert_eq!(sync.command.arguments, ["--watch"]);
    assert_eq!(sync.binary, Binary::File("./bin/sync".to_owned()));
    assert_eq!(sync.cwd, Some("/srv/sync".parse()?));
    assert_eq!(sync.user, Some("sync".parse()?));
    assert_eq!((sync.limits.memory, sync.limits.cpus, sync.limits.files), (Some(Size(const { NonZero::<u64>::new(1_073_741_824).unwrap() })), NonZero::new(2), NonZero::new(4096)));
    assert_eq!(sync.after.iter().map(|id| id.name().as_ref()).collect::<Vec<_>>(), ["net"]);
    assert_eq!(
        sync.keep,
        Keep {
            start: Start::Boot,
            restart: Restart::Always,
            attempts: Attempts::Count(const { NonZero::new(5).unwrap() }),
            ready: Some(Ready::Notify),
            stop: Stop { signal: Some(Signal::Hup), within: "30s".parse()? },
        }
    );
    assert_eq!((net.scope, net.keep.start, net.keep.restart), (Scope::System, Start::Boot, Restart::OnFailure));
    assert_eq!(search.command, Some(nev!["search".to_owned(), "--serve".to_owned()]));
    let log: zirbana_document::names::ContainerVariable = "LOG".parse()?;
    assert_eq!(search.env.get(&log).map(String::as_str), Some("warn"));
    assert_eq!(search.lifetime, Lifetime::Expiring { time: "2d".parse()?, renew: Some(Renew::Activity) });
    assert_eq!(search.keep.ready, Some(Ready::Probe { probe: Probe::Tcp(const { NonZero::new(7700).unwrap() }), within: "30s".parse()? }));
    assert_eq!(search.keep.stop, Stop { signal: Some(Signal::Int), within: "1m".parse()? });
    assert_eq!(search.logs.max_size.0.get(), 100_000_000);
    Ok(())
}

// --- [APPS] ----------------------------------------------------------------------------

#[rstest]
#[case::default(Vec::new(), Member::Valkey)]
#[case::redis(vec![MemberOverride::Redis], Member::Redis)]
fn local_service_budgets_follow_their_owning_processes(#[values(Os::Macos, Os::Linux)] system: Os, #[case] members: Vec<MemberOverride>, #[case] cache: Member) -> Result<(), Failure> {
    let mut document = ported(3001, r#","prepare":{"once":true},"publish":{"once":true}"#)?;
    document.local.members = members;
    let resources = resolved(&document, system).map_err(Failure::Declaration)?;
    let got = resources
        .instances
        .iter()
        .map(|instance| (instance.name().as_ref(), instance.category, instance.placed, instance.shares.iter().map(|share| (share.owner.to_string(), share.replicas)).collect::<Vec<_>>()))
        .sorted_unstable()
        .collect::<Vec<_>>();
    let want = [
        ("cache-app-api-cache", Category::Cache, cache, vec![("api.cache".to_owned(), 1)]),
        ("cache-app-portfolio-cache", Category::Cache, cache, vec![("portfolio.cache".to_owned(), 3)]),
        ("main-app-portfolio-db", Category::RelationalDatabase, Member::Postgres, vec![("portfolio.db".to_owned(), 3)]),
    ];
    assert_eq!(got, want, "{system:?}");
    Ok(())
}

#[rstest]
#[case::across_apps(3000, "", [("api", "web"), ("portfolio", "web")])]
#[case::within_an_app(3001, r#","admin":{"port":3000}"#, [("portfolio", "admin"), ("portfolio", "web")])]
fn local_port_conflicts_identify_both_processes(#[case] api: u16, #[case] more: &str, #[case] holders: [(&str, &str); 2]) -> Result<(), Failure> {
    let [first, second] = holders.map(|(app, name)| process(app, name).map(Subject::Process));
    let want = nev![Refusal::Duplicate { subject: Subject::Port(const { NonZero::new(3000).unwrap() }), by: nebts![first?, second?] }];
    assert_eq!(resolved(&ported(api, more)?, Os::Linux), Err(want), "api on {api}, portfolio's more: {more}");
    Ok(())
}
