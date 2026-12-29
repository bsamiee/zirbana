use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::Path;
use std::process::{Command, Output};

use itertools::Itertools;
use serde_json::{Value, json};
use tempfile::TempDir;
use zirbana::project::Version;
use zirbana_bindings::{Builders, Language};
use zirbana_project_tests::packages::nuget_config;

use crate::ordered;
use crate::programs::{Failure, ROOT, output_text, read_evaluation};

// --- [VALUES] --------------------------------------------------------------------------

const MOVED: &str = "tests/fixtures/definitions/queue-homes/moved";

const HEAD: &str = "#:package Zirbana.Definition@*\n\nusing Zirbana.Definition;\nusing static Zirbana.Definition.Builders;\n\n";

// --- [TYPES] ---------------------------------------------------------------------------

struct Program(TempDir);

impl Program {
    fn new(files: impl IntoIterator<Item = (impl AsRef<Path>, impl AsRef<[u8]>)>) -> Result<Self, Failure> {
        let folder = TempDir::new_in(env!("CARGO_TARGET_TMPDIR"))?;
        files.into_iter().try_for_each(|(path, text)| fs_err::write(folder.path().join(path), text))?;
        fs_err::write(folder.path().join("NuGet.Config"), nuget_config(Path::new(env!("CARGO_TARGET_TMPDIR")))?)?;
        Ok(Self(folder))
    }

    fn moved(entry: &str) -> Result<Self, Failure> {
        let folder = Path::new(ROOT).join(MOVED);
        let files = [entry, "Parts.cs"].map(|name| fs_err::read(folder.join(name)).map(|text| (name, text)));
        Self::new(files.into_iter().collect::<Result<Vec<_>, _>>()?)
    }

