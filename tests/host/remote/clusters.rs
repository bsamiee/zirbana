use core::cell::Cell;
use core::error::Error;
use core::fmt::Display;
use core::iter;
use core::time::Duration;
use std::collections::BTreeSet;
use std::io;
use std::process::Output;

use itertools::Itertools;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::time::{Instant, timeout};
use uuid::Uuid;
use zirbana_accounts_tests::Outcome;
use zirbana_docker_tests::SystemContainer;
use zirbana_k3s_tests::{Hosts, MODULES, NEWER, OLDER};
use zirbana_placement::catalog::ServiceEngine;

use super::backups::{archived_at, archives, finished, in_an_hour, run_in};
use super::lost_machines::copies;
use crate::support::checkout::with;
use crate::support::deployment::{APPLY, Deployment, answering, app, eventually, internet, run_to_end, undisturbed};
use crate::support::machines::Machine;
use crate::support::stores::archive_store;
use crate::support::suppliers::Incus;
use crate::support::{BUSYBOX, Report, succeeded};

// --- [VALUES] --------------------------------------------------------------------------

const MOVING: Duration = Duration::from_mins(6);

const PATIENCE: Duration = Duration::from_secs(15);

const TOLD: &str = "told";

const HOST: &str = "example.org";

const SELL: &str = "app:shop/process:sell";

const COUNT: &str = "app:shop/process:count";

const LEND: &str = "app:books/process:lend";

const READ: &str = "app:reader/process:read";

const SERVE: &str = "app:web/process:serve";

const KEEP: &str = "app:notes/process:keep";

