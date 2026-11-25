//! The plan of a development part (slice S5 of `docs/research/phase-06-plan.md`): what Docker must hold for one instance of a member on this
//! computer, its containers' create bodies, its volume, its published loopback ports, and its session label, planned beside the declared
//! containers of `local` by the one `planned`, with no Docker and no clock.
//!
//! Interface these tests are written against, in `zirbana_planner::docker`, beside the one `tests/src/docker.rs` states:
//! - `part(backend: &Name, instance: &Name, member: Member, machine: Machine, ports: &BTreeMap<u16, u16>, containers: &[Container<Keep>], system: Os)
//!   -> Result<Machine<Wanted>, PartError>`: each container of the part as `wanted` gives a declared one, under the secrets its `machine` holds
//!   and the loopback port the store kept for each container port, or each declared container that takes one of its names
//! - `PartError::{Refused(NEVec<Refusal>), Hash(serde_json::Error)}`
//! - `planned(.., wanted: &[Wanted], parts: &[Machine<Wanted>], .., volumes: &BTreeSet<String>)`, each volume Docker holds by its name, and
//!   `Steps { prepared, wanted, pooled, cleared }`, a pooler's change in `pooled`, which runs once every server of `wanted` is ready
//! - `Change::CreateVolume { name: String, body: VolumeCreateRequest }`, the body naming no volume, as `Update` holds its container's name
//!
//! Expected values are literals of decisions 213, 214, 216, 254, 259 to 270, 284, 360 to 362, 378, 449, 457 to 460, 482 with 512, 494, and 524
//! of `DESIGN.md` section 16, row 08 of its section 08.2 table of kept things, and finding 4.3 of `research/behind/docker-api-150-newest.md`,
//! each hash computed by hand over RFC 8785 bytes. Owed elsewhere: the files a part's containers read at their first start, the bind of a kept
//! port before a create, and the port Docker drew, read back, all the driver's (slice S6); the shares on a part (slices S7 to S9); and the
//! instance's name, which the caller derives under decision 270 (slice S2).

use core::iter;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use bollard_stubs::models::{
    ContainerConfig, ContainerCreateBody, ContainerInspectResponse, EndpointSettings, HealthConfig, HostConfig, Mount, MountType, Network, NetworkingConfig, PortBinding, RestartPolicy,
    RestartPolicyNameEnum, VolumeCreateRequest,
};
use nonempty_collections::{NEVec, nebts, nev};
use rstest::rstest;
use secrecy::SecretString;
use zirbana_catalog::{Category, Machine, Member, machine};
use zirbana_document::Container;
use zirbana_planner::docker::{Change, PartError, Steps, Wanted, network, part, planned};
use zirbana_resolver::{Keep, Os};
use zirbana_types::{Generated, Kind, Name, Refusal, Rule, Subject};

use crate::docker::{Failure, PIN, document, logs, resolved_of};
use crate::probe::{curl, split};

/// The instance's generated password, 32 letters and digits (decision 286).
const PASSWORD: &str = "k3Rq8ZtV1mXc7NpW2yLb9HdF4sGj6Ua0";

/// SeaweedFS's admin key and secret, each 32 letters and digits, and its key-encryption key, 32 bytes as 64 hex digits (decisions 266 and 286).
const ACCESS_KEY_ID: &str = "AK7m2Qx9Zr4Vt1Lp8Wc3Nb6Hd5Fs0Gy";
const SECRET_ACCESS_KEY: &str = "Sk1n6Bm3Vc8Xz0Lk5Jh2Gf7Dd4Sa9Qw";
const KEY_ENCRYPTION_KEY: &str = "3f9a0c47e1b25d86a4c0f17e93b2d58c6e0a1f4b7c29d83e5f60a7b1c4d92e08";

