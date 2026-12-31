use core::cell::Cell;
use core::error::Error;
use core::fmt::Display;
use core::slice;
use core::time::Duration;
use std::collections::BTreeSet;
use std::io;

use itertools::Itertools;
use rustix::process::Signal;
use tokio::time::{Instant, timeout};
use url::Url;
use zirbana_accounts_tests::Outcome;
use zirbana_backup::Archive;
use zirbana_backup_tests::ArchiveStore;
use zirbana_declarations::{
    Backend, Cluster, Lifecycle, Machine, PlaceOnItem, Process, ProcessRun, Ready, ResourceKind, Stop, Visibility, app, backups, cluster, environment, external_zone, image, ingress, instance, k3s,
    kubernetes, place, postgres, route, volume,
};
use zirbana_deployment::requests::machines::TakenSnapshot;
use zirbana_docker_tests::SystemContainer;
use zirbana_k3s_tests::{Hosts, MODULES, NEWER, OLDER};
use zirbana_object_storage::servers::Engine;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_postgres::installation::PORT;

use super::paths::published;
use crate::support::deployment::{APPLY, Deployment, HOST};
use crate::support::fixtures::{eventually, eventually_within, settles, undisturbed};
use crate::support::machines::copies;
use crate::support::programs::{client, idle, kill_on_stop, site};
use crate::support::stores::{WRITER, bucket_of};
use crate::support::suppliers::Incus;
use crate::support::{BUSYBOX, Invocation, succeeded};

// --- [VALUES] --------------------------------------------------------------------------

const MOVING: Duration = Duration::from_mins(6);

const PATIENCE: Duration = Duration::from_secs(15);

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn converge<const MACHINES: usize>(shop: &Deployment<MACHINES>, backend: &Backend) -> Outcome {
    shop.declare(backend)?;
    shop.applied(&mut shop.engine(APPLY), MOVING).await?.whole()
}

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