const NOTES: &str = "volume:notes";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Snapshot {
    name: String,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [KUBERNETES]

fn kubectl(server: &SystemContainer, command: &str) -> io::Result<String> { server.exec(&["sh", "-ec", &format!("k3s kubectl {command}")], "") }

fn pods(server: &SystemContainer, program: &str) -> io::Result<Vec<[String; 2]>> {
    let listed = kubectl(server, "get pods --all-namespaces --field-selector=status.phase=Running --no-headers --output=custom-columns=:metadata.namespace,:metadata.name")?;
    let pods = listed.lines().filter_map(|line| line.split_ascii_whitespace().map(str::to_owned).collect_array());
    Ok(pods.filter(|[_, name]: &[String; 2]| name.starts_with(program)).collect())
}

fn objects(server: &SystemContainer) -> io::Result<BTreeSet<String>> {
    const KINDS: &str = "deployments,services,secrets,pods,persistentvolumeclaims,poddisruptionbudgets";
    let columns = "custom-columns=:kind,:metadata.namespace,:metadata.name,:metadata.uid";
    Ok(kubectl(server, &format!("get {KINDS} --all-namespaces --no-headers --output={columns}"))?.lines().map(|line| line.split_ascii_whitespace().join(" ")).collect())
}

fn neighbor(server: &SystemContainer, namespace: &str) -> io::Result<()> {
    kubectl(server, &format!("create deployment neighbor --namespace={namespace} --image={BUSYBOX} -- sleep infinity"))?;
    kubectl(server, &format!("expose deployment neighbor --namespace={namespace} --port=80"))?;
    kubectl(server, &format!("rollout status deployment neighbor --namespace={namespace} --timeout=60s")).map(drop)
}

fn nodes(server: &SystemContainer) -> io::Result<BTreeSet<String>> {
    const STATES: &str =
        r#"get nodes --output=jsonpath='{range .items[*]}{.metadata.name}{" "}{.status.nodeInfo.kubeletVersion}{range .status.conditions[?(@.status=="True")]}{" "}{.type}{end}{"\n"}{end}'"#;
    let state = |line: &str| {
        let mut words = line.split_ascii_whitespace();
        let [name, version] = words.next_array()?;
        Some(format!("{name} {version} {}", words.sorted_unstable().format(" ")))
    };
    Ok(kubectl(server, STATES)?.lines().filter_map(state).collect())
}

fn behind(server: &SystemContainer, program: &str) -> String {
    const ENDPOINTS: &str = r#"{range .items[*].endpoints[*]}{.nodeName}{" ready="}{.conditions.ready}{" terminating="}{.conditions.terminating}{"\n"}{end}"#;
    let of_program = format!("--all-namespaces --selector=app.kubernetes.io/name={program}");
    let asked = [
        ("Nodes", "get nodes --output=wide".to_owned()),
        ("Pods", format!("get pods {of_program} --output=wide")),
        ("Behind the service", format!("get endpointslices {of_program} --output=jsonpath='{ENDPOINTS}'")),
    ];
    let told = asked.map(|(subject, question)| {
        let answer = kubectl(server, &format!("{question} --request-timeout=10s")).unwrap_or_else(|error| error.to_string());
        format!("{subject}:\n{answer}")
    });
    told.join("\n")
}

async fn vote(server: &SystemContainer, names: [&str; 3], version: &impl Display) -> Outcome {
    let expected = BTreeSet::from(names.map(|name| format!("{name} {version} EtcdIsVoter Ready")));
    let reported = eventually(async || {
        let found = nodes(server)?;
        Ok((found == expected).ok_or_else(|| format!("the cluster reports {found:?} in place of {expected:?}"))?)
    });
    reported.await
}

// --- [RELEASES]

async fn applied<const MACHINES: usize>(shop: &Deployment<MACHINES>) -> Outcome<Report> {
    let applied = run_to_end(shop.engine(APPLY).envs(internet()), MOVING).await.map_err(|error| format!("{}: {error}", shop.project.name))?;
    fs_err::write(shop.path(TOLD), &applied.stderr)?;
    Report::read(&applied)
}

async fn explained<const MACHINES: usize>(shop: &Deployment<MACHINES>, failure: Box<dyn Error>) -> Box<dyn Error> {
    let told = fs_err::read_to_string(shop.path(TOLD)).unwrap_or_else(|error| error.to_string());
    let status = shop.engine(&["release", "status", "production"]).output().await.map_or_else(|error| error.to_string(), |status| String::from_utf8_lossy(&status.stdout).into_owned());
    format!("{failure}\n{status}\nThe last apply told:\n{told}").into()
}

async fn page(entrance: &Machine, expected: &str) -> Outcome {
    let page = entrance.served(HOST).await?;
    Ok((page.trim() == expected).ok_or_else(|| format!("a visitor got {page:?}"))?)
}

// --- [FIXTURES] ------------------------------------------------------------------------

async fn team() -> Outcome<(Hosts, String)> {
    let installing = async {
        let hosts = Hosts::launch(["team"], &[NEWER]).await?;
        let (kubeconfig, server) = (hosts.kubeconfig("team").await?, hosts.system("team")?);
        ["coredns", "local-path-provisioner"].iter().try_for_each(|component| {
            kubectl(server, &format!("wait --for=create deployment/{component} --namespace=kube-system --timeout=60s"))?;
            kubectl(server, &format!("rollout status deployment {component} --namespace=kube-system --timeout=60s")).map(drop)
        })?;
        Ok::<_, Box<dyn Error + Send + Sync>>((hosts, kubeconfig))
    };
    installing.await.map_err(|failure| -> Box<dyn Error> { failure })
}

fn seller(sell: &Value) -> Value {
    const MIGRATE: &str = r#"psql "$ZIRBANA_DB_URL" -X --set=ON_ERROR_STOP=1 -c "
        create table if not exists task (number bigint generated always as identity, place inet not null default inet_client_addr());
        create table if not exists answer (number bigint generated always as identity, word text not null, failures integer not null, place inet not null default inet_client_addr());
        insert into task default values""#;
    const COUNTS: &str = r#"export PGCONNECT_TIMEOUT=2 failures=0 address=${ZIRBANA_BOOKS_URL#*://}
        address=${address%/}
        while :; do
            word=$(timeout 2 bash -c 'exec 3<>"/dev/tcp/${0%:*}/${0##*:}" && printf "GET / HTTP/1.0\r\n\r\n" >&3 && tail -n 1 <&3' "$address") &&
                psql "$ZIRBANA_DB_URL" -Xqc "insert into answer (word, failures) values ('$word', $failures)" && failures=0 || failures=$((failures + 1))
            sleep 0.1
        done"#;
    let processes = json!({
        "migrate": { "entry": ["sh", "-c", MIGRATE], "run": "release" },
        "sell": sell,
        "count": { "entry": ["sh", "-c", COUNTS], "keep": { "stop": { "signal": "KILL" } } }
    });
    let resources = json!({ "db": { "postgres": {} }, "books": { "process": LEND } });
    json!({ "id": "app:shop", "source": { "image": { "reference": ServiceEngine::Postgres.image().to_string() } }, "resources": resources, "processes": processes })
}

fn selling() -> Value {
    const SELLS: &str = r#"exec /nix/store/*-perl-5*[0-9]/bin/perl -MIO::Socket::INET -e '
        my $listener = IO::Socket::INET->new(LocalPort => 8080, Listen => 64, ReuseAddr => 1) or die $!;
        $SIG{TERM} = sub { exit };
        while (my $client = $listener->accept) {
            while (<$client>) { last if /^\r?\n$/ }
            my $page = `psql "\$ZIRBANA_DB_URL" -XAtc "select count(*) > 0 from task"` eq "t\n" ? "sold\n" : "";
            my $status = $page ? "200 OK" : "503 Service Unavailable";
            print $client "HTTP/1.1 $status\r\nConnection: close\r\nContent-Length: ", length($page), "\r\n\r\n", $page;
            close $client;
        }'"#;
    json!({ "entry": ["sh", "-c", SELLS], "port": 8080, "keep": { "ready": { "http": "/" }, "drain": "5s", "stop": { "within": "5s" } } })
}

fn beside() -> [Value; 2] {
    const LENDS: &str = "mkdir -p /www && cat /proc/sys/kernel/random/uuid >/www/index.html && exec httpd -f -p 8080 -h /www";
    const READS: &str = r#"while :; do
            word=$(wget -q -T 5 -O - "$ZIRBANA_SHOP_URL" 2>/dev/null) || word=nobody
            echo "$word" >>/journal/answers
            sleep 0.2
        done"#;
    let read = json!({ "entry": ["sh", "-c", READS], "mounts": { "/journal": "volume:journal" }, "keep": { "stop": { "signal": "KILL" } } });
    let lend = with(answering("lent"), &json!({ "entry": ["sh", "-c", LENDS] }));
    [app("books", &json!({}), &json!({ "lend": lend })), app("reader", &json!({ "shop": { "process": SELL } }), &json!({ "read": read }))]
}

fn identities(machines: &[&str]) -> Vec<String> { machines.iter().map(|machine| format!("machine:{machine}")).collect() }

fn office<const MACHINES: usize>(shop: &Deployment<MACHINES>, machines: &[&str]) -> Value {
    let subnet = shop.network.subnet().to_string();
    json!([{ "id": "network:office", "blocks": [subnet], "subnets": [{ "cidr": subnet, "machines": identities(machines) }] }])
}

fn routed(target: &str) -> Value {
    json!({ "zone": { "externalZone": { "id": format!("zone:{HOST}") } }, "ingress": { "entrances": "machine:web" }, "routes": [{ "target": target, "visibility": "private" }] })
}

fn installed(version: &impl Display, servers: &[&str]) -> Value {
    json!({
        "clusters": [{ "id": "cluster:own", "distribution": { "k3s": { "version": version.to_string(), "servers": identities(servers) } } }],
        "place": [{ "workload": SERVE, "on": "cluster:own", "replicas": 2 }]
    })
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn an_app_moves_into_the_cluster_of_its_team_and_back_while_it_serves_and_leaves_what_others_have_there() -> Outcome {
    let (hosts, kubeconfig) = team().await?;
    let team = hosts.system("team")?;
    let postgres = ServiceEngine::Postgres.image().to_string();
    team.exec(&["k3s", "crictl", "pull", &postgres], "")?;
    kubectl(team, "create namespace neighbors")?;
    neighbor(team, "neighbors")?;
    let before = objects(team)?;
    let mut shop = Deployment::over(hosts.network.clone(), "clusters", ["web", "data"]).await?;
    shop.credentials.insert("ZIRBANA_CLUSTER_MAIN_KUBECONFIG".to_owned(), kubeconfig);
    let [web, data] = &shop.machines;
    let define = |place: &str, sell: &Value| {
        let environment = json!({
            "networks": office(&shop, &["web", "data"]),
            "clusters": [{ "id": "cluster:main", "distribution": { "kubernetes": { "egress": [format!("{}/32", team.address)] } } }],
            "instances": [{ "id": "instance:rows", "service": "postgres", "serves": ["app:shop"] }],
            "volumes": [{ "id": "volume:journal" }],
            "place": [
                { "workload": "instance:rows", "on": "machine:data" },
                { "workload": "app:books", "on": "machine:web" },
                { "workload": "app:reader", "on": "machine:web" },
                { "workload": "app:shop", "on": place },
                { "workload": SELL, "on": place, "replicas": 2 }
            ]
        });
        shop.define(&Value::from_iter(iter::once(seller(sell)).chain(beside())), &with(environment, &routed(SELL)))
    };
    let on_machines = async || -> Outcome<[usize; 2]> { Ok([copies(&[web, data], SELL).await?.into_iter().sum(), copies(&[web, data], COUNT).await?.into_iter().sum()]) };
    let in_cluster = || -> Outcome<[usize; 2]> { Ok([pods(team, "shop--sell-")?.len(), pods(team, "shop--count-")?.len()]) };
    let stands = async |machines: [usize; 2], cluster: [usize; 2]| {
        let found = eventually(async || {
            let found = (on_machines().await?, in_cluster()?);
            Ok((found == (machines, cluster)).ok_or_else(|| format!("the copies stand at {found:?} in place of {:?}", (machines, cluster)))?)
        });
        match found.await {
            Err(failure) => Err(explained(&shop, failure).await),
            found => found,
        }
    };
    let answers = async || -> Outcome<Vec<String>> { Ok(data.query("shop_db", "select concat_ws('|', word, failures) from answer order by number").await?.lines().map(str::to_owned).collect()) };
    let further = async || {
        let (before, place) = (answers().await?.len(), "select host(place) from answer order by number desc limit 1");
        eventually(async || Ok((answers().await?.len() > before + 10).ok_or("the app gets no further answers")?)).await?;
        data.query("shop_db", place).await
    };
    let journal = async || -> Outcome<Vec<String>> { Ok(run_in(web, READ, "cat /journal/answers").await?.lines().map(str::to_owned).collect()) };
    let tasks = async || -> Outcome<Vec<String>> { Ok(data.query("shop_db", "select host(place) from task order by number").await?.lines().map(str::to_owned).collect()) };
    let [at_web, at_team] = [web.address(), team.address].map(|address| address.to_string());

    define("machine:web", &selling())?;
    applied(&shop).await?.whole()?;
    stands([2, 1], [0, 0]).await?;
    let database = run_in(web, COUNT, "printenv ZIRBANA_DB_URL").await?;
    eventually(async || Ok((journal().await?.last().map(String::as_str) == Some("sold")).ok_or("the reader hears nothing")?)).await?;
    assert_eq!(further().await?, at_web, "the caller begins on the machine");
    let (lent, begun) = (run_in(web, LEND, "cat /www/index.html").await?, [answers().await?.len(), journal().await?.len()]);

    let moving = async {
        define("cluster:main", &with(selling(), &json!({ "entry": ["sleep", "infinity"], "keep": { "ready": { "http": "/", "within": "20s" } } })))?;
        let refused = applied(&shop).await?;
        assert!(refused.failures.iter().any(|failure| failure.contains("app:shop")), "a version that never gets ready is named: {refused:?}");
        assert_eq!(on_machines().await?, [2, 1], "the version on the machine stays when the next one never gets ready");
        eventually(async || Ok((in_cluster()? == [0, 0]).ok_or("the failed version stays in the cluster")?)).await?;

        define("cluster:main", &selling())?;
        applied(&shop).await?.whole()?;
        stands([0, 0], [2, 1]).await?;
        let [namespace, pod] = pods(team, "shop--count-")?.into_iter().next().ok_or("the caller does not run in the cluster")?;
        assert_eq!(kubectl(team, &format!("exec --namespace={namespace} {pod} -- printenv ZIRBANA_DB_URL"))?, database, "the address and login of the database stay");
        assert_eq!(further().await?, at_team, "the caller goes on from the cluster");
        let ran = tasks().await?;
        let settled = objects(team)?;
        applied(&shop).await?.whole()?;
        assert_eq!(objects(team)?, settled, "a second apply changes nothing in the cluster");

        neighbor(team, &namespace)?;
        define("machine:web", &selling())?;
        applied(&shop).await?.whole()?;
        stands([2, 1], [0, 0]).await?;
        assert_eq!(further().await?, at_web, "the caller is back on the machine");
        define("cluster:main", &selling())?;
        applied(&shop).await?.whole()?;
        stands([0, 0], [2, 1]).await?;
        Ok::<_, Box<dyn Error>>((namespace, ran))
    };
    let (namespace, ran) = undisturbed(async || page(web, "sold").await, moving).await?;
    assert_eq!(ran.iter().dedup().collect::<Vec<_>>(), [&at_web, &at_team], "each version ran its task where it was released");
    assert_eq!(tasks().await?, ran, "a move alone repeats no release task");
    let [called, read] = [answers().await?.split_off(begun[0]), journal().await?.split_off(begun[1])];
    assert_eq!(called.into_iter().unique().collect::<Vec<_>>(), [format!("{lent}|0")], "no call of the app to a machine failed");
    assert_eq!(read.into_iter().unique().collect::<Vec<_>>(), ["sold"], "no call from a machine to the app failed");

    let neighbors = objects(team)?.into_iter().filter(|object| object.split(' ').nth(2).is_some_and(|name| name.starts_with("neighbor"))).collect::<BTreeSet<_>>();
    let destroy = async || -> Outcome<Output> { Ok(timeout(MOVING, shop.engine(&["destroy", "production", "--workloads", "--apply", "--json"]).output()).await??) };
    let holds = async |expected: &BTreeSet<String>| {
        let left = eventually(async || {
            let found = objects(team)?;
            Ok((found == *expected).ok_or_else(|| format!("the cluster still holds {:?} and lacks {:?}", &found - expected, expected - &found))?)
        });
        left.await
    };
    let removed = destroy().await?;
    holds(&(&before | &neighbors)).await?;
    assert!(String::from_utf8_lossy(&removed.stdout).contains("neighbor"), "the answer names who keeps the namespace: {removed:?}");
    kubectl(team, &format!("delete deployment,service neighbor --namespace={namespace} --cascade=foreground --timeout=60s"))?;
    succeeded(destroy().await?)?;
    holds(&before).await?;
    assert_eq!(kubectl(team, &format!("get namespace {namespace} --ignore-not-found"))?, "", "the namespace goes once nobody else is in it");
    Ok(())
}

#[tokio::test]
async fn the_engine_installs_a_cluster_upgrades_it_and_replaces_a_member_while_its_app_serves() -> Outcome {
    const SERVERS: [&str; 3] = ["other", "third", "web"];
    let shop = Deployment::on("k3s", ["web", "other"]).await?;
    let [web, _] = &shop.machines;
    web.exec(&["bash", "-ec", MODULES])?;
    let incus = Incus::serve(&shop).await?;
    let define = |version| {
        let machines = shop.machines.each_ref().map(Machine::declaration).into_iter().chain([incus.order("third")]).collect::<Vec<_>>();
        let environment = with(json!({ "machines": machines, "networks": office(&shop, &SERVERS) }), &routed(SERVE));
        shop.define(&json!([app("web", &json!({}), &json!({ "serve": answering("page") }))]), &with(environment, &installed(version, &SERVERS)))
    };
    define(&OLDER)?;
    applied(&shop).await?.whole()?;
    let step = Cell::new(("the first release", Instant::now()));
    let begin = |name| step.set((name, Instant::now()));
    let visit = async || -> Outcome {
        let last = Cell::new(String::new());
        let visiting = eventually(async || page(web, "page").await.inspect_err(|failure| last.set(format!("{failure:?}"))));
        timeout(PATIENCE, visiting).await.map_err(|_| {
            let (name, since) = step.get();
            let (elapsed, failure, found) = (since.elapsed(), last.take(), behind(&web.system, "web--serve"));
            format!("a visitor who tries again for {PATIENCE:?} gets no page, {elapsed:?} after {name}: {failure}\n{found}")
        })?
    };
    visit().await?;
    vote(&web.system, SERVERS, &OLDER).await?;
    assert_eq!(copies(&[web], SERVE).await?, [0], "the app runs in the cluster");

    let changing = async {
        begin("the start of the upgrade");
        define(&NEWER)?;
        applied(&shop).await?.whole()?;
        vote(&web.system, SERVERS, &NEWER).await?;
        begin("the loss of `third`");
        incus.lose("third").await?;
        let mut replacing = shop.engine(&["machine", "replace", "production", "machine:third", "--apply", "--json"]);
        succeeded(timeout(MOVING, replacing.envs(internet()).output()).await??)?;
        begin("the replacement of `third`");
        vote(&web.system, SERVERS, &NEWER).await?;
        applied(&shop).await?.whole()
    };
    undisturbed(visit, changing).await
}

#[tokio::test]
async fn a_cluster_of_the_engine_returns_to_a_snapshot_with_its_app() -> Outcome {
    let shop = Deployment::start("recovered").await?;
    let [web] = &shop.machines;
    web.exec(&["bash", "-ec", MODULES])?;
    let environment = with(json!({ "networks": office(&shop, &["web"]) }), &routed(SERVE));
    shop.define(&json!([app("web", &json!({}), &json!({ "serve": answering("page") }))]), &with(environment, &installed(&NEWER, &["web"])))?;
    applied(&shop).await?.whole()?;
    eventually(async || page(web, "page").await).await?;
    let server = &web.system;
    kubectl(server, "create configmap kept")?;
    let Snapshot { name } = shop.answer(&["cluster", "snapshot", "production", "own"]).await?;
    kubectl(server, "create configmap late")?;
    let [namespace, _] = pods(server, "web--serve-")?.into_iter().next().ok_or("the app does not run in the cluster")?;
    kubectl(server, &format!("delete namespace {namespace} --timeout=60s"))?;

    let recover = async |applying: &[&str]| succeeded(timeout(MOVING, shop.engine(&[&["cluster", "recover", "production", "own", &name, "--json"][..], applying].concat()).output()).await??);
    let marks = || {
        kubectl(server, "get configmaps --namespace=default --no-headers --output=custom-columns=:metadata.name").map(|marks| marks.lines().filter(|mark| ["kept", "late"].contains(mark)).join(" "))
    };
    recover(&[]).await?;
    assert_eq!(marks()?, "kept late", "the command shows what it does and changes nothing without `--apply`");
    recover(&["--apply"]).await?;
    let returned = eventually(async || {
        page(web, "page").await?;
        let found = (marks()?, pods(server, "web--serve-")?.len());
        Ok((found == ("kept".to_owned(), 2)).ok_or_else(|| format!("the cluster is not as it was at the snapshot: {found:?}"))?)
    });
    returned.await?;
    applied(&shop).await?.whole()
}

#[tokio::test]
async fn files_archived_on_a_machine_come_back_in_a_cluster_and_those_of_the_cluster_on_a_machine() -> Outcome {
    const MACHINE: &str = "machine:web";
    const CLUSTER: &str = "cluster:main";
    let (hosts, kubeconfig) = team().await?;
    let team = hosts.system("team")?;
    let (_storage, endpoint, [writer, _]) = archive_store("archives", false).await?;
    let mut shop = Deployment::over(hosts.network.clone(), "notes", ["web"]).await?;
    shop.credentials.insert("ZIRBANA_CLUSTER_MAIN_KUBECONFIG".to_owned(), kubeconfig);
    let [web] = &shop.machines;
    let define = |on: Option<&str>| {
        let keep = json!({ "keep": { "entry": ["sleep", "infinity"], "mounts": { "/notes": NOTES }, "keep": { "stop": { "signal": "KILL" } } } });
        let apps = iter::chain([app("books", &json!({}), &json!({ "lend": answering("lent") }))], on.map(|_| app("notes", &json!({}), &keep)));
        let places = iter::chain([json!({ "workload": "app:books", "on": MACHINE })], on.map(|on| json!({ "workload": "app:notes", "on": on })));
        let environment = json!({
            "clusters": [{ "id": CLUSTER, "distribution": { "kubernetes": { "egress": [format!("{}/32", team.address)] } } }],
            "volumes": on.iter().map(|_| json!({ "id": NOTES, "size": "64MiB" })).collect::<Vec<_>>(),
            "place": places.collect::<Vec<_>>(),
            "backup": archived_at(&endpoint)
        });
        shop.define(&Value::from_iter(apps), &environment)
    };
    let stand = async |on: &str| -> Outcome {
        define(None)?;
        applied(&shop).await?.whole()?;
        succeeded(finished(shop.engine(&["destroy", "production", "--delete", NOTES, "--apply"]), writer).await?)?;
        define(Some(on))?;
        applied(&shop).await?.whole()?;
        Ok(())
    };
    let run = async |on: &str, script: &str| -> Outcome<String> {
        if on == MACHINE {
            return run_in(web, KEEP, script).await;
        }
        let [namespace, pod] = pods(team, "notes--keep-")?.into_iter().next().ok_or("the app does not run in the cluster")?;
        Ok(kubectl(team, &format!("exec --namespace={namespace} {pod} -- sh -c '{script}'"))?.trim().to_owned())
    };
    let archive = async || -> Outcome<Uuid> { Ok(archives(shop.engine(&["backup", "create", "--json", "production", "--resource", NOTES]), writer).await?.into_iter().exactly_one()?.id) };
    let restore = async |archive: Uuid| -> Outcome {
        let (archive, until) = (archive.to_string(), in_an_hour());
        succeeded(finished(shop.engine(&["backup", "restore", "production", "--resource", NOTES, "--archive", &archive, "--keep-until", &until, "--apply"]), writer).await?).map(drop)
    };
    let holds = async |on: &str, expected: &str| {
        let read = async || {
            let found = run(on, "cd /notes && for file in $(find * -type f | sort); do echo $file $(cat $file); done").await?;
            Ok((found == expected).ok_or_else(|| format!("{on} holds {found:?}"))?)
        };
        eventually(read).await
    };

    define(Some(MACHINE))?;
    applied(&shop).await?.whole()?;
    run(MACHINE, "mkdir /notes/kept && echo first >/notes/kept/mark").await?;
    let first = archive().await?;

    stand(CLUSTER).await?;
    holds(CLUSTER, "").await?;
    run(CLUSTER, "echo second >/notes/later").await?;
    let second = archive().await?;
    restore(first).await?;
    holds(CLUSTER, "kept/mark first").await?;

    stand(MACHINE).await?;
    restore(second).await?;
    holds(MACHINE, "later second").await
}
