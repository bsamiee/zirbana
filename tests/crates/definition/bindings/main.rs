mod programs;

use core::iter;
use std::collections::BTreeMap;
use std::io;
use std::path::Path;
use std::process::{Command, Output};

use itertools::Itertools;
use rstest::rstest;
use serde_json::Value;
use tempfile::TempDir;
use zirbana::project::{Document, Version};
use zirbana_bindings::Bindings;
use zirbana_project_tests::samples::documents;

use crate::programs::{Language, Program};

type Failure = Box<dyn core::error::Error>;

// --- [VALUES] --------------------------------------------------------------------------

const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../..");
const PYTHON_PACKAGES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../sdks/python/zirbana/python");

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Language {
    fn file(self, stem: &str) -> String {
        match self {
            Self::TypeScript => format!("{stem}.ts"),
            Self::Python => format!("{stem}.py"),
        }
    }

    fn assert_typed(self, project: &Path, stems: &[impl AsRef<str>]) -> io::Result<()> {
        let (checker, options): (_, &[&str]) = match self {
            Self::TypeScript => (concat!(env!("CARGO_MANIFEST_DIR"), "/../../../node_modules/.bin/tsc"), &[
                "--noEmit",
                "--strict",
                "--exactOptionalPropertyTypes",
                "--module",
                "nodenext",
                "--allowImportingTsExtensions",
                "--types",
                "node",
                "--pretty",
                "false",
            ]),
            Self::Python => ("ty", &["check", "--project", ROOT, "--extra-search-path", PYTHON_PACKAGES]),
        };
        let output = Command::new(checker).args(options).args(stems.iter().map(|stem| project.join(self.file(stem.as_ref())))).output()?;
        assert!(output.status.success(), "{}", printed(&output));
        Ok(())
    }

    fn evaluated(self, project: &Path, stem: &str) -> Result<(Value, BTreeMap<String, (String, usize)>), Failure> {
        let (runtime, evaluator): (_, &[&str]) = match self {
            Self::TypeScript => ("node", &[concat!(env!("CARGO_MANIFEST_DIR"), "/../../../sdks/typescript/zirbana/evaluation.ts")]),
            Self::Python => ("python3", &["-B", "-m", "zirbana.evaluation"]),
        };
        let written = TempDir::new_in(env!("CARGO_TARGET_TMPDIR"))?;
        let output = Command::new(runtime).args(evaluator).arg(written.path()).arg(self.file(stem)).env("PYTHONPATH", PYTHON_PACKAGES).current_dir(project).output()?;
        if !output.status.success() {
            return Err(printed(&output).into());
        }
        let document = zirbana::decoding::read(&fs_err::read(written.path().join("document.json"))?)?;
        let sites = zirbana::decoding::read::<Vec<(Vec<Value>, String, usize)>>(&fs_err::read(written.path().join("positions.json"))?)?;
        let place = |steps: Vec<Value>| steps.iter().fold(String::new(), |above, step| format!("{above}/{}", step.as_str().map_or_else(|| step.to_string(), str::to_owned)));
        Ok((document, sites.into_iter().map(|(steps, file, line)| (place(steps), (file, line))).collect()))
    }

    fn stated(self, statements: &str) -> Result<Value, Failure> {
        let names = "app, backend, environment, local, node, postgres, queue, route";
        let import = match self {
            Self::TypeScript => format!("import {{ {names} }} from 'zirbana';"),
            Self::Python => format!("from zirbana import {names}"),
        };
        let project = TempDir::new_in(env!("CARGO_TARGET_TMPDIR"))?;
        fs_err::write(project.path().join(self.file("backend")), format!("{import}\n{statements}\n"))?;
        self.evaluated(project.path(), "backend").map(|(document, _)| document)
    }
}

fn printed(output: &Output) -> String { [&output.stdout, &output.stderr].map(|bytes| String::from_utf8_lossy(bytes).into_owned()).concat() }

fn ordered(value: Value) -> Value {
    match value {
        Value::Array(items) => Value::Array(items.into_iter().map(ordered).sorted_by_key(|item| item.get("id").map(ToString::to_string)).collect()),
        Value::Object(fields) => fields.into_iter().map(|(key, field)| (key, ordered(field))).collect(),
        _ => value,
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
fn each_builder_writes_its_record_and_its_line_in_each_language(#[values(Language::TypeScript, Language::Python)] language: Language) -> Result<(), Failure> {
    let schema = Document::schema();
    let project = TempDir::new_in(env!("CARGO_TARGET_TMPDIR"))?;
    let programs = documents(true).into_iter().enumerate().map(|(index, document)| {
        let (stem, program) = (format!("document{index}"), Program::new(language, schema.as_value(), &document));
        fs_err::write(project.path().join(language.file(&stem)), &program.text)?;
        let (found, sites) = language.evaluated(project.path(), &stem)?;
        assert_eq!(found, program.document, "{}", program.text);

        let line = |place: &str| iter::successors(Some(place), |held| Some(held.rsplit_once('/')?.0)).find_map(|held| program.lines.get(held)).copied();
        let places = iter::chain(program.lines.keys(), sites.keys());
        let wanted = places.filter_map(|place| Some((place.clone(), (language.file(&stem), line(place)?)))).collect::<BTreeMap<_, _>>();
        assert_eq!(sites, wanted, "each value stands at the line that writes it, in TypeScript at the line of its call: {}", program.text);
        Ok(stem)
    });
    let stems = programs.collect::<Result<Vec<_>, Failure>>()?;
    Ok(language.assert_typed(project.path(), &stems)?)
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
    let (moved, sites) = language.evaluated(&definitions.join("moved"), "backend")?;
    assert_eq!(ordered(moved), ordered(wanted));
    let written = sites.get("/local/instances/0").map(|(file, _)| file.as_str());
    assert_eq!(written, Some(language.file("parts").as_str()), "a record stands where its builder was called, inside a function as well");
    Ok(())
}

#[rstest]
fn a_type_checker_refuses_each_misuse_and_nothing_else(#[values(Language::TypeScript, Language::Python)] language: Language) -> io::Result<()> {
    language.assert_typed(&Path::new(ROOT).join("tests/fixtures/definitions/queue-homes/moved"), &["backend", "misuse"])
}

#[rstest]
#[case::typescript(
    Language::TypeScript,
    "const api = app('api', node('api'));
const home = route(api);
export default backend('studio', api, app('web', node('web'), { resources: { api } }), environment('live', home), environment('preview', home));"
)]
#[case::python(
    Language::Python,
    "api = app('api', node('api'))
