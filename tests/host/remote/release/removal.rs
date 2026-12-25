use core::error::Error;
use core::iter;
use core::num::NonZero;
use core::sync::atomic::{AtomicBool, Ordering};
use std::collections::{BTreeMap, BTreeSet};
use std::process::Output;

use bollard::models::ExecConfig;
use rstest::rstest;
use secrecy::ExposeSecret;
use serde_json::{Value, json};
use tokio::time::timeout;
use zirbana::decoding::read;
use zirbana_docker::containers::ports::published;
use zirbana_docker_tests::Object;
use zirbana_placement::catalog::{Generated, ServiceEngine};

use super::{ENTRY, Partial, Trial, WITHIN, native, prepared, source, succeeded};
use crate::support::services::secret;
use crate::support::{own, unique};

// --- [VALUES] --------------------------------------------------------------------------

const ARCHIVES: [(&str, &str); 2] = [("S3_ACCESS_KEY_ID", "archives"), ("S3_SECRET_ACCESS_KEY", "archives")];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Postgres,
    Bucket,
    Kv,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Beside {
    Nothing,
    Retained,
    Existing,
    Unrecorded,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Left {
    Stopped,
    StoppedThenUsed,
    Killed,
    Paused,
}

#[derive(Debug, Clone, Copy)]
struct Server {
    kind: Kind,
    beside: Beside,
    left: Left,
}

impl Server {
    const fn is_emptied(self) -> bool { matches!(self.beside, Beside::Nothing) && !matches!(self.left, Left::StoppedThenUsed) }

    const fn is_nameable(self) -> bool { !self.is_emptied() && !matches!(self.beside, Beside::Retained) }

    const fn request(self) -> (&'static str, &'static str) {
        match self.kind {
            Kind::Postgres => ("postgres", "database:held"),
            Kind::Bucket => ("bucket", "bucket:held"),
            Kind::Kv => ("kv", "kv:held"),
        }
    }
}

const fn server(kind: Kind, beside: Beside, left: Left) -> Server { Server { kind, beside, left } }

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Trial {
    fn define(&self, apps: &[Value], instances: &[Value], overrides: &[Value]) -> Result<(), Box<dyn Error>> {
        let path = self.author.path().join("backend.ts");
        let mut definition = read::<Value>(fs_err::read_to_string(&path)?.trim_start_matches("export default ").trim_end_matches(";\n").as_bytes())?;
        for (at, stated) in [("", vec![("apps", apps)]), ("/environments/0", vec![("instances", instances), ("overrides", overrides)])] {
            let held = definition.pointer_mut(at).and_then(Value::as_object_mut).ok_or("the definition states no environment")?;
            held.extend(stated.into_iter().map(|(key, stated)| (key.to_owned(), json!(stated))));
        }
        Ok(fs_err::write(path, format!("export default {definition};\n"))?)
    }

    fn state_environment(&self, key: &str, stated: &Value) -> Result<(), Box<dyn Error>> {
        let path = self.author.path().join("backend.ts");
        let mut definition = read::<Value>(fs_err::read_to_string(&path)?.trim_start_matches("export default ").trim_end_matches(";\n").as_bytes())?;
        let held = definition.pointer_mut("/environments/0").and_then(Value::as_object_mut).ok_or("the definition states no environment")?;
        held.insert(key.to_owned(), stated.clone());
        Ok(fs_err::write(path, format!("export default {definition};\n"))?)
    }

    async fn run(&self, arguments: &[&str]) -> Result<Output, Box<dyn Error>> { Ok(timeout(WITHIN, self.command(&self.author, arguments).envs(ARCHIVES).output()).await??) }

    async fn converge(&self) -> Result<(), Box<dyn Error>> {
        assert_eq!(read::<Partial>(&succeeded(self.run(&["apply", "--json", self.environment.as_ref()]).await?)?)?.failures, Vec::<String>::new(), "apply of {}", self.project);
        Ok(())
    }

    async fn destroy(&self, data: &[String]) -> Result<Output, Box<dyn Error>> {
        let named = data.iter().flat_map(|address| ["--delete", address]);
        self.run(&["destroy", self.environment.as_ref(), "--apply"].into_iter().chain(named).collect::<Vec<_>>()).await
    }

    async fn volumes(&self) -> Result<BTreeSet<String>, Box<dyn Error>> {
        let observed = self.docker.observe_project(&self.project, NonZero::<usize>::MIN).await.map_err(|failed| format!("{failed:?}"))?;
        Ok(observed.volumes.into_iter().map(|volume| volume.name).collect())
    }

    async fn holds(&self, address: &str) -> Result<bool, Box<dyn Error>> { Ok(self.state().await?.record(&address.parse()?).is_some_and(|record| record.standing.is_some())) }

    async fn inside(&self, unit: &str, script: &str) -> Result<String, Box<dyn Error>> {
        let command = ExecConfig { cmd: Some(["sh", "-ec", script].map(str::to_owned).into()), ..ExecConfig::default() };
        Ok(String::from_utf8(self.docker.output(unit, command).await?)?)
    }

    async fn add(&self, Server { kind, beside, .. }: Server, instance: &str) -> Result<(), Box<dyn Error>> {
        let (unit, state) = (self.project.container_name(instance), self.state().await?);
        let held = state.services.instances.iter().find(|(name, _)| name.as_ref() == instance).map(|(_, held)| held).ok_or("no record of the server")?;
        match (kind, beside) {
            (Kind::Postgres, _) => self.inside(&unit, "psql -U postgres -c 'CREATE DATABASE ledger'").await,
            (Kind::Bucket, _) => self.inside(&unit, "echo 's3.bucket.create -name ledger' | weed shell").await,
            (Kind::Kv, beside) => {
                let own = held.shares.keys().next().ok_or("the server has no login")?;
                let prefix = if beside == Beside::Unrecorded { "ledger" } else { own };
                self.inside(&unit, &format!("valkey-cli --no-auth-warning -a {} SET {prefix}:entry 1", secret(held, Generated::Password)?.expose_secret())).await
            }
        }
        .map(drop)
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::beside_other_databases(&[
    server(Kind::Postgres, Beside::Nothing, Left::Stopped),
    server(Kind::Postgres, Beside::Retained, Left::Stopped),
    server(Kind::Postgres, Beside::Existing, Left::Stopped),
    server(Kind::Postgres, Beside::Unrecorded, Left::Stopped),
])]
#[case::by_the_way_it_left(&[
    server(Kind::Postgres, Beside::Nothing, Left::Killed),
    server(Kind::Postgres, Beside::Unrecorded, Left::Killed),
    server(Kind::Postgres, Beside::Unrecorded, Left::Paused),
    server(Kind::Postgres, Beside::Nothing, Left::StoppedThenUsed),
])]
#[case::of_other_kinds(&[
    server(Kind::Bucket, Beside::Nothing, Left::Stopped),
    server(Kind::Bucket, Beside::Unrecorded, Left::Stopped),
    server(Kind::Kv, Beside::Nothing, Left::Stopped),
    server(Kind::Kv, Beside::Unrecorded, Left::Stopped),
])]
#[tokio::test]
async fn what_was_named_goes_and_its_volume_only_with_the_last_of_its_content(#[case] servers: &[Server]) -> Result<(), Box<dyn Error>> {
    let app = |name: &str, resources: Value| json!({ "id": format!("app:{name}"), "source": source(), "resources": resources, "processes": { "serve": { "entry": ENTRY } } });
    Box::pin(prepared("remove-held", (json!([app("web", json!({}))]), json!([]), None), async |trial| {
        let servers = servers.iter().copied().enumerate().map(|(index, server)| (index, server, trial.project.container_name(format_args!("s{index}")))).collect::<Vec<_>>();
        let define = |held: &[(usize, Server, String)], has_readers: bool| {
            let users = |index: usize, server: Server| {
                let is_shared = server.beside == Beside::Retained || has_readers && server.beside == Beside::Existing;
                iter::once(format!("w{index}")).chain(is_shared.then(|| format!("n{index}"))).collect::<Vec<_>>()
            };
            let apps = held.iter().flat_map(|(index, server, _)| users(*index, *server).into_iter().map(|name| app(&name, json!({ "held": { server.request().0: {} } }))));
            let instances = held.iter().map(|(index, server, _)| {
                let serves = users(*index, *server).into_iter().map(|name| format!("app:{name}")).collect::<Vec<_>>();
                json!({ "service": server.request().0, "id": format!("instance:s{index}"), "serves": serves })
            });
            let reading = held.iter().filter(|(_, server, _)| has_readers && server.beside == Beside::Existing);
            let overrides = reading.map(|(index, ..)| json!({ "app": format!("app:n{index}"), "resources": { "held": { "existing": "ledger" } } }));
            trial.define(&iter::once(app("web", json!({}))).chain(apps).collect::<Vec<_>>(), &instances.collect::<Vec<_>>(), &overrides.collect::<Vec<_>>())
        };
        define(&servers, false)?;
        trial.converge().await?;
        for (index, server, _) in servers.iter().filter(|(_, server, _)| matches!(server.beside, Beside::Existing | Beside::Unrecorded) || server.kind == Kind::Kv) {
            trial.add(*server, &format!("s{index}")).await?;
        }
        define(&servers, true)?;
        trial.converge().await?;
        let mut used = Vec::new();
        for (_, server, unit) in &servers {
            match server.left {
                Left::Stopped => (),
                Left::Killed => trial.docker.remove(unit).await?,
                Left::Paused => trial.docker.api().pause_container(unit).await?,
                Left::StoppedThenUsed => used.push((unit, trial.docker.api().inspect_container(unit, None).await?)),
            }
        }
        define(&[], false)?;
        trial.run(&["apply", trial.environment.as_ref()]).await?;
        for (unit, held) in used {
            let image = held.config.and_then(|config| config.image).ok_or("the server names no image")?;
            let folder = held.mounts.into_iter().flatten().find(|mount| mount.name.as_ref() == Some(unit)).and_then(|mount| mount.destination).ok_or("the server mounts no volume")?;
            let script = "alone() { postgres --single -D \"$PGDATA\" postgres; }; echo 'CREATE DATABASE late' | alone; case $(echo 'SELECT datname FROM pg_database' | alone) in *late*) ;; *) exit 1 ;; esac";
            native(&["run", "--rm", "--user=postgres", "--entrypoint=sh", &format!("--volume={unit}:{folder}"), &image, "-ec", script], "").await?;
        }
        let named = servers.iter().map(|(index, server, _)| format!("app:w{index}/{}", server.request().1)).collect::<Vec<_>>();
        for attempt in ["first", "same again"] {
            let output = trial.destroy(&named).await?;
            let volumes = trial.volumes().await?;
            let wrong = servers.iter().filter(|(_, server, unit)| server.is_emptied() == volumes.contains(unit)).collect::<Vec<_>>();
            let mut left = Vec::new();
            for address in &named {
                left.extend(trial.holds(address).await?.then_some(address));
            }
            assert!(
                output.status.success() && wrong.is_empty() && left.is_empty(),
                "{attempt}: volumes decided wrongly {wrong:#?}, still recorded {left:?}\n{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
        for (index, server, unit) in servers.iter().filter(|(_, server, _)| !server.is_emptied()) {
            let output = trial.destroy(&[format!("instance:s{index}/runtime")]).await?;
            let is_gone = !trial.volumes().await?.contains(unit);
            let is_kept = server.is_nameable() || trial.holds(&format!("app:n{index}/{}", server.request().1)).await?;
            assert!((is_gone, is_kept) == (server.is_nameable(), true), "{server:?} named by itself\n{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
        }
        Ok(())
    }))
    .await
}

#[tokio::test]
async fn protection_outlasts_a_backup() -> Result<(), Box<dyn Error>> {
    let guarded = json!({ "id": "app:shop", "source": source(), "resources": { "db": { "postgres": { "protect": true } } }, "processes": { "serve": { "entry": ENTRY } } });
    let neighbor = json!({ "id": "app:web", "source": source(), "processes": { "serve": { "entry": ENTRY } } });
    Box::pin(prepared("remove-backup", (json!([neighbor, guarded]), json!([]), None), async |trial| {
        let archives = unique("remove-archives");
        own(&trial.docker, &[Object::Named(&archives)])?;
        let image = ServiceEngine::Seaweedfs.image().to_string();
        let environment = ARCHIVES.map(|(variable, value)| format!("--env={}={value}", variable.replace("S3_", "AWS_")));
        let options = ["run", "--detach", "--name", &archives, "--publish=127.0.0.1::8333", &environment[0], &environment[1], &image];
        let server = ["mini", "-s3", "-ip=127.0.0.1", "-ip.bind=0.0.0.0", "-s3.port=8333", "-webdav=false", "-admin.ui=false"];
        native(&[&options[..], &server].concat(), "").await?;
        trial.inside(&archives, "until echo 's3.bucket.create -name archives' | weed shell && echo 's3.bucket.list' | weed shell | grep -q archives; do sleep 0.2; done").await?;
        let port = published(trial.docker.container(&archives).await?.as_slice()).into_iter().next().ok_or("the archive server publishes no port")?;
        let definition = trial.author.path().join("backend.ts");
        let store = json!({ "store": { "s3Compatible": { "bucket": "archives", "endpoint": format!("http://127.0.0.1:{port}"), "region": "us-east-1" } } });
        fs_err::write(&definition, fs_err::read_to_string(&definition)?.replace(r#""id":"environment:production""#, &format!(r#""id":"environment:production","backup":{store}"#)))?;

        trial.converge().await?;
        succeeded(trial.run(&["backup", "create", trial.environment.as_ref()]).await?)?;
        let plan = String::from_utf8(succeeded(trial.run(&["plan", trial.environment.as_ref()]).await?)?)?;
        assert!(plan.contains("nothing to change"), "{plan}");
        trial.converge().await?;
        let released: Value = guarded.to_string().replace(r#""protect":true"#, r#""protect":false"#).parse()?;
        for (declared, is_kept) in [(None, true), (Some(guarded), true), (Some(released), false)] {
            if let Some(shop) = declared {
                trial.define(&[neighbor.clone(), shop], &[], &[])?;
                trial.converge().await?;
            }
            trial.define(core::slice::from_ref(&neighbor), &[], &[])?;
            trial.converge().await?;
            let destroyed = trial.destroy(&["app:shop/database:db".to_owned()]).await?;
            let held = (trial.holds("app:shop/database:db").await?, trial.volumes().await?.len());
            assert_eq!(held, (is_kept, usize::from(is_kept)), "{}{}", String::from_utf8_lossy(&destroyed.stdout), String::from_utf8_lossy(&destroyed.stderr));
        }
        Ok(())
    }))
    .await
}

#[tokio::test]
async fn a_removal_stopped_between_two_servers_is_finished_by_the_next_and_its_app_can_return() -> Result<(), Box<dyn Error>> {
    let app = |name: &str| json!({ "id": format!("app:{name}"), "source": source(), "resources": { "db": { "postgres": {} } }, "processes": { "serve": { "entry": ENTRY } } });
    let plain = json!({ "id": "app:web", "source": source(), "processes": { "serve": { "entry": ENTRY } } });
    let all = [plain.clone(), app("first"), app("second")];
    Box::pin(prepared("remove-stopped", (json!(all), json!([]), None), async |trial| {
        fn deletes_second(request: &str) -> bool { request.starts_with("DELETE ") && request.contains("/volumes/") && request.contains("second") }
        trial.converge().await?;
        let volumes = trial.volumes().await?;
        assert_eq!(volumes.len(), 2, "{volumes:?}");
        trial.define(&[plain], &[], &[])?;
        trial.converge().await?;
        trial.machine.written();
        trial.machine.holding.send_replace(deletes_second);
        let data = ["app:first/database:db", "app:second/database:db"].map(str::to_owned);
        let mut removing = trial.command(&trial.author, &["destroy", trial.environment.as_ref(), "--apply", "--delete", &data[0], "--delete", &data[1]]).spawn()?;
        timeout(WITHIN, async { while !trial.machine.writes.recv().await.is_none_or(|write| deletes_second(&write)) {} }).await?;
        timeout(WITHIN, async {
            while trial.holds(&data[0]).await? {
                tokio::task::yield_now().await;
            }
            Ok::<_, Box<dyn Error>>(())
        })
        .await??;
        removing.kill().await?;
        trial.machine.holding.send_replace(|_| false);
        let finished = trial.destroy(&data).await?;
        assert!(finished.status.success() && trial.volumes().await?.is_empty(), "the same removal again: {}{}", String::from_utf8_lossy(&finished.stdout), String::from_utf8_lossy(&finished.stderr));
        trial.define(&all, &[], &[])?;
        trial.converge().await?;
        assert_eq!(trial.volumes().await?, volumes, "both apps have a database again");
        Ok(())
    }))
    .await
}
#[tokio::test]
async fn a_docker_that_stops_answering_after_the_release_leaves_the_result_of_the_run() -> Result<(), Box<dyn Error>> {
    static HAS_ENDED: AtomicBool = AtomicBool::new(false);
    fn ends(request: &str) -> bool {
        let is_last = request.starts_with("GET ") && request.contains("/images/json");
        HAS_ENDED.fetch_or(is_last, Ordering::Relaxed) || is_last
    }
    Box::pin(prepared("silent-docker", (json!([json!({ "id": "app:web", "source": source(), "processes": { "serve": { "entry": ENTRY } } })]), json!([]), None), async |trial| {
        trial.machine.cutting.send_replace(ends);
        let output = trial.run(&["apply", "--json", trial.environment.as_ref()]).await?;
        let report = read::<Partial>(&output.stdout).map_err(|error| format!("{error}: {}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr)))?;
        assert_eq!((output.status.success(), report.released, report.failures.is_empty()), (false, BTreeSet::from(["web".to_owned()]), false));
        Ok(())
    }))
    .await
}

#[tokio::test]
async fn what_a_dropped_container_stored_stays_and_both_plans_name_it() -> Result<(), Box<dyn Error>> {
    let web = json!([{ "id": "app:web", "source": source(), "processes": { "serve": { "entry": ENTRY } } }]);
    Box::pin(prepared("remove-container", (web, json!([]), None), async |trial| {
        let stored = |name: &&str| json!({ "id": format!("container:{name}"), "image": ServiceEngine::Seaweedfs.image().to_string(), "command": ["master"] });
        let declare = |names: &[&str]| trial.state_environment("containers", &names.iter().map(stored).collect());
        let volume = async |name: &str| {
            let held = trial.docker.container(&trial.project.container_name(name)).await?.ok_or("the container does not stand")?;
            Ok::<_, Box<dyn Error>>(held.mounts.into_iter().flatten().find_map(|mount| mount.name).ok_or("the container stores in no volume")?)
        };
        declare(&["first", "second"])?;
        trial.converge().await?;
        let volumes = [volume("first").await?, volume("second").await?];
        let environment = trial.environment.as_ref();
        let [destroying, applying] = [&["destroy", environment, "--apply"][..], &["apply", environment]];
        for (name, left, planning, removal, volume) in [("first", &["second"][..], "destroy", destroying, &volumes[0]), ("second", &[], "plan", applying, &volumes[1])] {
            declare(left)?;
            let plan = trial.run(&[planning, environment]).await?;
            let removed = trial.run(removal).await?;
            let printed = [&plan.stdout, &removed.stdout].map(|printed| String::from_utf8_lossy(printed));
            let stands = trial.docker.container(&trial.project.container_name(name)).await?.is_some();
            let is_kept = trial.docker.volume(volume).await?.is_some();
            assert_eq!((stands, is_kept), (false, true), "`{}` removes {name} and keeps volume {volume}\n{}{}", removal[0], printed[1], String::from_utf8_lossy(&removed.stderr));
            assert!(printed[0].contains(volume.as_str()), "the plan before `{}` names volume {volume} of {name}: {}", removal[0], printed[0]);
            trial.docker.remove_volume(volume).await?;
        }
        Ok(())
    }))
    .await
}

#[tokio::test]
async fn a_removed_cache_leaves_nothing_behind() -> Result<(), Box<dyn Error>> {
    let app = |name: &str, resources: Value| json!({ "id": format!("app:{name}"), "source": source(), "resources": resources, "processes": { "serve": { "entry": ENTRY } } });
    let (web, shop) = (app("web", json!({})), app("shop", json!({ "hot": { "cache": {} } })));
    Box::pin(prepared("remove-cache", (json!([web, shop]), json!([]), None), async |trial| {
        trial.converge().await?;
        let state = trial.state().await?;
        let (name, held) = state.services.instances.iter().find(|(_, held)| !held.shares.is_empty()).ok_or("no record of the cache")?;
        let (unit, user) = (trial.project.container_name(name), held.shares.keys().next().ok_or("the cache has no login")?);
        let password = held.share_secret(user, Generated::Password).ok_or("the login has no password")?.expose_secret();
        native(&["restart", &unit], "").await?;
        let answer = trial.inside(&unit, &format!("until valkey-cli -e ping > /dev/null; do sleep 0.1; done; valkey-cli --no-auth-warning --user {user} -a {password} SET {user}:entry 1")).await?;
        assert_eq!(answer.trim(), "OK", "a restart keeps the login of the app");

        trial.define(core::slice::from_ref(&web), &[], &[])?;
        trial.converge().await?;
        let after = trial.state().await?;
        let left = (trial.docker.container(&unit).await?.is_some(), trial.volumes().await?, after.volumes, after.services.instances.into_keys().collect::<Vec<_>>());
        assert_eq!(left, (false, BTreeSet::new(), BTreeMap::new(), Vec::new()), "container, volumes, machines that hold a volume, and records after the app left");
        Ok(())
    }))
    .await
}

#[rstest]
#[case::an_expiry(json!({}), json!({ "expire": "30d" }), true)]
#[case::a_shorter_expiry(json!({ "expire": "30d" }), json!({ "expire": "7d" }), true)]
#[case::a_longer_expiry(json!({ "expire": "7d" }), json!({ "expire": "30d" }), false)]
#[case::no_expiry_any_more(json!({ "expire": "7d" }), json!({}), false)]
#[case::no_lock_any_more(json!({ "lock": true }), json!({}), true)]
#[tokio::test]
async fn a_plan_says_when_a_new_policy_deletes_what_a_bucket_holds(#[case] held: Value, #[case] next: Value, #[case] deletes: bool) -> Result<(), Box<dyn Error>> {
    let app = |policy: &Value| json!({ "id": "app:web", "source": source(), "resources": { "media": { "bucket": policy } }, "processes": { "serve": { "entry": ENTRY } } });
    Box::pin(prepared("expire-bucket", (json!([app(&held)]), json!([]), None), async |trial| {
        trial.converge().await?;
        trial.define(&[app(&next)], &[], &[])?;
        let plan = String::from_utf8(succeeded(trial.run(&["plan", trial.environment.as_ref()]).await?)?)?;
        let effect = plan.lines().skip_while(|line| !line.contains("app:web/bucket:media,")).find(|line| line.contains("data: ")).ok_or_else(|| format!("no change of the bucket: {plan}"))?;
        assert_eq!(effect.contains("data: deleted"), deletes, "{held} becomes {next}: {plan}");
        Ok(())
    }))
    .await
}