/// Each member's pin as `crates/catalog/src/*.pin` writes it on 2026-11-24: PostgreSQL's stock image by the tag's digest until slice S1 (decision
/// 512), and Valkey's on the GitHub Container Registry (decision 524).
const POSTGRES: &str = "postgres:19@sha256:aaa10f7ba7328b4a221a6c3184d83eef885bd16bf1f6de864757863156b0a4d1";
const VALKEY: &str = "ghcr.io/valkey-io/valkey:9.2.0@sha256:1c2b25b09f354c66fe994733acdf12fcfd4bdf6f3bd92b88a93a70378d884056";

/// What the store keeps for one instance: a secret of every word, each of its own text.
fn kept() -> BTreeMap<Generated, SecretString> {
    [(Generated::Password, PASSWORD), (Generated::AccessKeyId, ACCESS_KEY_ID), (Generated::SecretAccessKey, SECRET_ACCESS_KEY), (Generated::KeyEncryptionKey, KEY_ENCRYPTION_KEY)]
        .into_iter()
        .map(|(secret, text)| (secret, text.into()))
        .collect()
}

/// The containers of instance `instance` of a member in a category of backend `tools` on Linux, beside these declared containers of `local`,
/// under the loopback ports the store kept by container port.
fn planned_part(category: Category, member: Member, instance: &str, ports: &[(u16, u16)], containers: &[Container<Keep>]) -> Result<Machine<Wanted>, Failure> {
    let instance = Name::try_new(instance)?;
    let machine = machine(category, member, &instance, &kept()).ok_or(Failure::Unformed)?;
    Ok(part(&Name::try_new("tools")?, &instance, member, machine, &ports.iter().copied().collect(), containers, Os::Linux)?)
}

/// Each refusal of the part `planned_part` plans with no port kept, or none where it plans one.
fn refused_of(category: Category, member: Member, instance: &str, containers: &[Container<Keep>]) -> Result<Option<NEVec<Refusal>>, Failure> {
    let instance = Name::try_new(instance)?;
    let machine = machine(category, member, &instance, &kept()).ok_or(Failure::Unformed)?;
    match part(&Name::try_new("tools")?, &instance, member, machine, &BTreeMap::new(), containers, Os::Linux) {
        Ok(Machine { server: _, pooler: _ }) => Ok(None),
        Err(PartError::Refused(refused)) => Ok(Some(refused)),
        Err(PartError::Hash(source)) => Err(source.into()),
    }
}

