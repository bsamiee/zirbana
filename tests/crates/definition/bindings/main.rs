mod programs;

use core::iter;
use std::collections::BTreeMap;
use std::path::Path;
use std::process::{Command, Output};

use itertools::Itertools;
use rstest::rstest;
use serde_json::Value;
use tempfile::TempDir;
use zirbana::errors::Pointer;
use zirbana::project::{Document, Version};
use zirbana_bindings::Bindings;
use zirbana_project_tests::samples::documents;

use crate::programs::{Language, Program};

type Failure = Box<dyn core::error::Error>;

// --- [VALUES] --------------------------------------------------------------------------

const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../..");

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Language {
    fn file(self, stem: &str) -> String { format!("{stem}.{}", if self == Self::TypeScript { "ts" } else { "py" }) }

    fn checks(self, project: &Path, files: &[&str]) -> std::io::Result<Output> {
        let (root, files) = (Path::new(ROOT), files.iter().map(|stem| project.join(self.file(stem))));
        match self {
            Self::TypeScript => {
                let options = ["--noEmit", "--strict", "--exactOptionalPropertyTypes", "--module", "nodenext", "--allowImportingTsExtensions", "--types", "node", "--pretty", "false"];
                Command::new(root.join("node_modules/.bin/tsc")).args(options).args(files).output()
            }
            Self::Python => Command::new("ty").args(["check", "--project", ROOT, "--extra-search-path"]).arg(root.join("sdks/python/zirbana/python")).args(files).output(),
        }
    }

    fn evaluated(self, project: &Path) -> Result<(Value, BTreeMap<Pointer, (String, usize)>), Failure> {
        let (root, written) = (Path::new(ROOT), TempDir::new_in(env!("CARGO_TARGET_TMPDIR"))?);
        let mut command = match self {
            Self::TypeScript => {
                let mut node = Command::new("node");
                node.arg(root.join("sdks/typescript/zirbana/evaluation.ts"));
                node
            }
            Self::Python => {
                let mut python = Command::new("python3");
                python.args(["-B", "-m", "zirbana.evaluation"]).env("PYTHONPATH", root.join("sdks/python/zirbana/python"));
                python
            }
        };
        let output = command.arg(written.path()).arg(self.file("backend")).current_dir(project).output()?;
        if !output.status.success() {
            return Err(printed(&output).into());
        }
        let document = zirbana::decoding::read(&fs_err::read(written.path().join("document.json"))?)?;
        let sites = zirbana::decoding::read::<Vec<(Pointer, String, usize)>>(&fs_err::read(written.path().join("positions.json"))?)?;
        Ok((document, sites.into_iter().map(|(place, file, line)| (place, (file, line))).collect()))
    }
}

fn printed(output: &Output) -> String { [&output.stdout, &output.stderr].map(|bytes| String::from_utf8_lossy(bytes).into_owned()).concat() }

fn merged(rows: Vec<Value>) -> Option<Value> {
    rows.into_iter().reduce(|mut held, mut row| {
        for list in ["apps", "environments"] {
            if let (Some(held), Some(row)) = (held.get_mut(list).and_then(Value::as_array_mut), row.get_mut(list).and_then(Value::as_array_mut)) {
                held.append(row);
            }
        }
        held
    })
}