home = route(api)
project = backend('studio', api, app('web', node('web'), resources={'api': api}), environment('live', home), environment('preview', home))"
)]
fn an_app_without_processes_stands_for_the_one_it_implies_wherever_it_is_passed(#[case] language: Language, #[case] statements: &str) -> Result<(), Failure> {
    let document = language.stated(statements)?;
    let found = ["/apps/1/resources/api/process", "/environments/0/routes/0/target", "/environments/1/routes/0/target"].map(|place| document.pointer(place).and_then(Value::as_str));
    assert_eq!(found, [Some("app:api/process:web"); 3], "one route stated in two environments stands in both");
    Ok(())
}

#[rstest]
#[case::several_processes(
    "app:api has several processes. Choose web or admin",
    "const api = app('api', node('api'), { processes: { web: { port: 1 }, admin: { port: 2 } } });
export default backend('studio', api, environment('live', route(api)));",
    "api = app('api', node('api'), processes={'web': {'port': 1}, 'admin': {'port': 2}})
project = backend('studio', api, environment('live', route(api)))"
)]
#[case::request_under_no_key(
    "<file>:2: the value at `apps[0].resources.jobs.queue.database` holds postgres(...), which app:api declares under no key",
    "export default backend('studio', app('api', node('api'), { resources: { jobs: queue({ database: postgres() }) } }));",
    "project = backend('studio', app('api', node('api'), resources={'jobs': queue(database=postgres())}))"
)]
#[case::request_under_two_keys(
    "<file>:3: the value at `apps[0].resources.jobs.queue.database` holds postgres(...), which app:api declares as db and copy",
    "const db = postgres();
export default backend('studio', app('api', node('api'), { resources: { db, copy: db, jobs: queue({ database: db }) } }));",
    "db = postgres()
project = backend('studio', app('api', node('api'), resources={'db': db, 'copy': db, 'jobs': queue(database=db)}))"
)]
#[case::list_of_declarations(
    "backend() takes app, environment, local, or telemetry as its builder returns it",
    "export default backend('studio', [app('api', node('api'))]);",
    "project = backend('studio', [app('api', node('api'))])"
)]
#[case::second_of_a_single_part("backend() takes one local", "export default backend('studio', local(), local());", "project = backend('studio', local(), local())")]
#[case::record_holding_itself(
    "<file>:4: the value at `apps[0].settings.loop` holds itself",
    "const settings = {};
settings.loop = settings;
export default backend('studio', app('api', node('api'), { settings }));",
    "settings = {}
settings['loop'] = settings
project = backend('studio', app('api', node('api'), settings=settings))"
)]
#[case::option_stated_as_undefined("<file>:2: the value at `apps[0].resources` holds undefined", "export default backend('studio', app('api', node('api'), { resources: undefined }));")]
#[case::map_json_writes_as_nothing(
    "<file>:2: the value at `apps[0].settings.regions` holds",
    "export default backend('studio', app('api', node('api'), { settings: { regions: new Map([['eu', 1]]) } }));"
)]
#[case::promise_nobody_awaited("<file>:2: the value at `apps[0].settings.region` holds", "export default backend('studio', app('api', node('api'), { settings: { region: Promise.resolve('eu') } }));")]
#[case::name_of_a_variable_that_is_not_set("app() takes its name as text, and was given undefined", "export default backend('studio', app(process.env.UNSET_NAME, node('api')));")]
#[case::app_exported_in_place_of_the_backend("`backend.ts` declares no backend", "export default app('api', node('api'));")]
#[case::whole_number_javascript_rounds(
    "<file>:2: the value at `apps[0].settings.limit` holds 9007199254740992",
    "export default backend('studio', app('api', node('api'), { settings: { limit: 9007199254740993 } }));"
)]
fn what_no_document_can_say_is_refused_in_each_language_that_states_it(#[case] refusal: &str, #[case] typescript: &str, #[case(opt)] python: Option<&str>) {
    for (language, statements) in iter::chain([(Language::TypeScript, typescript)], python.map(|statements| (Language::Python, statements))) {
        let refusal = refusal.replace("<file>", &language.file("backend"));
        let printed = language.stated(statements).map_err(|error| error.to_string().replace('"', "'"));
        assert!(printed.as_ref().is_err_and(|found| found.contains(&refusal)), "{language:?} printed {printed:?}");
    }
}