    fn dotnet<'argument>(&self, command: &[&'argument str], arguments: impl IntoIterator<Item = &'argument OsStr>) -> Result<Output, Failure> {
        const PROPERTIES: [&str; 2] = ["--property:PublishAot=false", "--property:DeterministicSourcePaths=false"];
        Ok(Command::new("dotnet").args(command).args(PROPERTIES).args(arguments).current_dir(&self.0).output()?)
    }

    fn evaluate(&self) -> Result<(Value, BTreeMap<String, (String, usize)>), Failure> {
        let written = TempDir::new_in(env!("CARGO_TARGET_TMPDIR"))?;
        let output = self.dotnet(&["run", "--no-launch-profile"], ["--file", "backend.cs", "--"].into_iter().map(OsStr::new).chain([written.path().as_os_str()]))?;
        output.status.success().then(|| read_evaluation(written.path())).ok_or_else(|| output_text(&output))?
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_csharp_definition_keeps_its_names_in_another_file_and_order() -> Result<(), Failure> {
    let wanted = fs_err::read_to_string(Path::new(ROOT).join(MOVED).with_file_name("document.json"))?.replace("<version>", Version::VERSION);
    let (moved, sites) = Program::moved("backend.cs")?.evaluate()?;
    assert_eq!(ordered(moved), ordered(zirbana::decoding::read(wanted.as_bytes())?));
    let written = ["/local/instances/0", "/environments/0", ""].map(|place| sites.get(place).cloned());
    let line = |file: &str, start: &str| -> Result<_, Failure> {
        let text = fs_err::read_to_string(Path::new(ROOT).join(MOVED).join(file))?;
        Ok(text.lines().position(|line| line.trim_start().starts_with(start)).map(|index| (file.to_owned(), index + 1)))
    };
    let wanted = [line("Parts.cs", "public static Instance Shared")?, line("backend.cs", "var live")?, line("backend.cs", "return Backend")?];
    assert_eq!(written, wanted, "a record stands where its builder was called, inside a function as well");
    Ok(())
}

#[test]
fn a_csharp_compiler_refuses_each_misuse_and_nothing_else() -> Result<(), Failure> {
    let program = Program::moved("misuse.cs")?;
    let text = fs_err::read_to_string(program.0.path().join("misuse.cs"))?;
    let listed = text.lines().enumerate().map(|(index, line)| (index + 1, line)).skip_while(|(_, line)| *line != "[").skip(1).take_while(|(_, line)| *line != "];");
    let wanted = listed.map(|(number, _)| number).collect::<BTreeSet<_>>();
    let printed = output_text(&program.dotnet(&["build"], [OsStr::new("misuse.cs")])?);
    let place = |line: &str| line.split_once(": error CS").and_then(|(place, _)| place.rsplit_once(".cs(")?.1.split(',').next()?.parse::<usize>().ok());
    assert_eq!(printed.lines().filter_map(place).collect::<BTreeSet<_>>(), wanted, "{printed}");
    Ok(())
}

#[test]
fn what_no_document_can_say_is_refused_in_csharp() -> Result<(), Failure> {
    let statements = r#"string Thrown(Func<object> action)
{
    try { return $"{action()}"; } catch (Exception error) { return error.Message; }
}

var (db, both, alone) = (Postgres(), Postgres(), Postgres());
var several = App("several", Node("api"), processes: new() { ["web"] = new() { Port = 1 }, ["admin"] = new() { Port = 2 } });
Console.Error.WriteLine(Thrown(() => Route(several)));
Console.Error.WriteLine(Thrown(() => $"{db.Url}"));
Console.Error.WriteLine(Thrown(() => several.Resource(db)));
Tree data = new();
data["loop"] = data;
var api = App("api", Node("api"),
    resources: new() { ["db"] = db, ["one"] = both, ["two"] = both, ["jobs"] = Queue(database: alone), ["mail"] = Queue(database: both) },
    settings: new() { ["half"] = "\ud800" },
    env: new() { ["NOWHERE"] = alone.Url, ["LOOP"] = Json(data) });
var web = App("web", Node("web"), resources: new() { ["db"] = db });
return Backend("studio", apps: [api, web], environments: [Environment("live", containers: [Container("c", image: "i", env: new() { ["URL"] = db.Url })])]).Write(args);"#;
    let printed = Program::new([("backend.cs", [HEAD, statements].concat())])?.evaluate().err().map_or_default(|error| error.to_string());
    let wanted = [
        "app:several has several processes. Choose web or admin",
        "Postgres(...).Url has no text before the program runs",
        "app:several declares Postgres(...) under no key",
        "backend.cs:19: the value at `apps[0].resources.jobs.queue.database` holds Postgres(...), which app:api declares under no key",
        "backend.cs:19: the value at `apps[0].resources.mail.queue.database` holds Postgres(...), which app:api declares as one and two",
        "backend.cs:18: the value at `apps[0].settings.half` holds text with half a character",
        "backend.cs:18: the value at `apps[0].env.NOWHERE` holds Postgres(...).Url, which no app declares",
        "backend.cs:21: the value at `apps[0].env.LOOP.json.value.object.loop` holds itself",
        "holds Postgres(...).Url, which is app:api/database:db and app:web/database:db. Take it from one app",
    ];
    assert_eq!(wanted.into_iter().filter(|refusal| !printed.contains(refusal)).collect_vec(), Vec::<&str>::new(), "{printed}");
    Ok(())
}

#[test]
fn csharp_text_and_data_reach_the_document_as_they_are_stated() -> Result<(), Failure> {
    let statements = r#"var version = 3;
var db = Postgres();
var api = App("api", Node("api"),
    resources: new() { ["db"] = db },
    settings: new() { ["token"] = Setting(Secret("TOKEN")) },
    env: new()
    {
        ["PATH"] = $"/v{version:000}",
        ["PORT"] = $"{db.Port}",
        ["DATA"] = Json(new() { ["none"] = null, ["half"] = 0.5, ["one"] = 1.0, ["hosts"] = [db.Host, "b", 2, $"{db.Host}/{version}"], ["empty"] = new(), ["list"] = [] }),
    });
return Backend("studio", apps: [api], environments: [Environment("live", routes: [Route(api)])]).Write(args);"#;
    let (document, sites) = Program::new([("backend.cs", [HEAD, statements].concat())])?.evaluate()?;
    let output = |field: &str| json!({ "output": { "from": "app:api/database:db", "field": field } });
    let hosts = json!({ "array": [output("host"), "b", 2, { "join": { "parts": [output("host"), "/", "3"] } }] });
    let data = json!({ "none": null, "half": 0.5, "one": 1.0, "hosts": hosts, "empty": { "object": {} }, "list": { "array": [] } });
    let wanted = json!({ "PATH": "/v003", "PORT": { "join": { "parts": [output("port")] } }, "DATA": { "json": { "value": { "object": data } } } });
    let found = ["/apps/0/env", "/apps/0/settings/token", "/environments/0/routes/0/target"].map(|place| document.pointer(place).cloned());
    assert_eq!(found, [Some(wanted), Some(json!({ "secret": { "name": "TOKEN" } })), Some(json!("app:api/process:web"))]);
    let lines = ["/apps/0", "/apps/0/settings/token", "/apps/0/env/DATA"].map(|place| sites.get(place).map(|(_, line)| *line));
    assert_eq!(lines, [Some(8), Some(10), Some(15)], "each builder stands at the line of its call");
    Ok(())
}

#[test]
fn a_field_reaches_the_record_under_any_name_in_csharp() -> Result<(), Failure> {
    let rule = |tag: &str| {
        let payload = json!({ "properties": { "in": { "type": "string" } }, "required": ["in"] });
        json!({ "x-builder": { "builder": ["in"] }, "properties": { tag: payload }, "required": [tag] })
    };
    let schema = schemars::Schema::try_from(json!({
        "title": "Backend",
        "x-builder": { "builder": ["max-size"] },
        "properties": {
            "2fa": { "type": "boolean" }, "max-size": { "type": "integer" }, "read-only": { "type": "boolean" }, "rest": { "$ref": "#/$defs/Rest" },
            "rules": { "items": { "$ref": "#/$defs/Rule" } }, "window": { "$ref": "#/$defs/Window" }
        },
        "required": ["max-size"],
        "$defs": {
            "Rest": { "type": "object" }, "Rule": { "anyOf": [rule("delete"), rule("none")] },
            "Window": { "properties": { "from": { "enum": ["a", "b"] }, "max-age": { "type": "integer" } }, "required": ["from"] }
        }
    }))?;
    let rendered = Builders::compile(&schema).map_err(|errors| errors.first().to_string())?.render(Language::CSharp, "Zirbana.Definition", "1.0.0");
    let runtime =
        ["Declaration.cs", "Evaluation.cs", "Expression.cs"].map(|file| fs_err::read_to_string(Path::new(ROOT).join("sdks/dotnet/Zirbana.Definition").join(file)).map(|text| (file.into(), text)));
    let includes = rendered.keys().map(|path| format!("#:include {}\n", path.display())).chain(["Declaration.cs", "Evaluation.cs", "Expression.cs"].map(|file| format!("#:include {file}\n"))).join("");
    let program = format!(
        r#"{includes}
using Zirbana.Definition;
using static Zirbana.Definition.Builders;

return Backend(5, _2fa: true, readOnly: true, window: new() {{ From = WindowFrom.A, MaxAge = 1 }}, rest: new(), rules: [Delete("a"), None("b")]).Write(args);
"#
    );
    let files = iter::chain(rendered, runtime.into_iter().collect::<Result<Vec<_>, _>>()?).chain([("backend.cs".into(), program)]);
    let (document, _) = Program::new(files)?.evaluate()?;
    let rules = json!([{ "delete": { "in": "a" } }, { "none": { "in": "b" } }]);
    assert_eq!(document, json!({ "2fa": true, "max-size": 5, "read-only": true, "window": { "from": "a", "max-age": 1 }, "rest": {}, "rules": rules }));
    Ok(())
}
