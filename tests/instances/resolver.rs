use core::num::NonZero;
use std::collections::BTreeMap;

use nonempty_collections::{nebts, nev};
use rstest::rstest;
use zirbana_document::catalog::{Member, MemberOverride};
use zirbana_document::category::Category;
use zirbana_document::definition::Document;
use zirbana_document::error::{DocumentError, Refusal, Subject};
use zirbana_document::host::{Os, Scope};
use zirbana_document::identity::{Id, ProcessReference};
use zirbana_document::local::Binary;
use zirbana_document::measure::Size;
use zirbana_document::names::Name;
use zirbana_document::process::{Attempts, Keep, Lifetime, Probe, Ready, Renew, Restart, Signal, Start, Stop};
use zirbana_plan::resources::resolved;

use super::Failure;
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
    let [search] = resources.containers.as_slice() else { panic!("expected the search container: {resources:?}") };
    let [sync] = resources.daemons.as_slice() else { panic!("expected the sync daemon: {resources:?}") };
    assert_eq!(search.id.name().as_ref(), "search");
    assert_eq!(search.image.to_string(), "docker.io/library/busybox:1.37.0");
    assert_eq!((search.lifetime.clone(), search.keep.start, search.keep.restart), (Lifetime::Stable, Start::Boot, Restart::Always));
    assert_eq!(sync.id.name().as_ref(), "sync");
    assert_eq!((sync.scope, sync.keep.start, sync.keep.restart), (Scope::User, Start::Login, Restart::OnFailure));
    assert_eq!(sync.command.program, "sync".parse()?);
    assert!(sync.command.arguments.is_empty());
    assert!(resources.instances.is_empty());
    Ok(())
}

#[test]
fn systemd_keeps_the_declared_limits_readiness_and_stop_behavior() -> Result<(), Failure> {
    let document = decode(include_str!("../fixtures/definitions/local-full/document.json"))?;
    let resources = resolved(&document, Os::Linux).map_err(Failure::Declaration)?;
    let [search] = resources.containers.as_slice() else { panic!("expected the search container: {resources:?}") };
    let jobs = resources.daemons.iter().map(|daemon| (daemon.id.name().as_ref(), daemon)).collect::<BTreeMap<_, _>>();
    assert_eq!(jobs.keys().copied().collect::<Vec<_>>(), ["net", "sync"]);
    let (sync, net) = (jobs["sync"], jobs["net"]);
    assert_eq!(sync.scope, Scope::System);
    assert_eq!(sync.command.program, "/opt/sync/sync".parse()?);
    assert_eq!(sync.command.arguments, ["--watch"]);
    assert_eq!(sync.binary, Binary::File("./bin/sync".to_owned()));
    assert_eq!(sync.cwd, Some("/srv/sync".parse()?));
    assert_eq!(sync.user, Some("sync".parse()?));
    assert_eq!((sync.limits.memory, sync.limits.cpus, sync.limits.files), (Some(Size(NonZero::<u64>::new(1_073_741_824).unwrap())), NonZero::new(2), NonZero::new(4096)));
    assert_eq!(sync.after.iter().map(|id| id.name().as_ref()).collect::<Vec<_>>(), ["net"]);
    assert_eq!(
        sync.keep,
        Keep {
            start: Start::Boot,
            restart: Restart::Always,
            attempts: Attempts::Count(NonZero::new(5).unwrap()),
            ready: Some(Ready::Notify),
            stop: Stop { signal: Some(Signal::Hup), within: "30s".parse()? },
        }
    );
    assert_eq!((net.scope, net.keep.start, net.keep.restart), (Scope::User, Start::Login, Restart::OnFailure));
    assert_eq!(search.command, Some(nev!["search".to_owned(), "--serve".to_owned()]));
    let log: zirbana_document::names::ContainerVariable = "LOG".parse()?;
    assert_eq!(search.env.get(&log).map(String::as_str), Some("warn"));
    assert_eq!(search.lifetime, Lifetime::Expiring { time: "2d".parse()?, renew: Some(Renew::Activity) });
    assert_eq!(search.keep.ready, Some(Ready::Probe { probe: Probe::Tcp(NonZero::new(7700).unwrap()), within: "30s".parse()? }));
    assert_eq!(search.keep.stop, Stop { signal: Some(Signal::Int), within: "1m".parse()? });
    assert_eq!(search.logs.max_size.0.get(), 100_000_000);
    Ok(())
}

// --- [APPS] ----------------------------------------------------------------------------

#[rstest]
#[case::default(Vec::new(), Member::Valkey)]
#[case::redis(vec![MemberOverride::Redis], Member::Redis)]
fn local_service_budgets_follow_their_owning_processes(#[values(Os::Macos, Os::Linux)] system: Os, #[case] members: Vec<MemberOverride>, #[case] cache: Member) -> Result<(), Failure> {
    let mut document = ported(3001, "")?;
    document.local.members = members;
    let resources = resolved(&document, system).map_err(Failure::Declaration)?;
    let got = resources
        .instances
        .iter()
        .map(|instance| {
            let [share] = instance.shares.as_slice() else { panic!("expected private service share: {instance:?}") };
            (instance.name().as_ref(), instance.category, instance.placed, share.owner.to_string(), share.replicas)
        })
        .collect::<Vec<_>>();
    let want = [
        ("main-app-portfolio-db", Category::RelationalDatabase, Member::Postgres, "portfolio.db".to_owned(), 2),
        ("cache-app-api-cache", Category::Cache, cache, "api.cache".to_owned(), 1),
        ("cache-app-portfolio-cache", Category::Cache, cache, "portfolio.cache".to_owned(), 2),
    ];
    assert_eq!(got.len(), want.len());
    want.iter().for_each(|expected| assert!(got.contains(expected), "{expected:?} absent from {got:?}"));

    Ok(())
}

#[rstest]
#[case::of_two_apps(3000, "", [("api", "web"), ("portfolio", "web")])]
#[case::of_one_app(3001, r#","admin":{"port":3000}"#, [("portfolio", "admin"), ("portfolio", "web")])]
fn processes_of_local_stating_one_port_are_refused_by_it(#[case] api: u16, #[case] more: &str, #[case] holders: [(&str, &str); 2]) -> Result<(), Failure> {
    let [first, second] = holders.map(|(app, name)| -> Result<Subject, Refusal> { Ok(Subject::Process(ProcessReference { app: Id::try_from(Name::try_new(app)?)?, process: Name::try_new(name)? })) });
    let want = nev![Refusal::Duplicate { subject: Subject::Port(const { NonZero::new(3000).unwrap() }), by: nebts![first?, second?] }];
    assert_eq!(resolved(&ported(api, more)?, Os::Linux), Err(want), "api on {api}, portfolio's more: {more}");
    Ok(())
}
