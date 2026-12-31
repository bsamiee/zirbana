use core::error::Error;
use std::collections::BTreeMap;
use std::io;
use std::process::Output;

use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::runtime::Runtime;
use tokio::time::timeout;
use url::Url;
use zirbana::decoding::read;
use zirbana::literal;
use zirbana::names::Name;
use zirbana_deployment::Absence;
use zirbana_deployment::host::ownership::project;
use zirbana_docker::Project;
use zirbana_placement::catalog::ServiceEngine;

use super::entrances::{HOST, with_names};
use super::grants::{office, parameter};
use crate::support::checkout::with;
use crate::support::containers::Containers;
use crate::support::deployment::{Deployment, answering, app, internet};
use crate::support::machines::Machine;
use crate::support::names::{Names, TTL};
use crate::support::{Report, WITHIN, unique};

// --- [TYPES] ---------------------------------------------------------------------------

struct Side<'case> {
    studio: &'case Deployment<2>,
    names: &'case Names,
    machine: &'case Machine,
    subdomain: Option<&'static str>,
    resources: Value,
    name: Name,
    project: Project,
    checkout: TempDir,
}

impl<'case> Side<'case> {
    const PAGE: &'static str = "app:site/process:serve";

    const ROWS: &'static str = "app:site/database:db";

    fn new((studio, names): (&'case Deployment<2>, &'case Names), machine: &'case Machine, subdomain: Option<&'static str>, resources: Value) -> Result<Self, Box<dyn Error>> {
        let name = Name::try_new(unique("side"))?;
        let project = project(&name, &literal!(Name, "production"));
        Ok(Self { studio, names, machine, subdomain, resources, name, project, checkout: TempDir::new_in(studio.path("."))? })
    }

    fn lends(&self, object: &str) -> String { format!("{}/production/{object}", self.name) }

    fn define(&self, lent: Option<(&Self, &[&str], &[(&str, &str, &str)])>) -> io::Result<()> {
        let site = lent.map(|(_, _, imports)| {
            let env = imports.iter().map(|(variable, from, field)| (*variable, json!({ "output": { "from": from, "field": field } }))).collect::<BTreeMap<_, _>>();
            app("site", &self.resources, &json!({ "serve": with(answering("site"), &json!({ "env": env })) }))
        });
        let grants = lent.map_or_default(|(other, objects, _)| objects.iter().map(|object| json!({ "from": object, "to": [format!("{}/production", other.name)] })).collect::<Vec<_>>());
        let route = lent.map(|_| json!({ "target": Self::PAGE, "subdomain": self.subdomain }));
        let public = json!({
            "id": "environment:production",
            "zone": { "cloudflare.zone": { "id": format!("zone:{HOST}") } },
            "ingress": { "entrances": { "machine": format!("machine:{}", self.machine.name()), "addresses": [self.machine.address()] }, "ttl": TTL.as_secs() },
            "routes": route.as_slice(), "grants": grants
        });
        let production = with(public, &office(self.studio, self.machine));
        let document = json!({ "schema": env!("CARGO_PKG_VERSION"), "backend": self.name, "apps": site.as_slice(), "environments": [production] });
        fs_err::write(self.checkout.path().join("backend.ts"), format!("export default {document};\n"))
    }

    async fn output(&self, arguments: &[&str]) -> Result<Output, Box<dyn Error>> {
        let mut command = self.studio.elsewhere(arguments);
        command.current_dir(&self.checkout).envs(internet());
        Ok(timeout(WITHIN, self.names.entered(&command)?.output()).await??)
    }

    async fn apply(&self) -> Result<Report, Box<dyn Error>> { Report::read(&self.output(&["apply", "--json", "production"]).await?) }

    async fn converge(&self) -> Result<(), Box<dyn Error>> { self.apply().await?.whole() }

    async fn pin(&self, contract: &str) -> Result<String, Box<dyn Error>> {
        let output = self.output(&["plan", "--json", "production"]).await?;
        let plan: Value = read(&output.stdout).map_err(|error| format!("{error}: {output:?}"))?;
        let missing = plan.get("imports").and_then(|imports| imports.get(contract)?.get("missing")).ok_or_else(|| format!("the plan asks for no revision of {contract}: {plan}"))?;
        match serde_path_to_error::deserialize::<_, Absence>(missing)? {
            Absence::Unpinned { pin } => Ok(pin.to_string()),
            other => Err(format!("{contract} is not granted: {other:?}").into()),
        }
    }

