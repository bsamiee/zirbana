use core::error::Error;
use core::num::NonZero;
use core::sync::atomic::{AtomicBool, Ordering};
use std::collections::BTreeSet;
use std::process::Output;

use serde_json::{Value, json};
use tokio::time::timeout;
use zirbana::decoding::read;

use super::{ENTRY, Partial, Trial, WITHIN, prepared, source, succeeded};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Trial {
    fn define(&self, apps: &[Value], instances: &[Value], overrides: &[Value]) -> Result<(), Box<dyn Error>> {
        let path = self.author.path().join("backend.ts");
        let mut definition = read::<Value>(fs_err::read_to_string(&path)?.trim_start_matches("export default ").trim_end_matches(";\n").as_bytes())?;
        definition["apps"] = json!(apps);
        definition["environments"][0]["instances"] = json!(instances);
        definition["environments"][0]["overrides"] = json!(overrides);
        Ok(fs_err::write(path, format!("export default {definition};\n"))?)
    }

    async fn run(&self, arguments: &[&str]) -> Result<Output, Box<dyn Error>> { Ok(timeout(WITHIN, self.command(&self.author, arguments).output()).await??) }

    async fn converge(&self) -> Result<(), Box<dyn Error>> {
        assert_eq!(read::<Partial>(&succeeded(self.run(&["apply", "--json", self.environment.as_ref()]).await?)?)?.failures, Vec::<String>::new());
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
