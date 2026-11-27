use core::num::NonZero;
use core::{assert_matches, iter};
use std::collections::{BTreeMap, BTreeSet, HashMap};

use bollard_stubs::models::{
    ContainerConfig, ContainerCreateBody, ContainerInspectResponse, EndpointSettings, HealthConfig, HostConfig, Mount, MountType, Network, NetworkingConfig, PortBinding, RestartPolicy,
    RestartPolicyNameEnum, Volume, VolumeCreateRequest,
};
use nonempty_collections::{NEVec, nebts, nev};
use rstest::rstest;
use secrecy::SecretString;
use zirbana_catalog::{Machine, Member, Server, Upload, machine};
use zirbana_document::Container;
use zirbana_planner::docker::{Change, Daemon, HeldError, Holder, Image, PartError, Project, Route, Steps, Store, Wanted, image, part, planned, project};
use zirbana_resolver::Keep;
use zirbana_types::{Category, ExecProbe, Generated, Kind, Name, Os, Ready, Refusal, Rule, Subject};

use crate::docker::{Failure, PIN, document, logs, pulled, resolved_of};
use crate::probe::{LOOP, http};

const PASSWORD: &str = "k3Rq8ZtV1mXc7NpW2yLb9HdF4sGj6Ua0";

const ACCESS_KEY_ID: &str = "AK7m2Qx9Zr4Vt1Lp8Wc3Nb6Hd5Fs0Gy";
const SECRET_ACCESS_KEY: &str = "Sk1n6Bm3Vc8Xz0Lk5Jh2Gf7Dd4Sa9Qw";
const KEY_ENCRYPTION_KEY: &str = "3f9a0c47e1b25d86a4c0f17e93b2d58c6e0a1f4b7c29d83e5f60a7b1c4d92e08";

const POSTGRES: &str = "sha256:c7182c9ecedafc144ab005e4706b00363e4159977f72769ce03e4ebb97304d56";
const VALKEY: &str = "ghcr.io/valkey-io/valkey:9.2.0@sha256:1c2b25b09f354c66fe994733acdf12fcfd4bdf6f3bd92b88a93a70378d884056";

fn kept() -> BTreeMap<Generated, SecretString> {
    [(Generated::Password, PASSWORD), (Generated::AccessKeyId, ACCESS_KEY_ID), (Generated::SecretAccessKey, SECRET_ACCESS_KEY), (Generated::KeyEncryptionKey, KEY_ENCRYPTION_KEY)]
        .into_iter()
        .map(|(secret, text)| (secret, text.into()))
        .collect()
}

fn loopback(pairs: &[(u16, u16)]) -> BTreeMap<NonZero<u16>, NonZero<u16>> { pairs.iter().filter_map(|(container, host)| Some((NonZero::new(*container)?, NonZero::new(*host)?))).collect() }

fn amd64() -> Daemon { Daemon { platform: "linux/amd64".to_owned(), store: Store::Containerd, loopback: true } }

fn built_routes(platform: &str, manifest: &str) -> NEVec<Route> {
    let build = Route::Build {
        dockerfile: include_str!("../../crates/catalog/src/postgres.Dockerfile"),
        base: "public.ecr.aws/docker/library/postgres:19@sha256:aaa10f7ba7328b4a221a6c3184d83eef885bd16bf1f6de864757863156b0a4d1",
        platform: platform.to_owned(),
        epoch: 1_795_573_162,
        tag: "ghcr.io/bsamiee/zirbana-postgres:19",
    };
    nev![Route::Registry(format!("ghcr.io/bsamiee/zirbana-postgres:19@{manifest}")), Route::Registry(format!("docker.io/bsamiee/zirbana-postgres:19@{manifest}")), build]
}

fn planned_part(category: Category, member: Member, instance: &str, ports: &[(u16, u16)], containers: &[Container<Keep>]) -> Result<Machine<Wanted>, Failure> {
    let instance = Name::try_new(instance)?;
    let machine = machine(category, member, &instance, &kept()).ok_or(Failure::Unformed)?;
    Ok(part(
        &Project { name: &project(&Name::try_new("tools")?), session: &project(&Name::try_new("tools")?) },
        &instance,
        &image(member, &amd64())?,
        machine,
        &loopback(ports),
        containers,
        Os::Linux,
    )?)
}

fn refused_of(category: Category, member: Member, instance: &str, containers: &[Container<Keep>]) -> Result<Option<NEVec<Refusal>>, Failure> {
    let ports = loopback(&[(5432, 49153), (6432, 49154), (6379, 49155), (8333, 49160)]);
    let instance = Name::try_new(instance)?;
    let machine = machine(category, member, &instance, &kept()).ok_or(Failure::Unformed)?;
    match part(&Project { name: &project(&Name::try_new("tools")?), session: &project(&Name::try_new("tools")?) }, &instance, &image(member, &amd64())?, machine, &ports, containers, Os::Linux) {
        Ok(Machine { server: _, pooler: _ }) => Ok(None),
        Err(PartError::Refused(refused)) => Ok(Some(refused)),
        Err(failed @ (PartError::Unported { container: _, port: _ } | PartError::Unbuilt { platform: _ } | PartError::Hash(_))) => Err(failed.into()),
    }
}