    async fn program(&self) -> Result<Option<String>, Box<dyn Error>> { Containers::of(&self.machine.docker, &self.project).newest(Self::PAGE).await }

    fn reads(&self, program: &str, variable: &str) -> io::Result<String> { Ok(self.machine.exec(&["docker", "exec", program, "printenv", variable])?.trim().to_owned()) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn queried(machine: &Machine, program: &str, url: &Url, statement: &str) -> Result<Vec<String>, Box<dyn Error>> {
    const ASK: &str = r#"mkdir -p "${2%/*}"; cat >"$2"; exec psql "$1" -XAtc "$3""#;
    let stated = parameter(url, "sslrootcert");
    let trusted = stated.as_ref().map(|authority| machine.exec(&["docker", "exec", program, "cat", authority])).transpose()?.unwrap_or_default();
    let authority = stated.unwrap_or_else(|| "/tmp/none.crt".to_owned());
    let (network, client) = (format!("--network=container:{program}"), ServiceEngine::Postgres.image().to_string());
    let words = machine.system.exec(&["docker", "run", "--rm", "--interactive", &network, &client, "sh", "-ec", ASK, "sh", url.as_str(), &authority, statement], &trusted)?;
    Ok(words.lines().map(str::to_owned).collect())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn an_app_that_only_others_use_keeps_its_login_and_two_that_use_each_other_end_one_apply_after_the_other() -> Result<(), Box<dyn Error>> {
    let systems = Runtime::new()?;
    let studio = systems.block_on(Deployment::on("mutual", ["web", "edge"]))?;
    with_names(&studio, async |site| {
        let [web, edge] = &studio.machines;
        let (first, second) = (Side::new((&studio, site.names), web, None, json!({}))?, Side::new((&studio, site.names), edge, Some("beside"), json!({ "db": { "postgres": {} } }))?);
        let named = [second.lends(Side::PAGE), second.lends(Side::ROWS), first.lends(Side::PAGE)];
        let define = |[page, rows, other]: &[String; 3]| {
            first.define(Some((&second, &[Side::PAGE], &[("PEER", page, "publicUrl"), ("ROWS", rows, "url")])))?;
            second.define(Some((&first, &[Side::PAGE, Side::ROWS], &[("PEER", other, "publicUrl")])))
        };
        define(&named)?;
        first.apply().await?;
        second.apply().await?;
        let [page, rows, other] = &named;
        define(&[first.pin(page).await?, first.pin(rows).await?, second.pin(other).await?])?;
        for side in [&first, &second, &first, &second] {
            side.apply().await?;
        }
        let running = async |side: &Side<'_>| side.program().await?.ok_or_else(|| Box::<dyn Error>::from(format!("the app of {} does not run", side.name)));
        let (one, two) = (running(&first).await?, running(&second).await?);
        let read = [first.reads(&one, "PEER")?, second.reads(&two, "PEER")?].try_map(|url| Url::parse(&url))?;
        assert_eq!(read.each_ref().map(Url::host_str), [Some(format!("beside.{HOST}").as_str()), Some(HOST)], "the public URL of the other side");
        let rows = Url::parse(&first.reads(&one, "ROWS")?)?;

        first.define(None)?;
        first.converge().await?;
        assert_eq!(first.program().await?, Some(one.clone()), "the other side uses the app that left the definition");
        second.converge().await?;
        assert_eq!(queried(web, &one, &rows, "SELECT 1")?, ["1"], "the login of an app that runs on for others, after an apply of the side that issued it");
        second.define(None)?;
        second.converge().await?;
        assert_eq!((first.program().await?, second.program().await?), (Some(one), None), "an app that runs on only for others holds no app of theirs");
        first.converge().await?;
        assert_eq!(first.program().await?, None, "nobody uses the first app any more");
        Ok(())
    })
}