fn ordered(value: Value) -> Value {
    match value {
        Value::Array(items) => Value::Array(items.into_iter().map(ordered).sorted_unstable_by_key(|item| item.get("id").map(ToString::to_string)).collect()),
        Value::Object(fields) => fields.into_iter().map(|(key, field)| (key, ordered(field))).collect(),
        _ => value,
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
fn each_builder_writes_its_record_and_its_line_in_each_language(#[values(Language::TypeScript, Language::Python)] language: Language, #[values(0, 1)] half: usize) -> Result<(), Failure> {
    let schema = Document::schema();
    let mut document = merged(documents(true).into_iter().skip(2 + half).step_by(2).collect()).ok_or("the schema admits no document")?;
    let requests = document.get_mut("apps").and_then(Value::as_array_mut).into_iter().flatten().filter_map(|app| app.get_mut("resources")?.as_object_mut()).flat_map(|held| held.values_mut());
    let received = requests.filter_map(|request| request.pointer_mut("/receive/queue")?.as_object_mut());
    received.for_each(|queue| drop(queue.remove("database")));

    let project = TempDir::new_in(env!("CARGO_TARGET_TMPDIR"))?;
    let (program, text) = Program::new(language, schema.as_value(), &document);
    fs_err::write(project.path().join(language.file("backend")), &text)?;
    let (found, sites) = language.evaluated(project.path())?;
    assert_eq!(found, document, "{text}");

    let lines = program.lines.iter().map(|(place, line)| (place, (language.file("backend"), *line))).collect::<BTreeMap<_, _>>();
    assert_eq!(program.calls.iter().filter(|place| !sites.contains_key(*place)).collect::<Vec<_>>(), Vec::<&Pointer>::new(), "each builder call has a line");
    let called = |place: &Pointer| {
        let above = iter::successors(Some(&*place.0), |steps| steps.split_last().map(|(_, above)| above));
        above.filter_map(|steps| program.calls.iter().find(|call| &*call.0 == steps)).find_map(|call| lines.get(call))
    };
    let written = |place: &Pointer| if language == Language::Python { lines.get(place) } else { called(place) };
    assert_eq!(sites.iter().filter(|(place, site)| written(place) != Some(site)).collect::<Vec<_>>(), Vec::new(), "each value stands at the line that writes it, in TypeScript at the line of its call");
    let unplaced = lines.keys().filter(|place| language == Language::Python && !sites.contains_key(**place)).collect::<Vec<_>>();
    assert_eq!(unplaced, Vec::<&&Pointer>::new(), "each argument and each key of a literal has a line in Python");

    let checked = language.checks(project.path(), &["backend"])?;
    assert!(checked.status.success(), "{}", printed(&checked));
    Ok(())
}

#[test]
fn the_packages_ship_what_the_schema_renders() -> Result<(), Failure> {
    let schema = Document::schema();
    let bindings = Bindings::compile(&schema).map_err(|errors| errors.first().to_string())?;
    for (language, package) in [(zirbana_bindings::Language::TYPESCRIPT, "sdks/typescript/zirbana"), (zirbana_bindings::Language::PYTHON, "sdks/python/zirbana")] {
        for file in bindings.render(language, "zirbana", Version::VERSION) {
            let shipped = Path::new(ROOT).join(package).join(file.path);
            assert!(fs_err::read_to_string(&shipped)? == file.source, "`cargo xtask generate` writes another {}", shipped.display());
        }
    }
    Ok(())
}

#[rstest]
fn a_definition_keeps_its_names_in_another_file_order_and_spelling(#[values(Language::TypeScript, Language::Python)] language: Language) -> Result<(), Failure> {
    let definitions = Path::new(ROOT).join("tests/fixtures/definitions/queue-homes");
    let wanted = zirbana::decoding::read::<Value>(fs_err::read_to_string(definitions.join("document.json"))?.replace("<version>", Version::VERSION).as_bytes())?;
    let (moved, sites) = language.evaluated(&definitions.join("moved"))?;
    assert_eq!(ordered(moved), ordered(wanted));
    let files = sites.iter().map(|(place, (file, _))| (place.to_string(), Path::new(file).file_stem())).collect::<BTreeMap<_, _>>();
    let written = ["local.instances[0]", "environments[0].instances[0]", "apps[0]"].map(|place| files.get(place).copied().flatten().and_then(|stem| stem.to_str()));
    assert_eq!(written, [Some("parts"), Some("backend"), Some("parts")], "a record stands where its builder was called, inside a function as well");
    Ok(())
}

#[rstest]
#[case::typescript(
    Language::TypeScript,
    "import { app, backend, environment, node, route } from 'zirbana';\nconst api = app('api', node('api'));\nexport default backend('studio', api, environment('live', route(api)));\n"
)]
#[case::python(Language::Python, "from zirbana import app, backend, environment, node, route\napi = app('api', node('api'))\nproject = backend('studio', api, environment('live', route(api)))\n")]
fn an_app_without_processes_stands_for_the_one_it_implies(#[case] language: Language, #[case] text: &str) -> Result<(), Failure> {
    let project = TempDir::new_in(env!("CARGO_TARGET_TMPDIR"))?;
    fs_err::write(project.path().join(language.file("backend")), text)?;
    let (document, _) = language.evaluated(project.path())?;
    assert_eq!(document.pointer("/environments/0/routes/0/target"), Some(&Value::from("app:api/process:web")));
    Ok(())
}