fn declared(name: &str) -> Result<Container<Keep>, Failure> { resolved_of(&document("tools", &format!(r#"{{"id":"container:{name}","image":"<image>"}}"#))?, Os::Linux) }

fn labels<const N: usize>(pairs: [(&str, &str); N]) -> HashMap<String, String> { pairs.into_iter().map(|(key, value)| (key.to_owned(), value.to_owned())).collect() }

fn held(alias: &str, hash: &str, digest: &str, uploads: Option<&str>) -> HashMap<String, String> {
    let name = format!("container:{alias}");
    let mut held = labels([
        ("zirbana.project", "tools.local"),
        ("zirbana.name", name.as_str()),
        ("zirbana.config-hash", hash),
        ("zirbana.image", digest),
        ("zirbana.lifetime", "ephemeral"),
        ("zirbana.session", "tools.local"),
        ("zirbana.engine", env!("CARGO_PKG_VERSION")),
    ]);
    held.extend(uploads.map(|uploads| ("zirbana.uploads".to_owned(), uploads.to_owned())));
    held
}

fn published(port: &str, host: &str) -> HashMap<String, Option<Vec<PortBinding>>> {
    HashMap::from([(port.to_owned(), Some(vec![PortBinding { host_ip: Some("127.0.0.1".to_owned()), host_port: Some(host.to_owned()) }]))])
}

fn mounted(instance: &str, target: &str) -> Vec<Mount> {
    vec![Mount { target: Some(target.to_owned()), source: Some(format!("zirbana.tools.local.{instance}")), typ: Some(MountType::VOLUME), ..Mount::default() }]
}

fn check(words: &[&str]) -> HealthConfig {
    let test = Some(iter::once(&"CMD").chain(words).map(|word| (*word).to_owned()).collect());
    HealthConfig { test, interval: Some(30_000_000_000), timeout: Some(5_000_000_000), retries: Some(3), start_period: Some(60_000_000_000), start_interval: Some(1_000_000_000) }
}

fn hosted(mounts: Option<Vec<Mount>>, port_bindings: HashMap<String, Option<Vec<PortBinding>>>) -> HostConfig {
    HostConfig {
        restart_policy: Some(RestartPolicy { name: Some(RestartPolicyNameEnum::NO), maximum_retry_count: Some(0) }),
        auto_remove: Some(true),
        log_config: Some(logs()),
        network_mode: Some("zirbana.tools.local".to_owned()),
        extra_hosts: Some(vec!["host.docker.internal:host-gateway".to_owned()]),
        mounts,
        port_bindings: Some(port_bindings),
        ..HostConfig::default()
    }
}

fn aliased(alias: &str) -> NetworkingConfig {
    let endpoint = EndpointSettings { aliases: Some(vec![alias.to_owned()]), ..EndpointSettings::default() };
    NetworkingConfig { endpoints_config: Some(HashMap::from([("zirbana.tools.local".to_owned(), endpoint)])) }
}

fn digest(pin: &str) -> &str { zirbana_catalog::digest(pin).unwrap_or(pin) }

fn holding(wanted: &Wanted) -> ContainerInspectResponse {
    ContainerInspectResponse {
        id: Some(format!("id-{}", wanted.name)),
        name: Some(format!("/{}", wanted.name)),
        config: Some(ContainerConfig { image: wanted.body.image.clone(), labels: wanted.body.labels.clone(), ..ContainerConfig::default() }),
        host_config: wanted.body.host_config.clone(),
        ..ContainerInspectResponse::default()
    }
}

// --- [CREATE_BODY]

#[test]
fn postgresql_server_reaches_docker_with_its_password_its_volume_and_its_kept_port() -> Result<(), Failure> {
    let hash = "2d6fe3d683fb23b223dcabe876004b3cf6a1efc26d6a5cf0b761a9b47b07d46a";
    let want = Wanted {
        name: "zirbana.tools.local.postgres".to_owned(),
        body: ContainerCreateBody {
            image: Some(POSTGRES.to_owned()),
            cmd: Some(["postgres", "-c", "shared_preload_libraries=pg_stat_statements,auto_explain,pg_textsearch", "-c", "auto_explain.log_min_duration=1s"].map(str::to_owned).into()),
            env: Some(vec![format!("POSTGRES_PASSWORD={PASSWORD}")]),
            exposed_ports: Some(vec!["5432/tcp".to_owned()]),
            healthcheck: Some(check(&["pg_isready", "--host=127.0.0.1", "--port=5432"])),
            stop_timeout: Some(10),
            labels: Some(held("postgres", hash, digest(POSTGRES), None)),
            networking_config: Some(aliased("postgres")),
            host_config: Some(hosted(Some(mounted("postgres", "/var/lib/postgresql")), published("5432/tcp", "49153"))),
            ..ContainerCreateBody::default()
        },
        started: true,
        helper: None,
        uploads: Vec::new(),
        routes: built_routes("linux/amd64", POSTGRES),
    };
    let part = planned_part(Category::RelationalDatabase, Member::Postgres, "postgres", &[(5432, 49153), (6432, 49154)], &[])?;
    assert_eq!(part.server, want, "the server of `postgres`");
    Ok(())
}

#[rstest]
#[case::arm64_containerd("linux/arm64", Store::Containerd, "sha256:5dc9978190a960d97093daa31428391acc282501de334a24f7b73d58063d901e")]
#[case::arm64_graph("linux/arm64", Store::Graph, "sha256:5e5d54b9ac26392d794171bbdb925fe095e926adf9a174b754381bacc3283e7d")]
#[case::amd64_graph("linux/amd64", Store::Graph, "sha256:7121fc0b7ec8fee44bfc28cfaba002f03de69761b927648dda27549fe2f9cb1f")]
fn postgresql_image_is_the_digest_its_dockers_store_names_its_platforms_image_by(#[case] platform: &str, #[case] store: Store, #[case] id: &str) -> Result<(), Failure> {
    let manifest = match platform {
        "linux/arm64" => "sha256:5dc9978190a960d97093daa31428391acc282501de334a24f7b73d58063d901e",
        _ => POSTGRES,
    };
    let want = Image { name: id.to_owned(), digest: id.to_owned(), routes: built_routes(platform, manifest) };
    assert_eq!(image(Member::Postgres, &Daemon { platform: platform.to_owned(), store, loopback: true })?, want, "{platform} on {store:?}");
    Ok(())
}

#[test]
fn part_on_a_platform_the_pin_builds_no_image_of_is_refused_naming_it() -> Result<(), Failure> {
    let riscv = Daemon { platform: "linux/riscv64".to_owned(), store: Store::Containerd, loopback: true };
    assert_matches!(image(Member::Postgres, &riscv), Err(PartError::Unbuilt { platform }) if platform == "linux/riscv64", "PostgreSQL on riscv64");
    assert_eq!(image(Member::Valkey, &riscv)?, Image { name: VALKEY.to_owned(), digest: digest(VALKEY).to_owned(), routes: nev![Route::Registry(VALKEY.to_owned())] }, "Valkey on riscv64");
    Ok(())
}

#[test]
fn pgbouncer_runs_beside_its_server_as_postgres_on_its_own_kept_port() -> Result<(), Failure> {
    let hash = "0f948af501014652fefa947367c73a1dc23295f5b2581bc5996458fbe5a8a289";
    let body = ContainerCreateBody {
        image: Some(POSTGRES.to_owned()),
        cmd: Some(vec!["pgbouncer".to_owned(), "/etc/pgbouncer/pgbouncer.ini".to_owned()]),
        user: Some("postgres".to_owned()),
        exposed_ports: Some(vec!["6432/tcp".to_owned()]),
        stop_timeout: Some(10),
        labels: Some(held("postgres-pgbouncer", hash, digest(POSTGRES), Some("f4a99b0dec4ee192d1812a5ca2643284df186ad33e1a33b944850c20c102e910"))),
        networking_config: Some(aliased("postgres-pgbouncer")),
        host_config: Some(hosted(None, published("6432/tcp", "49154"))),
        ..ContainerCreateBody::default()
    };
    let helper = ContainerCreateBody {
        image: Some(PIN.to_owned()),
        cmd: Some(["sh", "-c", LOOP, "60", "nc", "-z", "-w", "1", "127.0.0.1", "6432"].map(str::to_owned).into()),
        labels: Some(labels([("zirbana.project", "probe")])),
        host_config: Some(HostConfig { network_mode: Some("container:zirbana.tools.local.postgres-pgbouncer".to_owned()), log_config: Some(logs()), ..HostConfig::default() }),
        ..ContainerCreateBody::default()
    };
    let ini = concat!(
        "[databases]\n* = host=postgres port=5432\n\n",
        "[pgbouncer]\nlisten_addr = *\nauth_type = scram-sha-256\nauth_file = /etc/pgbouncer/userlist.txt\nauth_user = postgres\npool_mode = transaction\n",
        "ignore_startup_parameters = extra_float_digits\n",
    );
    let uploads = vec![
        Upload { path: "/etc/pgbouncer/pgbouncer.ini", uid: 999, gid: 999, bytes: ini.as_bytes().to_vec().into() },
        Upload { path: "/etc/pgbouncer/userlist.txt", uid: 999, gid: 999, bytes: format!("\"postgres\" \"{PASSWORD}\"\n").into_bytes().into() },
    ];
    let part = planned_part(Category::RelationalDatabase, Member::Postgres, "postgres", &[(5432, 49153), (6432, 49154)], &[])?;
    let want = Wanted { name: "zirbana.tools.local.postgres-pgbouncer".to_owned(), body, started: true, helper: Some(helper), uploads, routes: built_routes("linux/amd64", POSTGRES) };
    assert_eq!(part.pooler, Some(want), "the pooler of `postgres`");
    Ok(())
}

#[test]
fn valkey_cache_reaches_docker_with_its_acl_file_and_its_kept_port() -> Result<(), Failure> {
    let hash = "2a759fac7e68e4fce2db5e28aa80e0bec2ca6966368b395400dbdd5934ac7e86";
    let acl = "user default on #9f0a4b7e543c9cafd85b719bf7a989310a2902053ea6c7fcdad4600143cabede ~* &* +@all\n";
    let cmd = ["valkey-server", "--aclfile", "/data/users.acl", "--dir", "/data", "--maxmemory", "512mb", "--maxmemory-policy", "allkeys-lru", "--save", "", "--appendonly", "no"];
    let want = Wanted {
        name: "zirbana.tools.local.valkey-cache".to_owned(),
        body: ContainerCreateBody {
            image: Some(VALKEY.to_owned()),
            cmd: Some(cmd.map(str::to_owned).into()),
            env: Some(vec![format!("VALKEYCLI_AUTH={PASSWORD}")]),
            exposed_ports: Some(vec!["6379/tcp".to_owned()]),
            healthcheck: Some(check(&["valkey-cli", "-e", "ping"])),
            stop_timeout: Some(10),
            labels: Some(held("valkey-cache", hash, digest(VALKEY), Some("21aadfb88d7f079e0adf100ead3d3dde4583903a4bcfbab823a8be22eb1b6788"))),
            networking_config: Some(aliased("valkey-cache")),
            host_config: Some(hosted(Some(mounted("valkey-cache", "/data")), published("6379/tcp", "49155"))),
            ..ContainerCreateBody::default()
        },
        started: true,
        helper: None,
        uploads: vec![Upload { path: "/data/users.acl", uid: 999, gid: 999, bytes: acl.as_bytes().to_vec().into() }],
        routes: nev![Route::Registry(VALKEY.to_owned())],
    };
    let part = planned_part(Category::Cache, Member::Valkey, "valkey-cache", &[(6379, 49155)], &[])?;
    assert_eq!((part.server, part.pooler), (want, None), "the cache instance and its ACL file");
    Ok(())
}

#[test]
fn seaweedfs_reaches_docker_with_its_keys_and_takes_the_helper_its_image_holds_no_client_for() -> Result<(), Failure> {
    const SEAWEEDFS: &str = "ghcr.io/chrislusf/seaweedfs:4.55@sha256:7ca46aeae2f223b37e5d91593c17ab37738eec6df6ab69b48a0487f7643342b9";
    let hash = "31a29094f0c87f582515f66b71dab8f6ccf2ad674bb5bd8331f705a1a73e5adb";
    let cmd = [
        "server",
        "-s3",
        "-ip=127.0.0.1",
        "-ip.bind=0.0.0.0",
        "-s3.port=8333",
        "-volume.preStopSeconds=1",
        "-master.telemetry=false",
        "-s3.autoCreateBucket=false",
        "-s3.iam.readOnly=false",
        "-s3.allowedOrigins=",
        "-metricsPort=9327",
    ];
    let env = [format!("AWS_ACCESS_KEY_ID={ACCESS_KEY_ID}"), format!("AWS_SECRET_ACCESS_KEY={SECRET_ACCESS_KEY}"), format!("WEED_S3_SSE_KEK={KEY_ENCRYPTION_KEY}")];
    let body = ContainerCreateBody {
        image: Some(SEAWEEDFS.to_owned()),
        cmd: Some(cmd.map(str::to_owned).into()),
        env: Some(env.into()),
        exposed_ports: Some(vec!["8333/tcp".to_owned()]),
        stop_timeout: Some(10),
        labels: Some(held("seaweedfs", hash, digest(SEAWEEDFS), None)),
        networking_config: Some(aliased("seaweedfs")),
        host_config: Some(hosted(Some(mounted("seaweedfs", "/data")), published("8333/tcp", "49160"))),
        ..ContainerCreateBody::default()
    };
    let part = planned_part(Category::ObjectStorage, Member::Seaweedfs, "seaweedfs", &[(8333, 49160)], &[])?;
    let want = Wanted { name: "zirbana.tools.local.seaweedfs".to_owned(), body, started: true, helper: None, uploads: Vec::new(), routes: nev![Route::Registry(SEAWEEDFS.to_owned())] };
    assert_eq!(Wanted { helper: None, ..part.server.clone() }, want, "the server of `seaweedfs`");
    let probe = http("60", "http://127.0.0.1:8333/healthz");
    let namespace = probe.host_config.map(|host| HostConfig { network_mode: Some("container:zirbana.tools.local.seaweedfs".to_owned()), ..host });
    assert_eq!(part.server.helper, Some(ContainerCreateBody { host_config: namespace, ..probe }), "its helper");
    Ok(())
}

#[rstest]
#[case::postgresql(Category::RelationalDatabase, Member::Postgres, "postgres", &[(5432, 49153), (6432, 49154)], "POSTGRES_PASSWORD")]
#[case::valkey(Category::Cache, Member::Valkey, "valkey-cache", &[(6379, 49155)], "VALKEYCLI_AUTH")]
#[case::seaweedfs(Category::ObjectStorage, Member::Seaweedfs, "seaweedfs", &[(8333, 49160)], "WEED_S3_SSE_KEK")]
fn part_printed_for_debugging_names_its_variables_and_shows_none_of_their_secrets(
    #[case] category: Category,
    #[case] member: Member,
    #[case] instance: &str,
    #[case] ports: &[(u16, u16)],
    #[case] variable: &str,
) -> Result<(), Failure> {
    #[cfg_attr(dylint_lib = "rasm_lints", expect(stringified_error, reason = "What its `Debug` prints is the behavior under test, which shows no secret"))]
    let printed = format!("{:?}", planned_part(category, member, instance, ports, &[])?);
    let shown = [PASSWORD, ACCESS_KEY_ID, SECRET_ACCESS_KEY, KEY_ENCRYPTION_KEY].into_iter().filter(|secret| printed.contains(secret)).collect::<Vec<_>>();
    assert_eq!((printed.contains(variable), shown), (true, Vec::new()), "{member:?}: {printed}");
    Ok(())
}

#[rstest]
#[case::its_own(&[(6379, 49155)], "49155")]
#[case::beside_another_container_ports(&[(5432, 49153), (6379, 49170)], "49170")]
fn published_port_binds_loopback_at_the_port_the_store_kept_for_it(#[case] ports: &[(u16, u16)], #[case] host: &str) -> Result<(), Failure> {
    let part = planned_part(Category::Cache, Member::Valkey, "valkey-cache", ports, &[])?;
    let host_config = part.server.body.host_config.clone().unwrap_or_default();
    assert_eq!((host_config.port_bindings, part.server.body.exposed_ports), (Some(published("6379/tcp", host)), Some(vec!["6379/tcp".to_owned()])), "ports kept: {ports:?}");
    Ok(())
}

#[rstest]
#[case::none_kept(Category::Cache, Member::Valkey, "valkey-cache", &[], "valkey-cache", 6379)]
#[case::another_ports_alone(Category::Cache, Member::Valkey, "valkey-cache", &[(5432, 49153)], "valkey-cache", 6379)]
#[case::the_poolers_lacked(Category::RelationalDatabase, Member::Postgres, "postgres", &[(5432, 49153)], "postgres-pgbouncer", 6432)]
fn container_port_the_store_kept_no_loopback_port_for_refuses_the_part(
    #[case] category: Category,
    #[case] member: Member,
    #[case] instance: &str,
    #[case] ports: &[(u16, u16)],
    #[case] container: &str,
    #[case] port: u16,
) {
    assert_matches!(
        planned_part(category, member, instance, ports, &[]),
        Err(Failure::Part(PartError::Unported { container: refused, port: unported })) if refused.to_string() == container && unported.get() == port,
        "ports kept: {ports:?}"
    );
}

#[rstest]
#[case::first(49155, "2a759fac7e68e4fce2db5e28aa80e0bec2ca6966368b395400dbdd5934ac7e86")]
#[case::next(49156, "661b8f031e26624aab6e95d7c379cb62cbb05346bb40d89404f6944d592c914d")]
fn kept_port_reaches_the_config_hash(#[case] port: u16, #[case] hash: &str) -> Result<(), Failure> {
    let part = planned_part(Category::Cache, Member::Valkey, "valkey-cache", &[(6379, port)], &[])?;
    assert_eq!(part.server.body.labels.as_ref().and_then(|labels| labels.get("zirbana.config-hash")).map(String::as_str), Some(hash), "{port} kept");
    Ok(())
}

#[test]
fn part_on_a_mac_reaches_this_computer_through_its_guest_alone() -> Result<(), Failure> {
    let instance = Name::try_new("valkey-cache")?;
    let on = |system| -> Result<Wanted, Failure> {
        let form = machine(Category::Cache, Member::Valkey, &instance, &kept()).ok_or(Failure::Unformed)?;
        Ok(part(
            &Project { name: &project(&Name::try_new("tools")?), session: &project(&Name::try_new("tools")?) },
            &instance,
            &image(Member::Valkey, &amd64())?,
            form,
            &loopback(&[(6379, 49155)]),
            &[],
            system,
        )?
        .server)
    };
    let (linux, mac) = (on(Os::Linux)?, on(Os::Macos)?);
    let host = |wanted: &Wanted| wanted.body.host_config.clone().unwrap_or_default();
    assert_eq!(host(&mac), HostConfig { extra_hosts: None, ..host(&linux) }, "the part's host config on a Mac");
    Ok(())
}

#[test]
fn part_whose_body_the_canonicalizer_refuses_fails_as_a_hash() -> Result<(), Failure> {
    let instance = Name::try_new("valkey-cache")?;
    let form = machine(Category::Cache, Member::Valkey, &instance, &kept()).ok_or(Failure::Unformed)?;
    let within = serde_path_to_error::deserialize(serde_json::Value::from("104d 5h 59m 59s 254ms 740us 993ns"))?;
    let form = Machine { server: Server { ready: Ready::Exec(ExecProbe { exec: nev!["true".to_owned()], within }), ..form.server }, ..form };
    let refused = part(
        &Project { name: &project(&Name::try_new("tools")?), session: &project(&Name::try_new("tools")?) },
        &instance,
        &image(Member::Valkey, &amd64())?,
        form,
        &loopback(&[(6379, 49155)]),
        &[],
        Os::Linux,
    );
    assert_matches!(refused, Err(PartError::Hash(error)) if error.classify() == serde_json::error::Category::Data, "a start period of 2^53 + 1 ns");
    Ok(())
}

// --- [NAMES]

#[rstest]
#[case::the_servers(&["postgres"], vec![("postgres", "postgres")])]
#[case::the_poolers(&["postgres-pgbouncer"], vec![("postgres-pgbouncer", "postgres")])]
#[case::both(&["postgres", "postgres-pgbouncer"], vec![("postgres", "postgres"), ("postgres-pgbouncer", "postgres")])]
fn declared_container_under_a_name_of_a_part_refuses_the_part_naming_both(#[case] names: &[&str], #[case] refused: Vec<(&str, &str)>) -> Result<(), Failure> {
    let containers = names.iter().map(|name| declared(name)).collect::<Result<Vec<_>, _>>()?;
    let thing = |kind, name: &str| Name::try_new(name).map(|name| Subject::Thing { kind, name });
    let want = refused
        .iter()
        .map(|(container, instance)| Ok(Refusal::Duplicate { subject: thing(Kind::Container, container)?, by: nebts![thing(Kind::Container, container)?, thing(Kind::Instance, instance)?] }));
    let want = NEVec::try_from_vec(want.collect::<Result<Vec<_>, Failure>>()?);
    assert_eq!(refused_of(Category::RelationalDatabase, Member::Postgres, "postgres", &containers)?, want, "declared containers {names:?}");
    Ok(())
}

#[rstest]
#[case::another_instances_names(Category::Cache, Member::Valkey, "valkey-cache", &["postgres", "postgres-pgbouncer"])]
#[case::names_its_own_begin_or_end(Category::RelationalDatabase, Member::Postgres, "postgres", &["postgres-replica", "postgres-pgbouncer2", "pgbouncer"])]
fn declared_container_under_no_name_of_a_part_refuses_nothing(#[case] category: Category, #[case] member: Member, #[case] instance: &str, #[case] names: &[&str]) -> Result<(), Failure> {
    let containers = names.iter().map(|name| declared(name)).collect::<Result<Vec<_>, _>>()?;
    assert_eq!(refused_of(category, member, instance, &containers)?, None, "`{instance}` beside {names:?}");
    Ok(())
}

#[rstest]
#[case::longest(53, None)]
#[case::one_past(54, Some(format!("{}-pgbouncer", "p".repeat(54))))]
fn pooler_name_holds_63_characters_and_one_past_is_refused(#[case] letters: usize, #[case] found: Option<String>) -> Result<(), Failure> {
    let want = found.map(|found| nev![Refusal::Value { rule: Rule::Name, found }]);
    assert_eq!(refused_of(Category::RelationalDatabase, Member::Postgres, &"p".repeat(letters), &[])?, want, "an instance of {letters} letters");
    Ok(())
}

// --- [STEPS]

fn held_volume(instance: &str) -> Volume {
    let name = format!("container:{instance}");
    Volume { name: format!("zirbana.tools.local.{instance}"), labels: labels([("zirbana.project", "tools.local"), ("zirbana.name", name.as_str())]), ..Volume::default() }
}

fn steps(wanted: &[Wanted], parts: &[Machine<Wanted>], observed: &[ContainerInspectResponse], networks: &[Network], volumes: &[Volume]) -> Result<Steps, Failure> {
    let Steps { prepared, wanted, pooled, cleared } = planned(&project(&Name::try_new("tools")?), wanted, parts, observed, networks, &[], volumes).map_err(Failure::Held)?;
    let sort = |changes: Vec<Change>| crate::docker::sorted(changes);
    Ok(Steps { prepared: sort(prepared), wanted: sort(wanted), pooled: sort(pooled), cleared: sort(cleared) })
}

fn volume(instance: &str) -> Change {
    let name = format!("container:{instance}");
    let body = VolumeCreateRequest { labels: Some(labels([("zirbana.project", "tools.local"), ("zirbana.name", name.as_str())])), ..VolumeCreateRequest::default() };
    Change::CreateVolume { name: format!("zirbana.tools.local.{instance}"), body }
}

fn listed() -> Network { Network { name: Some("zirbana.tools.local".to_owned()), labels: Some(labels([("zirbana.project", "tools.local")])), ..Network::default() } }

#[test]
fn part_takes_its_volume_and_network_first_then_its_server_then_its_pooler() -> Result<(), Failure> {
    let postgres = planned_part(Category::RelationalDatabase, Member::Postgres, "postgres", &[(5432, 49153), (6432, 49154)], &[])?;
    let pooler = postgres.pooler.clone().ok_or(Failure::Containers(1))?;
    let own = Change::Pull(Image { name: POSTGRES.to_owned(), digest: POSTGRES.to_owned(), routes: built_routes("linux/amd64", POSTGRES) });
    let pulls = [own, pulled(PIN, digest(PIN))];
    let want = Steps {
        prepared: crate::docker::sorted(iter::chain(pulls, [Change::CreateNetwork(crate::docker::bridge("tools")), volume("postgres")]).collect()),
        wanted: vec![Change::Create(postgres.server.clone())],
        pooled: vec![Change::Create(pooler)],
        cleared: vec![],
    };
    assert_eq!(steps(&[], &[postgres], &[], &[], &[])?, want, "`postgres` on a Docker holding nothing");
    Ok(())
}

#[test]
fn volume_docker_holds_is_kept_and_a_part_held_as_wanted_is_left() -> Result<(), Failure> {
    let cache = planned_part(Category::Cache, Member::Valkey, "valkey-cache", &[(6379, 49155)], &[])?;
    let want = Steps { wanted: vec![Change::Unchanged { name: "zirbana.tools.local.valkey-cache".to_owned() }], ..Steps::default() };
    let (held, other) = (holding(&cache.server), Volume { name: "zirbana.tools.local.old".to_owned(), ..Volume::default() });
    assert_eq!(steps(&[], &[cache], &[held], &[listed()], &[held_volume("valkey-cache"), other])?, want, "the cache held, beside a volume of no label");
    Ok(())
}

#[rstest]
#[case::another_file(Some("0".repeat(64)))]
#[case::no_record_of_its_files(None)]
fn part_whose_files_docker_holds_another_record_of_is_recreated(#[case] uploads: Option<String>) -> Result<(), Failure> {
    let cache = planned_part(Category::Cache, Member::Valkey, "valkey-cache", &[(6379, 49155)], &[])?;
    let held = holding(&cache.server);
    let labels =
        cache.server.body.labels.clone().map(|labels| labels.into_iter().filter(|(key, _)| key != "zirbana.uploads").chain(uploads.clone().map(|hash| ("zirbana.uploads".to_owned(), hash))).collect());
    let held = ContainerInspectResponse { config: Some(ContainerConfig { labels, ..held.config.unwrap_or_default() }), ..held };
    let want = Steps { prepared: vec![pulled(VALKEY, digest(VALKEY))], wanted: vec![Change::Recreate(cache.server.clone())], ..Steps::default() };
    assert_eq!(steps(&[], &[cache], &[held], &[listed()], &[held_volume("valkey-cache")])?, want, "files held as {uploads:?}");
    Ok(())
}

#[rstest]
#[case::unlabelled(&[])]
#[case::another_projects(&[("zirbana.project", "shop.local"), ("zirbana.name", "container:valkey-cache")])]
fn volume_of_a_wanted_name_held_outside_the_project_refuses_the_plan(#[case] held: &[(&str, &str)]) -> Result<(), Failure> {
    let cache = planned_part(Category::Cache, Member::Valkey, "valkey-cache", &[(6379, 49155)], &[])?;
    let volume = Volume { name: "zirbana.tools.local.valkey-cache".to_owned(), labels: held.iter().map(|(key, value)| ((*key).to_owned(), (*value).to_owned())).collect(), ..Volume::default() };
    let want = NEVec::new(HeldError { name: "zirbana.tools.local.valkey-cache".to_owned(), holder: Holder::Volume });
    let refused = planned(&project(&Name::try_new("tools")?), &[], &[cache], &[], &[listed()], &[], &[volume]);
    assert_eq!(refused, Err(want), "volume labelled {held:?}");
    let words = "the name `zirbana.tools.local.valkey-cache` is held by a volume, which the engine did not make: remove it, and run again";
    assert_eq!(refused.err().map(|refusals| refusals.first().to_string()).as_deref(), Some(words), "volume labelled {held:?}");
    Ok(())
}

#[test]
fn declared_containers_and_parts_are_planned_alike_in_one_plan() -> Result<(), Failure> {
    let search = crate::docker::search("", Os::Linux)?;
    let cache = planned_part(Category::Cache, Member::Valkey, "valkey-cache", &[(6379, 49155)], &[])?;
    let pulls = [pulled("<image>", crate::docker::DIGEST), pulled(VALKEY, digest(VALKEY))];
    let want = Steps {
        prepared: crate::docker::sorted(iter::chain(pulls, [volume("valkey-cache")]).collect()),
        wanted: crate::docker::sorted(vec![Change::Create(search.clone()), Change::Create(cache.server.clone())]),
        pooled: vec![],
        cleared: vec![],
    };
    assert_eq!(steps(&[search], &[cache], &[], &[listed()], &[])?, want, "`search` and the cache");
    Ok(())
}

#[rstest]
#[case::neither_held(&[], &["valkey-cache", "valkey-key-value"])]
#[case::the_caches_held(&["valkey-cache"], &["valkey-key-value"])]
fn each_part_takes_the_volume_docker_lacks_of_its_own(#[case] held: &[&str], #[case] made: &[&str]) -> Result<(), Failure> {
    let cache = planned_part(Category::Cache, Member::Valkey, "valkey-cache", &[(6379, 49155)], &[])?;
    let kept = planned_part(Category::KeyValue, Member::Valkey, "valkey-key-value", &[(6379, 49156)], &[])?;
    let volumes = held.iter().map(|instance| held_volume(instance)).collect::<Vec<_>>();
    let want = Steps {
        prepared: iter::once(pulled(VALKEY, digest(VALKEY))).chain(made.iter().map(|instance| volume(instance))).collect(),
        wanted: vec![Change::Create(cache.server.clone()), Change::Create(kept.server.clone())],
        ..Steps::default()
    };
    let parts = vec![cache, kept];
    assert_eq!(steps(&[], &parts, &[], &[listed()], &volumes)?, want, "the cache and the kept key-value data, volumes held: {held:?}");
    Ok(())
}

#[rstest]
#[case::beside_a_declared_container(true)]
#[case::alone(false)]
fn apply_leaves_a_part_its_session_holds_and_the_network_it_joins(#[case] beside: bool) -> Result<(), Failure> {
    let (search, cache) = (crate::docker::search("", Os::Linux)?, planned_part(Category::Cache, Member::Valkey, "valkey-cache", &[(6379, 49155)], &[])?);
    let wanted = beside.then(|| search.clone()).into_iter().collect::<Vec<_>>();
    let observed = [holding(&search), holding(&cache.server)].into_iter().skip(usize::from(!beside)).collect::<Vec<_>>();
    let unchanged = beside.then(|| Change::Unchanged { name: search.name.clone() }).into_iter().collect();
    assert_eq!(steps(&wanted, &[], &observed, &[listed()], &[held_volume("valkey-cache")])?, Steps { wanted: unchanged, ..Steps::default() }, "beside `search`: {beside}");
    Ok(())
}

#[test]
fn ports_a_held_part_publishes_are_the_ports_the_store_keeps_free_of_a_bind() -> Result<(), Failure> {
    let postgres = planned_part(Category::RelationalDatabase, Member::Postgres, "postgres", &[(5432, 49153), (6432, 49154)], &[])?;
    let cache = planned_part(Category::Cache, Member::Valkey, "valkey-cache", &[(6379, 49155)], &[])?;
    let pooler = postgres.pooler.as_ref().ok_or(Failure::Containers(1))?;
    let held = [holding(&postgres.server), holding(pooler), holding(&cache.server), holding(&crate::docker::search("", Os::Linux)?)];
    assert_eq!(zirbana_planner::docker::published(&held).into_iter().map(NonZero::get).collect::<BTreeSet<_>>(), BTreeSet::from([49153, 49154, 49155]), "the server, its pooler, and the cache, held");
    Ok(())
}
