use core::error::Error;
use core::num::NonZero;
use core::sync::atomic::{AtomicBool, Ordering};
use std::collections::BTreeSet;
use std::process::Output;

use bollard::models::ExecConfig;
use serde_json::{Value, json};
use tokio::time::timeout;
use zirbana::decoding::read;
use zirbana_placement::catalog::ServiceEngine;

use super::{ENTRY, Partial, Trial, WITHIN, prepared, source, succeeded};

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

    async fn run(&self, arguments: &[&str]) -> Result<Output, Box<dyn Error>> { Ok(timeout(WITHIN, self.command(&self.author, arguments).output()).await??) }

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
}

// --- [TESTS] ---------------------------------------------------------------------------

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
async fn what_an_app_keeps_in_a_volume_follows_its_rename_and_holds_it_to_its_machine() -> Result<(), Box<dyn Error>> {
    let image = json!({ "image": { "reference": ServiceEngine::Valkey.image().to_string() } });
    let app = json!({ "id": "app:web", "source": image, "processes": { "serve": { "entry": ["sh", "-c", "test -e /data/mark || hostname > /data/mark; exec sleep infinity"] } } });
    Box::pin(prepared("keep-volume", (json!([app]), json!([]), None), async |trial| {
        let definition = trial.author.path().join("backend.ts");
        let marks = async |name: &str| -> Result<Vec<String>, Box<dyn Error>> {
            let mut marks = Vec::new();
            for replica in [1, 2] {
                marks.push(trial.inside(&trial.project.container_name(format_args!("app.{name}.serve.{replica}")), "cat /data/mark").await?);
            }
            Ok(marks)
        };
        trial.converge().await?;
        let kept = marks("web").await?;
        let renamed = fs_err::read_to_string(&definition)?.replace(r#""id":"app:web""#, r#""id":"app:shop","aliases":["app:web"]"#).replace(r#""workload":"app:web"#, r#""workload":"app:shop"#);
        fs_err::write(&definition, &renamed)?;
        trial.converge().await?;
        assert_eq!(marks("shop").await?, kept, "the renamed app finds what it wrote");

        let mut moved = read::<Value>(renamed.trim_start_matches("export default ").trim_end_matches(";\n").as_bytes())?;
        let machines = moved.pointer_mut("/environments/0/machines").and_then(Value::as_array_mut).ok_or("no machines")?;
        let mut elsewhere = machines.first().and_then(Value::as_object).cloned().ok_or("no machine")?;
        elsewhere.insert("id".to_owned(), json!("machine:edge"));
        machines.push(elsewhere.into());
        moved.pointer_mut("/environments/0/place/0/on").into_iter().for_each(|on| *on = json!("machine:edge"));
        fs_err::write(&definition, format!("export default {moved};\n"))?;
        let plan = trial.run(&["plan", trial.environment.as_ref()]).await?;
        let printed = String::from_utf8_lossy(&plan.stdout);
        assert!(!plan.status.success() && printed.lines().any(|line| line.contains("app:shop") && line.contains("volume")), "a move leaves the volume behind: {printed}");
        Ok(())
    }))
    .await
}