async fn vote(server: &SystemContainer, names: [&str; 3], version: &impl Display) -> Outcome {
    let condition = |kind: &str| format!(r#"{{.status.conditions[?(@.type=="{kind}")].status}}"#);
    let node = ["{.metadata.name}", "{.status.nodeInfo.kubeletVersion}", &condition("EtcdIsVoter"), &condition("Ready"), "{.spec.unschedulable}"].join(" ");
    let nodes = format!(r#"get nodes --output=jsonpath='{{range .items[*]}}{node}{{"\n"}}{{end}}'"#);
    let expected = names.map(|name| format!("{name} {version} True True")).to_vec();
    settles(async || Ok(kubectl(server, &nodes)?.lines().map(|line| line.trim_end().to_owned()).collect_vec()), expected, "release of each member, whether it votes, is ready and takes no pods").await
}

// --- [FIXTURES] ------------------------------------------------------------------------

async fn beside_a_cluster<const MACHINES: usize>(purpose: &str, machines: [&str; MACHINES]) -> Outcome<(Deployment<MACHINES>, SystemContainer, Cluster)> {
    let installing = async {
        let hosts = Hosts::launch(["team"], &[NEWER]).await?;
        Ok::<_, Box<dyn Error + Send + Sync>>((hosts.kubeconfig("team").await?, hosts))
    };
    let (kubeconfig, hosts) = installing.await.map_err(|failure| -> Box<dyn Error> { failure })?;
    let team = hosts.system("team")?.clone();
    for component in ["coredns", "local-path-provisioner"] {
        kubectl(&team, &format!("wait --for=create deployment/{component} --namespace=kube-system --timeout=60s"))?;
        kubectl(&team, &format!("rollout status deployment {component} --namespace=kube-system --timeout=60s"))?;
    }
    let shop = Deployment::over(hosts.network.clone(), purpose, machines).await?.with_credentials([("ZIRBANA_CLUSTER_MAIN_KUBECONFIG", kubeconfig.as_str())]);
    let main = cluster("main", kubernetes().egress(format!("{}/32", team.address)));
    Ok((shop, team, main))
}

fn clustered<const MACHINES: usize>(shop: &Deployment<MACHINES>, version: &impl Display, members: &[Machine], entrance: &Machine) -> Backend {
    let (web, own) = (site("web", "page"), cluster("own", k3s(version.to_string(), members)));
    let production = environment("production").machines(members).networks(shop.office_of(members)).zone(external_zone(HOST)).ingress(ingress(entrance));
    shop.backend().apps(&web).environments(production.clusters(&own).routes(route(&web).visibility(Visibility::Private)).place(place(&web).on(&own).replicas(2)))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn an_app_moves_into_the_cluster_of_its_team_and_back_while_it_serves_and_leaves_what_others_have_there() -> Outcome {
    const SELL: &str = "app:shop/process:sell";
    const COUNT: &str = "app:shop/process:count";
    const LEND: &str = "app:books/process:lend";
    const READ: &str = "app:reader/process:read";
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
    const LENDS: &str = "mkdir -p /www && cat /proc/sys/kernel/random/uuid >/www/index.html && exec httpd -f -p 8080 -h /www";
    const READS: &str = r#"while :; do
            word=$(wget -q -T 5 -O - "$ZIRBANA_SHOP_URL" 2>/dev/null) || word=nobody
            echo "$word" >>/journal/answers
            sleep 0.2
        done"#;
    let (shop, team, main) = &beside_a_cluster("clusters", ["web", "data"]).await?;
    let [web, data] = &shop.machines;
    team.exec(&["k3s", "crictl", "pull", &ServiceEngine::Postgres.image().to_string()], "")?;
    kubectl(team, "create namespace neighbors")?;
    neighbor(team, "neighbors")?;
    let before = objects(team)?;

    let script = |script: &str| Process::new().entry(["sh", "-c", script]);
    let books = app("books", image(BUSYBOX)).processes("lend", script(LENDS).port(8080).keep(kill_on_stop().ready(Ready::tcp(8080))));
    let selling = script(SELLS).port(8080).keep(Lifecycle::new().ready(Ready::http("/")).drain("5s").stop(Stop::new().within("5s")));
    let silent = |within: &str| idle().port(8080).keep(kill_on_stop().ready(Ready::http("/").within(within)));
    let placed = |on: PlaceOnItem, sell: &Process| {
        let till = client("shop", ServiceEngine::Postgres).resources("db", postgres()).resources("books", &books);
        let till = till.processes("migrate", script(MIGRATE).run(ProcessRun::release())).processes("sell", sell).processes("count", script(COUNTS).keep(kill_on_stop()));
        let (sell, journal, rows) = (till.select("sell"), volume("journal"), instance(ResourceKind::Postgres, "rows").serves(&till));
        let reader = app("reader", image(BUSYBOX)).resources("shop", &sell).processes("read", script(READS).mounts("/journal", &journal).keep(kill_on_stop()));
        let places = [place(&rows).on(data), place(&books).on(web), place(&reader).on(web), place(&till).on(&on), place(&sell).on(&on).replicas(2)];
        let production = shop.with_entrance(web).clusters(main).instances(&rows).volumes(&journal).routes(route(&sell).visibility(Visibility::Private)).place(places);
        shop.backend().apps([&till, &books, &reader]).environments(production)
    };
    let standing = async || -> Outcome<_> { Ok((copies(&[web, data], SELL).await?, copies(&[web, data], COUNT).await?, [pods(team, "shop--sell-")?.len(), pods(team, "shop--count-")?.len()])) };
    let (on_machine, in_cluster) = ((vec![2, 0], vec![1, 0], [0, 0]), (vec![0, 0], vec![0, 0], [2, 1]));
    let lines = async |query: &str| -> Outcome<Vec<String>> { Ok(data.query("shop_db", query).await?.lines().map(str::to_owned).collect()) };
    let answers = async || lines("select concat_ws('|', word, failures) from answer order by number").await;
    let tasks = async || lines("select host(place) from task order by number").await;
    let heard = async || -> Outcome<Vec<String>> { Ok(web.inside(READ, "cat /journal/answers").await?.lines().map(str::to_owned).collect()) };
    let further = async || {
        let known = answers().await?.len();
        eventually(async || Ok((answers().await?.len() > known + 10).ok_or("the app gets no further answers")?)).await?;
        data.query("shop_db", "select host(place) from answer order by number desc limit 1").await
    };
    let [at_web, at_team] = [web.address(), team.address].map(|address| address.to_string());

    converge(shop, &placed(web.into(), &selling)).await?;
    settles(&standing, on_machine.clone(), "copies on machines and in the cluster").await?;
    let database = web.inside(COUNT, "printenv ZIRBANA_DB_URL").await?.parse::<Url>()?;
    assert_eq!(database.host_str(), Some("rows-pgbouncer"), "the app begins at the PgBouncer of its machine");
    eventually(async || Ok((heard().await?.last().map(String::as_str) == Some("sold")).ok_or("the reader hears nothing")?)).await?;
    assert_eq!(further().await?, at_web, "the caller begins on the machine");
    let (lent, begun) = (web.inside(LEND, "cat /www/index.html").await?, [answers().await?.len(), heard().await?.len()]);

    let moving = async {
        for within in ["20s", "15s"] {
            shop.declare(&placed(main.into(), &silent(within)))?;
            let refused = shop.applied(&mut shop.engine(APPLY), MOVING).await?;
            assert!(refused.failures().iter().any(|failure| failure.contains("app:shop")), "a version that never gets ready is named: {refused:?}");
            settles(&standing, on_machine.clone(), &format!("copies once a version that never got ready within {within} has left the cluster")).await?;
        }

        converge(shop, &placed(main.into(), &selling)).await?;
        settles(&standing, in_cluster.clone(), "copies after the move").await?;
        let [namespace, pod] = pods(team, "shop--count-")?.into_iter().next().ok_or("the caller does not run in the cluster")?;
        let given = kubectl(team, &format!("exec --namespace={namespace} {pod} -- printenv ZIRBANA_DB_URL"))?.parse::<Url>()?;
        let login = |url: &Url| [url.username(), url.password().unwrap_or_default(), url.path()].map(str::to_owned);
        assert_eq!(login(&given), login(&database), "the login and the database stay");
        let server = published(data, "instance:rows", PORT, data.address()).await?;
        let is_verified = given.query_pairs().any(|parameter| parameter == ("sslmode".into(), "verify-full".into()));
        let address = (given.host_str(), given.port(), is_verified);
        assert_eq!(address, (Some(server.ip().to_string().as_str()), Some(server.port()), true), "no PgBouncer is beside a program in a cluster, so it is led to the server itself");
        assert_eq!(further().await?, at_team, "the caller goes on from the cluster");
        let (ran, settled) = (tasks().await?, objects(team)?);
        converge(shop, &placed(main.into(), &selling)).await?;
        assert_eq!(objects(team)?, settled, "a second apply changes nothing in the cluster");

        neighbor(team, &namespace)?;
        converge(shop, &placed(web.into(), &selling)).await?;
        settles(&standing, on_machine.clone(), "copies after the return").await?;
        assert_eq!(further().await?, at_web, "the caller is back on the machine");
        assert_eq!(web.inside(COUNT, "printenv ZIRBANA_DB_URL").await?.parse::<Url>()?, database, "back on the machine, the app has the address it began with");
        converge(shop, &placed(main.into(), &selling)).await?;
        settles(&standing, in_cluster.clone(), "copies after another move").await?;
        Outcome::Ok((namespace, ran))
    };
    let (namespace, ran) = undisturbed(async || Ok((web.served(HOST).await? == "sold\n").ok_or("a visitor got another page")?), moving).await?;
    assert_eq!(ran.iter().dedup().collect_vec(), [&at_web, &at_team], "each version ran its task where it was released");
    assert_eq!(tasks().await?, ran, "a move alone repeats no release task");
    let [called, read] = [answers().await?.split_off(begun[0]), heard().await?.split_off(begun[1])];
    assert_eq!(called.into_iter().unique().collect_vec(), [format!("{lent}|0")], "no call of the app to a machine failed");
    assert_eq!(read.into_iter().unique().collect_vec(), ["sold"], "no call from a machine to the app failed");

    let neighbors = objects(team)?.into_iter().filter(|object| object.split(' ').nth(2).is_some_and(|name| name.starts_with("neighbor"))).collect::<BTreeSet<_>>();
    let destroy = async || shop.engine(&["destroy", "production", "--workloads", "--apply", "--json"]).within(MOVING).await;
    let removed = destroy().await?;
    settles(async || Ok(objects(team)?), &before | &neighbors, "objects while a neighbor stands in the namespace of the app").await?;
    assert!(String::from_utf8_lossy(&removed.stdout).contains("neighbor"), "the answer names who keeps the namespace: {removed:?}");
    kubectl(team, &format!("delete deployment,service neighbor --namespace={namespace} --cascade=foreground --timeout=60s"))?;
    succeeded(destroy().await?)?;
    settles(async || Ok(objects(team)?), before, "objects after the neighbor went as well").await?;
    assert_eq!(kubectl(team, &format!("get namespace {namespace} --ignore-not-found"))?, "", "the namespace goes once nobody else is in it");
    Ok(())
}

#[tokio::test]
async fn the_engine_installs_a_cluster_upgrades_it_takes_two_members_back_at_once_and_replaces_one_while_its_app_serves() -> Outcome {
    const SERVERS: [&str; 3] = ["other", "third", "web"];
    const FOUNDED: &str = "sha256sum </var/lib/rancher/k3s/server/token && k3s kubectl get node web --output=jsonpath='{.metadata.uid}'";
    let shop = Deployment::on("k3s", ["web", "other"]).await?;
    let [web, other] = &shop.machines;
    web.exec(&["bash", "-ec", MODULES])?;
    let incus = Incus::serve(&shop).await?;
    let (founder, members) = (web.handle(), [other.handle(), incus.ordered("third", Incus::IMAGE), web.handle()]);
    shop.declare(&clustered(&shop, &OLDER, slice::from_ref(&founder), &founder))?;
    let founding = shop.engine(APPLY).start()?;
    eventually_within(MOVING, async || Ok(web.exec(&["systemctl", "is-active", "--quiet", "k3s"])?)).await?;
    founding.signal_worker(Signal::KILL)?;
    founding.ended(MOVING).await?;
    let founded = eventually_within(MOVING, async || Ok(web.exec(&["sh", "-ec", FOUNDED])?)).await?;
    converge(&shop, &clustered(&shop, &OLDER, &members, &founder)).await?;
    assert_eq!(web.exec(&["sh", "-ec", FOUNDED])?, founded, "the cluster keeps its token and its first node, though the command that founded it died before it recorded either");

    let step = Cell::new(("the first release", Instant::now()));
    let begin = |name| step.set((name, Instant::now()));
    let visit = async || -> Outcome {
        let last = Cell::new(String::new());
        let page = async || -> Outcome { Ok((web.served(HOST).await? == "page").ok_or("a visitor got another page")?) };
        let visiting = eventually(async || page().await.inspect_err(|failure| last.set(format!("{failure:?}"))));
        timeout(PATIENCE, visiting).await.map_err(|_| {
            let ((name, since), found) = (step.get(), kubectl(&web.system, "get nodes,pods,endpointslices --all-namespaces --output=wide --request-timeout=10s"));
            format!("a visitor who tries again for {PATIENCE:?} gets no page, {:?} after {name}: {}\n{}", since.elapsed(), last.take(), found.unwrap_or_else(|error| error.to_string()))
        })?
    };
    visit().await?;
    vote(&web.system, SERVERS, &OLDER).await?;
    assert_eq!(copies(&[web], "app:web/process:web").await?, [0], "the app runs in the cluster");

    let changing = async {
        begin("the start of the upgrade");
        converge(&shop, &clustered(&shop, &NEWER, &members, &founder)).await?;
        vote(&web.system, SERVERS, &NEWER).await?;
        let machine = async |operation: &str, options: &[&str]| succeeded(shop.engine(&[&["machine", operation, "production"][..], options].concat()).within(MOVING).await?);
        begin("the drain of two members");
        machine("drain", &["machine:other"]).await?;
        machine("drain", &["machine:third"]).await?;
        begin("the return of both at once");
        let (one, another) = tokio::join!(machine("return", &["machine:other"]), machine("return", &["machine:third"]));
        one.and(another)?;
        vote(&web.system, SERVERS, &NEWER).await?;
        begin("the loss of `third`");
        incus.lose("third").await?;
        machine("replace", &["machine:third", "--apply"]).await?;
        begin("the replacement of `third`");
        vote(&web.system, SERVERS, &NEWER).await?;
        shop.applied(&mut shop.engine(APPLY), MOVING).await?.whole()
    };
    undisturbed(visit, changing).await
}

#[tokio::test]
async fn a_cluster_of_the_engine_returns_to_a_snapshot_with_its_app_and_keeps_its_node_when_the_machine_is_renamed() -> Outcome {
    let shop = Deployment::start("recovered").await?;
    let [web] = &shop.machines;
    web.exec(&["bash", "-ec", MODULES])?;
    let (server, machine, renamed) = (&web.system, web.handle(), web.called("edge").aliases("machine:web"));
    converge(&shop, &clustered(&shop, &NEWER, slice::from_ref(&machine), &machine)).await?;
    let serving = async || -> Outcome<_> {
        let marks = kubectl(server, "get configmaps --namespace=default --no-headers --output=custom-columns=:metadata.name")?;
        Ok((web.served(HOST).await?, marks.lines().filter(|mark| ["kept", "late"].contains(mark)).join(" "), pods(server, "web--web-")?.len()))
    };
    let expected = |marks: &str| ("page".to_owned(), marks.to_owned(), 2);
    settles(&serving, expected(""), "page, marks and pods after the first release").await?;
    kubectl(server, "create configmap kept")?;
    let TakenSnapshot { name, .. } = shop.answer(&["cluster", "snapshot", "production", "cluster:own"]).await?;
    kubectl(server, "create configmap late")?;

    let recover = async |applying: &[&str]| succeeded(shop.engine(&[&["cluster", "recover", "production", "cluster:own", &name][..], applying].concat()).within(MOVING).await?);
    recover(&[]).await?;
    assert_eq!(serving().await?, expected("kept late"), "the command shows what it does and changes nothing without `--apply`");
    let [namespace, _] = pods(server, "web--web-")?.into_iter().next().ok_or("the app does not run in the cluster")?;
    kubectl(server, &format!("delete namespace {namespace} --timeout=60s"))?;
    recover(&["--apply"]).await?;
    settles(&serving, expected("kept"), "page, marks and pods as they were at the snapshot").await?;

    let nodes = || kubectl(server, "get nodes --output=jsonpath='{range .items[*]}{.metadata.name} {.metadata.uid}{end}'");
    converge(&shop, &clustered(&shop, &NEWER, slice::from_ref(&machine), &machine)).await?;
    let before = nodes()?;
    converge(&shop, &clustered(&shop, &NEWER, slice::from_ref(&renamed), &renamed)).await?;
    assert_eq!(nodes()?, before, "a renamed machine keeps its node");
    Ok(())
}

#[tokio::test]
async fn files_archived_on_a_machine_come_back_in_a_cluster_and_those_of_the_cluster_on_a_machine() -> Outcome {
    let ((shop, team, main), stored) = (beside_a_cluster("notes", ["web"]).await?, ArchiveStore::start(Engine::Seaweedfs).await?);
    let (shop, team, main) = (&shop.with_credentials(WRITER), &team, &main);
    let ([web], files) = (&shop.machines, volume("notes").size("64MiB"));
    let notes = app("notes", image(BUSYBOX)).processes("keep", idle().mounts("/notes", &files));
    let books = site("books", "lent");
    let declaring = |on: Option<PlaceOnItem>| {
        let production = environment("production").machines(web).clusters(main).place(place(&books).on(web)).backup(backups(bucket_of(&stored)));
        match on {
            Some(on) => shop.backend().apps([&books, &notes]).environments(production.volumes(&files).place(place(&notes).on(on))),
            None => shop.backend().apps(&books).environments(production),
        }
    };
    let run = async |script: &str| -> Outcome<(&'static str, String)> {
        match pods(team, "notes--keep-")?.as_slice() {
            [] => Ok(("machine", web.inside(notes.address(), script).await?)),
            [[namespace, pod], ..] => Ok(("cluster", kubectl(team, &format!("exec --namespace={namespace} {pod} -- sh -c '{script}'"))?.trim().to_owned())),
        }
    };
    let held = async || run("cd /notes && for file in $(find * -type f | sort); do echo $file $(cat $file); done").await;
    let place_anew = async |on: PlaceOnItem| -> Outcome {
        converge(shop, &declaring(None)).await?;
        shop.engine(&["destroy", "production", "--delete", &files.address(), "--apply"]).text().await?;
        converge(shop, &declaring(Some(on))).await
    };
    let archive = async || -> Outcome<Archive> { Ok(shop.back_up(&[&files.address()]).await?.into_iter().exactly_one()?) };
    let restore = async |archive: &Archive| shop.restore(&[&files.address(), &archive.id.to_string()]).text().await;
    let holding = |place: &'static str, contents: &str| (place, contents.to_owned());

    converge(shop, &declaring(Some(web.into()))).await?;
    run("mkdir /notes/kept && echo first >/notes/kept/mark").await?;
    let first = archive().await?;

    place_anew(main.into()).await?;
    settles(&held, holding("cluster", ""), "files of a new volume").await?;
    run("echo second >/notes/later").await?;
    let second = archive().await?;
    restore(&first).await?;
    settles(&held, holding("cluster", "kept/mark first"), "files from the machine").await?;

    place_anew(web.into()).await?;
    restore(&second).await?;
    settles(&held, holding("machine", "later second"), "files from the cluster").await
}