/// The declared container of image `<image>` of backend `tools` under this name, resolved on Linux.
fn declared(name: &str) -> Result<Container<Keep>, Failure> { resolved_of(&document("tools", &format!(r#"{{"id":"container:{name}","image":"<image>"}}"#))?, Os::Linux) }

/// Labels as Docker holds them.
fn labels<const N: usize>(pairs: [(&str, &str); N]) -> HashMap<String, String> { pairs.into_iter().map(|(key, value)| (key.to_owned(), value.to_owned())).collect() }

/// The labels of a part's container under this alias, hash, and digest: its project, its identity, its lifetime, and the session of `up`
/// (decisions 212, 248, 361, and 380).
fn held(alias: &str, hash: &str, digest: &str) -> HashMap<String, String> {
    let name = format!("container:{alias}");
    labels([
        ("zirbana.project", "tools.local"),
        ("zirbana.name", name.as_str()),
        ("zirbana.config-hash", hash),
        ("zirbana.image", digest),
        ("zirbana.lifetime", "ephemeral"),
        ("zirbana.session", "tools.local"),
        ("zirbana.engine", env!("CARGO_PKG_VERSION")),
    ])
}

/// The one published port of a container on loopback at a host port, empty where Docker draws it (finding 4.3 and decision 360).
fn published(port: &str, host: &str) -> HashMap<String, Option<Vec<PortBinding>>> {
    HashMap::from([(port.to_owned(), Some(vec![PortBinding { host_ip: Some("127.0.0.1".to_owned()), host_port: Some(host.to_owned()) }]))])
}

/// The volume of an instance of backend `tools` mounted at a path (decision 270).
fn mounted(instance: &str, target: &str) -> Vec<Mount> {
    vec![Mount { target: Some(target.to_owned()), source: Some(format!("zirbana.tools.local.{instance}")), typ: Some(MountType::VOLUME), ..Mount::default() }]
}

/// A health check of `CMD` and these words under decision 221's times, waiting 60 seconds (decision 222).
fn check(words: &[&str]) -> HealthConfig {
    let test = Some(iter::once(&"CMD").chain(words).map(|word| (*word).to_owned()).collect());
    HealthConfig { test, interval: Some(30_000_000_000), timeout: Some(5_000_000_000), retries: Some(3), start_period: Some(60_000_000_000), start_interval: Some(1_000_000_000) }
}

/// A part's host config on Linux: removed at its stop and never restarted (section 08.2 row 08 of kept things, decision 112), Docker's `local`
/// log driver, its backend's network, the host's gateway, its volume, and its one published port.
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

/// A part's container joins its backend's network under its alias (decisions 213 and 460).
fn aliased(alias: &str) -> NetworkingConfig {
    let endpoint = EndpointSettings { aliases: Some(vec![alias.to_owned()]), ..EndpointSettings::default() };
    NetworkingConfig { endpoints_config: Some(HashMap::from([("zirbana.tools.local".to_owned(), endpoint)])) }
}

/// The digest a pin names after its `@`.
fn digest(pin: &str) -> &str { pin.rsplit_once('@').map_or(pin, |(_, digest)| digest) }

/// What Docker holds once it creates a wanted container under its name.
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
    // printf '%s' '{"Cmd":["postgres","-c","shared_preload_libraries=pg_stat_statements,auto_explain,pg_partman_bgw,pg_textsearch","-c",' \
    //   '"auto_explain.log_min_duration=1s","-c","pg_partman_bgw.dbname=queue","-c","pg_partman_bgw.role=postgres","-c","pg_partman_bgw.interval=3600"],' \
    //   '"Env":["POSTGRES_PASSWORD=k3Rq8ZtV1mXc7NpW2yLb9HdF4sGj6Ua0"],"ExposedPorts":{"5432/tcp":{}},"Healthcheck":{"Interval":30000000000,"Retries":3,' \
    //   '"StartInterval":1000000000,"StartPeriod":60000000000,"Test":["CMD","pg_isready","--host=127.0.0.1","--port=5432"],"Timeout":5000000000},' \
    //   '"HostConfig":{"AutoRemove":true,"ExtraHosts":["host.docker.internal:host-gateway"],"LogConfig":{"Type":"local"},' \
    //   '"Mounts":[{"Source":"zirbana.tools.local.postgres","Target":"/var/lib/postgresql","Type":"volume"}],"NetworkMode":"zirbana.tools.local",' \
    //   '"PortBindings":{"5432/tcp":[{"HostIp":"127.0.0.1","HostPort":"49153"}]}},"Image":"postgres:19@sha256:aaa10f7b…a4d1",' \
    //   '"NetworkingConfig":{"EndpointsConfig":{"zirbana.tools.local":{"Aliases":["postgres"]}}},"StopTimeout":10}' | shasum -a 256
    let hash = "155be6736fab03b48415e2773daafb0cfbcda81e6dcd17a5878be2c05a07d006";
    let want = Wanted {
        name: "zirbana.tools.local.postgres".to_owned(),
        body: ContainerCreateBody {
            image: Some(POSTGRES.to_owned()),
            cmd: Some(
                [
                    "postgres",
                    "-c",
                    "shared_preload_libraries=pg_stat_statements,auto_explain,pg_partman_bgw,pg_textsearch",
                    "-c",
                    "auto_explain.log_min_duration=1s",
                    "-c",
                    "pg_partman_bgw.dbname=queue",
                    "-c",
                    "pg_partman_bgw.role=postgres",
                    "-c",
                    "pg_partman_bgw.interval=3600",
                ]
                .map(str::to_owned)
                .into(),
            ),
            env: Some(vec![format!("POSTGRES_PASSWORD={PASSWORD}")]),
            exposed_ports: Some(vec!["5432/tcp".to_owned()]),
            healthcheck: Some(check(&["pg_isready", "--host=127.0.0.1", "--port=5432"])),
            stop_timeout: Some(10),
            labels: Some(held("postgres", hash, digest(POSTGRES))),
            networking_config: Some(aliased("postgres")),
            host_config: Some(hosted(Some(mounted("postgres", "/var/lib/postgresql")), published("5432/tcp", "49153"))),
            ..ContainerCreateBody::default()
        },
        started: true,
        helper: None,
    };
    // DESIGN [213] and [270]: named and aliased by its instance; [482] with [512]: the member's pin as written; [268] and [259]: its command and
    // its `pg_isready` as a health check; [378]: the image's own `SIGINT`; section 08.2 row 08: `'manual'`, `'never'`, and ephemeral, which `up`
    // starts; [457]: its volume at the image's `VOLUME`; [254], [284], and [360]: 5432 on loopback at the kept port, in the hash (gap 04.5[04]).
    let part = planned_part(Category::RelationalDatabase, Member::Postgres, "postgres", &[(5432, 49153), (6432, 49154)], &[])?;
    assert_eq!(part.server, want, "the server of `postgres`");
    Ok(())
}

#[test]
fn pgbouncer_runs_beside_its_server_as_postgres_on_its_own_kept_port() -> Result<(), Failure> {
    // The loop of decision 409 over `{ tcp: 6432 }` for 60 seconds, in PgBouncer's namespace.
    const LOOP: &str = "end=$(($(date +%s)+$1)); until nc -z -w 1 127.0.0.1 $0; do [ $(date +%s) -lt $end ] || exit 1; sleep 1; done";
    // printf '%s' '{"Cmd":["pgbouncer","/etc/pgbouncer/pgbouncer.ini"],"ExposedPorts":{"6432/tcp":{}},"HostConfig":{"AutoRemove":true,' \
    //   '"ExtraHosts":["host.docker.internal:host-gateway"],"LogConfig":{"Type":"local"},"NetworkMode":"zirbana.tools.local",' \
    //   '"PortBindings":{"6432/tcp":[{"HostIp":"127.0.0.1","HostPort":"49154"}]}},"Image":"postgres:19@sha256:aaa10f7b…a4d1",' \
    //   '"NetworkingConfig":{"EndpointsConfig":{"zirbana.tools.local":{"Aliases":["postgres-pgbouncer"]}}},"StopTimeout":10,"User":"postgres"}' \
    //   | shasum -a 256
    let hash = "6d7d8873b6f8c59796a0ac4c35245845d9641a5fac523a51890a94c608b9b924";
    let body = ContainerCreateBody {
        image: Some(POSTGRES.to_owned()),
        cmd: Some(vec!["pgbouncer".to_owned(), "/etc/pgbouncer/pgbouncer.ini".to_owned()]),
        user: Some("postgres".to_owned()),
        exposed_ports: Some(vec!["6432/tcp".to_owned()]),
        stop_timeout: Some(10),
        labels: Some(held("postgres-pgbouncer", hash, digest(POSTGRES))),
        networking_config: Some(aliased("postgres-pgbouncer")),
        host_config: Some(hosted(None, published("6432/tcp", "49154"))),
        ..ContainerCreateBody::default()
    };
    let helper = ContainerCreateBody {
        image: Some(PIN.to_owned()),
        cmd: Some(["sh", "-c", LOOP, "6432", "60"].map(str::to_owned).into()),
        labels: Some(labels([("zirbana.project", "probe")])),
        host_config: Some(HostConfig { network_mode: Some("container:zirbana.tools.local.postgres-pgbouncer".to_owned()), log_config: Some(logs()), ..HostConfig::default() }),
        ..ContainerCreateBody::default()
    };
    // DESIGN [269] and [494]: the member's image, `pgbouncer` over its file as `postgres`, ready by `{ tcp: 6432 }`, which the helper probes since
    // `postgres:19` holds no client of it (decision 223); [460]: its name and alias; [360]: 6432 at its own kept port; no volume and no variable.
    let part = planned_part(Category::RelationalDatabase, Member::Postgres, "postgres", &[(5432, 49153), (6432, 49154)], &[])?;
    assert_eq!(part.pooler, Some(Wanted { name: "zirbana.tools.local.postgres-pgbouncer".to_owned(), body, started: true, helper: Some(helper) }), "the pooler of `postgres`");
    Ok(())
}

#[test]
fn valkey_cache_reaches_docker_with_no_host_port_where_the_store_kept_none() -> Result<(), Failure> {
    // printf '%s' '{"Cmd":["valkey-server","--aclfile","/data/users.acl","--dir","/data","--maxmemory","512mb","--maxmemory-policy","allkeys-lru",' \
    //   '"--save","","--appendonly","no"],"Env":["VALKEYCLI_AUTH=k3Rq8ZtV1mXc7NpW2yLb9HdF4sGj6Ua0"],"ExposedPorts":{"6379/tcp":{}},' \
    //   '"Healthcheck":{"Interval":30000000000,"Retries":3,"StartInterval":1000000000,"StartPeriod":60000000000,"Test":["CMD","valkey-cli","-e","ping"],' \
    //   '"Timeout":5000000000},"HostConfig":{"AutoRemove":true,"ExtraHosts":["host.docker.internal:host-gateway"],"LogConfig":{"Type":"local"},' \
    //   '"Mounts":[{"Source":"zirbana.tools.local.valkey-cache","Target":"/data","Type":"volume"}],"NetworkMode":"zirbana.tools.local",' \
    //   '"PortBindings":{"6379/tcp":[{"HostIp":"127.0.0.1","HostPort":""}]}},"Image":"ghcr.io/valkey-io/valkey:9.2.0@sha256:1c2b25b0…4056",' \
    //   '"NetworkingConfig":{"EndpointsConfig":{"zirbana.tools.local":{"Aliases":["valkey-cache"]}}},"StopTimeout":10}' | shasum -a 256
    let hash = "63139e5ec31261ebff05825a0cc5b9a13cb7ecc332617ede5db4a263e80ebea2";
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
            labels: Some(held("valkey-cache", hash, digest(VALKEY))),
            networking_config: Some(aliased("valkey-cache")),
            host_config: Some(hosted(Some(mounted("valkey-cache", "/data")), published("6379/tcp", ""))),
            ..ContainerCreateBody::default()
        },
        started: true,
        helper: None,
    };
    // DESIGN [260], [262], [263], and [524]; finding 4.3 and [360]: a binding of loopback with an empty `HostPort`, which Docker draws at the first
    // start, never an empty list; Docker's own `SIGTERM`, since the image states none (gap 04.3[09]).
    let part = planned_part(Category::Cache, Member::Valkey, "valkey-cache", &[], &[])?;
    assert_eq!((part.server, part.pooler), (want, None), "the cache instance, its port never published");
    Ok(())
}

#[test]
fn seaweedfs_reaches_docker_with_its_keys_and_takes_the_helper_its_image_holds_no_client_for() -> Result<(), Failure> {
    // SeaweedFS's pin on the GitHub Container Registry (decision 524).
    const SEAWEEDFS: &str = "ghcr.io/chrislusf/seaweedfs:4.55@sha256:7ca46aeae2f223b37e5d91593c17ab37738eec6df6ab69b48a0487f7643342b9";
    // printf '%s' '{"Cmd":["server","-ip=127.0.0.1","-ip.bind=0.0.0.0","-s3","-volume.preStopSeconds=1","-master.telemetry=false",' \
    //   '"-s3.autoCreateBucket=false","-s3.iam.readOnly=false","-s3.port=8333"],"Env":["AWS_ACCESS_KEY_ID=AK7m2Qx9Zr4Vt1Lp8Wc3Nb6Hd5Fs0Gy",' \
    //   '"AWS_SECRET_ACCESS_KEY=Sk1n6Bm3Vc8Xz0Lk5Jh2Gf7Dd4Sa9Qw","WEED_S3_SSE_KEK=3f9a0c47…2e08"],"ExposedPorts":{"8333/tcp":{}},' \
    //   '"HostConfig":{"AutoRemove":true,"ExtraHosts":["host.docker.internal:host-gateway"],"LogConfig":{"Type":"local"},' \
    //   '"Mounts":[{"Source":"zirbana.tools.local.seaweedfs","Target":"/data","Type":"volume"}],"NetworkMode":"zirbana.tools.local",' \
    //   '"PortBindings":{"8333/tcp":[{"HostIp":"127.0.0.1","HostPort":"49160"}]}},"Image":"ghcr.io/chrislusf/seaweedfs:4.55@sha256:7ca46aea…42b9",' \
    //   '"NetworkingConfig":{"EndpointsConfig":{"zirbana.tools.local":{"Aliases":["seaweedfs"]}}},"StopTimeout":10}' | shasum -a 256
    let hash = "363d53bd4f995910b2798a9fd475014e15c30aa3ec112ac9614a4c611cefaef4";
    let cmd = ["server", "-ip=127.0.0.1", "-ip.bind=0.0.0.0", "-s3", "-volume.preStopSeconds=1", "-master.telemetry=false", "-s3.autoCreateBucket=false", "-s3.iam.readOnly=false", "-s3.port=8333"];
    let env = [format!("AWS_ACCESS_KEY_ID={ACCESS_KEY_ID}"), format!("AWS_SECRET_ACCESS_KEY={SECRET_ACCESS_KEY}"), format!("WEED_S3_SSE_KEK={KEY_ENCRYPTION_KEY}")];
    let body = ContainerCreateBody {
        image: Some(SEAWEEDFS.to_owned()),
        cmd: Some(cmd.map(str::to_owned).into()),
        env: Some(env.into()),
        exposed_ports: Some(vec!["8333/tcp".to_owned()]),
        stop_timeout: Some(10),
        labels: Some(held("seaweedfs", hash, digest(SEAWEEDFS))),
        networking_config: Some(aliased("seaweedfs")),
        host_config: Some(hosted(Some(mounted("seaweedfs", "/data")), published("8333/tcp", "49160"))),
        ..ContainerCreateBody::default()
    };
    let part = planned_part(Category::ObjectStorage, Member::Seaweedfs, "seaweedfs", &[(8333, 49160)], &[])?;
    // DESIGN [261], [265], [266], and [524]: its command and keys, no health check, and its `{ http: ':8333/healthz' }` probed by the helper of
    // decision 223 in its own namespace, as `wanted` probes a declared container (decision 408).
    assert_eq!(Wanted { helper: None, ..part.server.clone() }, Wanted { name: "zirbana.tools.local.seaweedfs".to_owned(), body, started: true, helper: None }, "the server of `seaweedfs`");
    let (beside, program, flags, url) = curl("60", "http://127.0.0.1:8333/healthz");
    let namespace = beside.host_config.map(|host| HostConfig { network_mode: Some("container:zirbana.tools.local.seaweedfs".to_owned()), ..host });
    assert_eq!(part.server.helper.as_ref().map(split), Some((ContainerCreateBody { host_config: namespace, ..beside }, program, flags, url)), "its helper");
    Ok(())
}

#[rstest]
#[case::none_kept(&[], "")]
#[case::its_own_kept(&[(6379, 49155)], "49155")]
// A port another container port keeps is no port of this one.
#[case::another_ports_kept(&[(5432, 49153)], "")]
fn published_port_binds_loopback_at_the_port_the_store_kept_for_it_or_lets_docker_draw_one(#[case] ports: &[(u16, u16)], #[case] host: &str) -> Result<(), Failure> {
    let part = planned_part(Category::Cache, Member::Valkey, "valkey-cache", ports, &[])?;
    let host_config = part.server.body.host_config.clone().unwrap_or_default();
    // DESIGN [254], [284], and [360], finding 4.3: one binding of `127.0.0.1` and `HostPort` stated, and the container port exposed beside it.
    assert_eq!((host_config.port_bindings, part.server.body.exposed_ports), (Some(published("6379/tcp", host)), Some(vec!["6379/tcp".to_owned()])), "ports kept: {ports:?}");
    Ok(())
}

#[test]
fn kept_port_reaches_the_config_hash() -> Result<(), Failure> {
    let hash = |ports: &[(u16, u16)]| -> Result<Option<String>, Failure> {
        Ok(planned_part(Category::Cache, Member::Valkey, "valkey-cache", ports, &[])?.server.body.labels.and_then(|labels| labels.get("zirbana.config-hash").cloned()))
    };
    // Gap 04.5[04] of the plan: the hash covers `HostPort`, since the store keeps the port and a later create sends the same body (decision 360).
    assert_ne!(hash(&[])?, hash(&[(6379, 49155)])?, "no port kept against 49155 kept");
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
    // DESIGN [449]: a derived instance whose container name, its `PgBouncer`'s among them, a declared container takes is `Duplicate` of that name,
    // naming the container and the instance.
    assert_eq!(refused_of(Category::RelationalDatabase, Member::Postgres, "postgres", &containers)?, want, "declared containers {names:?}");
    Ok(())
}

#[test]
fn declared_container_under_another_instances_name_refuses_nothing() -> Result<(), Failure> {
    // DESIGN [449]: the names of `postgres` and its pooler belong to PostgreSQL's part alone.
    let refused = refused_of(Category::Cache, Member::Valkey, "valkey-cache", &[declared("postgres")?, declared("postgres-pgbouncer")?])?;
    assert_eq!(refused, None, "the cache beside `postgres` and `postgres-pgbouncer`");
    Ok(())
}

#[test]
fn pooler_whose_name_passes_63_characters_is_refused() -> Result<(), Failure> {
    // 54 letters and `-pgbouncer` make 64, past a name's 63 (decision 142's labels, `Rule::Name`).
    let instance = "p".repeat(54);
    let want = nev![Refusal::Value { rule: Rule::Name, found: format!("{instance}-pgbouncer") }];
    assert_eq!(refused_of(Category::RelationalDatabase, Member::Postgres, &instance, &[])?, Some(want), "an instance of 54 letters");
    Ok(())
}

// --- [STEPS]

/// The steps of backend `tools` for these declared containers and parts over what Docker holds, each step sorted by name.
fn steps(wanted: &[Wanted], parts: &[Machine<Wanted>], observed: &[ContainerInspectResponse], networks: &[Network], volumes: &[&str]) -> Result<Steps, Failure> {
    let volumes = volumes.iter().map(|volume| (*volume).to_owned()).collect::<BTreeSet<_>>();
    let Steps { prepared, wanted, pooled, cleared } = planned(&Name::try_new("tools")?, wanted, parts, observed, networks, &[], &volumes).map_err(Failure::Held)?;
    let sort = |changes: Vec<Change>| crate::docker::sorted(changes);
    Ok(Steps { prepared: sort(prepared), wanted: sort(wanted), pooled: sort(pooled), cleared: sort(cleared) })
}

/// The volume of an instance of backend `tools` as the plan creates it: its name and two labels, and no session (decisions 216, 270, and 457).
fn volume(instance: &str) -> Change {
    let name = format!("container:{instance}");
    let body = VolumeCreateRequest { labels: Some(labels([("zirbana.project", "tools.local"), ("zirbana.name", name.as_str())])), ..VolumeCreateRequest::default() };
    Change::CreateVolume { name: format!("zirbana.tools.local.{instance}"), body }
}

/// The network of backend `tools` as Docker lists it.
fn listed() -> Network { Network { name: Some("zirbana.tools.local".to_owned()), labels: Some(labels([("zirbana.project", "tools.local")])), ..Network::default() } }

#[test]
fn part_takes_its_volume_and_network_first_then_its_server_then_its_pooler() -> Result<(), Failure> {
    let postgres = planned_part(Category::RelationalDatabase, Member::Postgres, "postgres", &[], &[])?;
    let pooler = postgres.pooler.clone().ok_or(Failure::Containers(1))?;
    let pulls = [(POSTGRES, digest(POSTGRES)), (PIN, digest(PIN))].map(|(image, digest)| Change::Pull { image: image.to_owned(), digest: digest.to_owned() });
    let want = Steps {
        prepared: crate::docker::sorted(iter::chain(pulls, [Change::CreateNetwork(network(&Name::try_new("tools")?)), volume("postgres")]).collect()),
        wanted: vec![Change::Create(postgres.server.clone())],
        pooled: vec![Change::Create(pooler)],
        cleared: vec![],
    };
    // DESIGN [460]: volume, network, server, its gate, `PgBouncer`, its gate; [457]: a volume change of its own; [217] and [223]: the member's pin
    // and the helper that probes `PgBouncer`, each pulled once.
    assert_eq!(steps(&[], &[postgres], &[], &[], &[])?, want, "`postgres` on a Docker holding nothing");
    Ok(())
}

#[test]
fn volume_docker_holds_is_kept_and_a_part_held_as_wanted_is_left() -> Result<(), Failure> {
    let cache = planned_part(Category::Cache, Member::Valkey, "valkey-cache", &[(6379, 49155)], &[])?;
    let want = Steps { wanted: vec![Change::Unchanged { name: "zirbana.tools.local.valkey-cache".to_owned() }], ..Steps::default() };
    // DESIGN [216] and [270]: the engine never recreates a volume, and a second `up` finds its volume again by name.
    let held = holding(&cache.server);
    assert_eq!(steps(&[], &[cache], &[held], &[listed()], &["zirbana.tools.local.valkey-cache"])?, want, "the cache held");
    Ok(())
}

#[test]
fn declared_containers_and_parts_are_planned_alike_in_one_plan() -> Result<(), Failure> {
    let search = crate::docker::search("", Os::Linux)?;
    let cache = planned_part(Category::Cache, Member::Valkey, "valkey-cache", &[], &[])?;
    let pulls = [("<image>", crate::docker::DIGEST), (VALKEY, digest(VALKEY))].map(|(image, digest)| Change::Pull { image: image.to_owned(), digest: digest.to_owned() });
    let want = Steps {
        prepared: crate::docker::sorted(iter::chain(pulls, [volume("valkey-cache")]).collect()),
        wanted: crate::docker::sorted(vec![Change::Create(search.clone()), Change::Create(cache.server.clone())]),
        pooled: vec![],
        cleared: vec![],
    };
    // DESIGN [217], [399], and [460]: one network both join, each pull once, and a declared container beside the server it starts with.
    assert_eq!(steps(&[search], &[cache], &[], &[listed()], &[])?, want, "`search` and the cache");
    Ok(())
}

#[rstest]
#[case::beside_a_declared_container(true)]
#[case::alone(false)]
fn apply_leaves_a_part_its_session_holds_and_the_network_it_joins(#[case] beside: bool) -> Result<(), Failure> {
    let (search, cache) = (crate::docker::search("", Os::Linux)?, planned_part(Category::Cache, Member::Valkey, "valkey-cache", &[], &[])?);
    let wanted = beside.then(|| search.clone()).into_iter().collect::<Vec<_>>();
    let observed = [holding(&search), holding(&cache.server)].into_iter().skip(usize::from(!beside)).collect::<Vec<_>>();
    let unchanged = beside.then(|| Change::Unchanged { name: search.name.clone() }).into_iter().collect();
    // DESIGN [458]: `apply` of `local` plans no part, and a container holding `zirbana.session` is no orphan; [380]: the network stays while a
    // container of the project joins it, since Docker refuses to remove one a container joins.
    assert_eq!(steps(&wanted, &[], &observed, &[listed()], &["zirbana.tools.local.valkey-cache"])?, Steps { wanted: unchanged, ..Steps::default() }, "beside `search`: {beside}");
    Ok(())
}