#[rstest]
fn a_type_checker_refuses_each_misuse_and_nothing_else(#[values(Language::TypeScript, Language::Python)] language: Language) -> Result<(), Failure> {
    let checked = language.checks(&Path::new(ROOT).join("tests/fixtures/definitions/queue-homes/moved"), &["backend", "misuse"])?;
    assert!(checked.status.success(), "{}", printed(&checked));
    Ok(())
}

#[rstest]
#[case::several_processes(
    "const api = app('api', node('api'), { processes: { web: { port: 1 }, admin: { port: 2 } } });\nexport default backend('studio', api, environment('live', route(api)));",
    "api = app('api', node('api'), processes={'web': {'port': 1}, 'admin': {'port': 2}})\nproject = backend('studio', api, environment('live', route(api)))",
    ["app:api has several processes. Choose web or admin"; 2]
)]
#[case::request_under_no_key(
    "export default backend('studio', app('api', node('api'), { resources: { jobs: queue({ database: postgres() }) } }));",
    "project = backend('studio', app('api', node('api'), resources={'jobs': queue(database=postgres())}))",
    ["`['apps'][0]['resources']['jobs']['queue']['database']` holds a request its app declares under no key", "backend.py:2: the value at `apps[0].resources.jobs.queue.database` holds postgres(...), which app:api declares under no key"]
)]
#[case::request_under_two_keys(
    "const db = postgres();\nexport default backend('studio', app('api', node('api'), { resources: { db, copy: db, jobs: queue({ database: db }) } }));",
    "db = postgres()\nproject = backend('studio', app('api', node('api'), resources={'db': db, 'copy': db, 'jobs': queue(database=db)}))",
    ["`['apps'][0]['resources']['jobs']['queue']['database']` holds a request its app declares as db and copy", "backend.py:3: the value at `apps[0].resources.jobs.queue.database` holds postgres(...), which app:api declares as db and copy"]
)]
#[case::record_no_builder_returned(
    "export default backend('studio', postgres() as never, app('web', node('web')));",
    "project = backend('studio', {'id': 'app:api'}, app('web', node('web')))",
    ["backend() takes app, environment, local, or telemetry as its builder returns it"; 2]
)]
#[case::second_of_a_single_part("export default backend('studio', local(), local());", "project = backend('studio', local(), local())", ["backend() takes one local"; 2])]
#[case::record_holding_itself(
    "const settings: Record<string, unknown> = {};\nsettings['loop'] = settings;\nexport default backend('studio', app('api', node('api'), { settings: settings as never }));",
    "settings = {}\nsettings['loop'] = settings\nproject = backend('studio', app('api', node('api'), settings=settings))",
    ["`['apps'][0]['settings']['loop']` holds itself", "backend.py:4: the value at `apps[0].settings.loop` holds itself"]
)]
#[case::whole_number_past_what_javascript_holds(
    "export default backend('studio', app('api', node('api'), { settings: { limit: 9007199254740993 } }));",
    "project = backend('studio', app('api', node('api'), settings={'limit': float('inf')}))",
    ["declares a backend JSON cannot hold", "backend.py:2: the value at `apps[0].settings.limit` holds inf"]
)]
fn what_no_document_can_say_is_refused_in_each_language_by_its_place(#[case] typescript: &str, #[case] python: &str, #[case] refusals: [&str; 2]) -> Result<(), Failure> {
    for ((language, text), refusal) in [
        (Language::TypeScript, format!("import {{ app, backend, environment, local, node, postgres, queue, route }} from 'zirbana';\n{typescript}\n")),
        (Language::Python, format!("from zirbana import app, backend, environment, local, node, postgres, queue, route\n{python}\n")),
    ]
    .into_iter()
    .zip(refusals)
    {
        let project = TempDir::new_in(env!("CARGO_TARGET_TMPDIR"))?;
        fs_err::write(project.path().join(language.file("backend")), text)?;
        let printed = language.evaluated(project.path()).err().map(|error| error.to_string().replace('"', "'"));
        assert!(printed.as_ref().is_some_and(|found| found.contains(refusal)), "{language:?} printed {printed:?}");
    }
    Ok(())
}
