mod programs;

use core::iter;
use std::collections::BTreeMap;
use std::panic::resume_unwind;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::{io, thread};

use itertools::Itertools;
use rstest::rstest;
use serde_json::{Value, json};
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
    let checked = |(index, document): (usize, Value)| {
        let (stem, program) = (format!("document{index}"), Program::new(language, schema.as_value(), &document));
        fs_err::write(project.path().join(language.file(&stem)), &program.text)?;
        let (found, sites) = language.evaluated(project.path(), &stem).map_err(|error| io::Error::other(error.to_string()))?;
        assert_eq!(found, program.document, "{}", program.text);

        let line = |place: &str| iter::successors(Some(place), |held| Some(held.rsplit_once('/')?.0)).find_map(|held| program.lines.get(held)).copied();
        let places = iter::chain(program.lines.keys(), sites.keys());
        let wanted = places.filter_map(|place| Some((place.clone(), (language.file(&stem), line(place)?)))).collect::<BTreeMap<_, _>>();
        assert_eq!(sites, wanted, "each value stands at the line that writes it, in TypeScript at the line of its call: {}", program.text);
        Ok(stem)
    };
    let stems = thread::scope(|scope| {
        let running = documents(true).into_iter().enumerate().map(|document| scope.spawn(|| checked(document))).collect_vec();
        running.into_iter().map(|run| run.join().unwrap_or_else(|failed| resume_unwind(failed))).collect::<io::Result<Vec<_>>>()
    })?;
    Ok(language.assert_typed(project.path(), &stems)?)
}

#[test]
fn what_a_definition_prints_and_writes_is_whole_when_its_evaluation_ends() -> Result<(), Failure> {
    let project = TempDir::new_in(env!("CARGO_TARGET_TMPDIR"))?;
    let program = "import { writeFile } from 'node:fs';
writeFile('report', Buffer.alloc(2 ** 24), () => {});
process.stderr.write('x'.repeat(2 ** 20));
throw new Error('the last line');";
    fs_err::write(project.path().join("backend.ts"), program)?;
    let printed = Language::TypeScript.evaluated(project.path(), "backend").map_err(|error| error.to_string());
    let is_whole = printed.is_err_and(|text| text.contains(&"x".repeat(1 << 20)) && text.contains("the last line"));
    assert_eq!((is_whole, fs_err::metadata(project.path().join("report"))?.len()), (true, 1 << 24));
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
#[case::absent_declaration("backend() takes app, environment, local, or telemetry as its builder returns it", "export default backend('studio', null);", "project = backend('studio', None)")]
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
#[case::name_of_a_variable_that_is_not_set("app() takes its name as text, and was given undefined", "export default backend('studio', app(process.env.UNSET_NAME, node('api')));")]
#[case::app_exported_in_place_of_the_backend("`backend.ts` declares no backend", "export default app('api', node('api'));")]
#[case::builder_exported_in_place_of_the_backend("`backend.ts` declares no backend", "export default backend;")]
#[case::record_in_place_of_a_name("app() takes its name as text, and was given", "export default backend('studio', app({}, node('api')));")]
#[case::request_in_place_of_a_key(
    "<file>:2: the value at `apps[0].seed` holds postgres(...), which app:api declares under no key",
    "export default backend('studio', app('api', node('api'), { seed: postgres() }));"
)]
fn what_no_document_can_say_is_refused_in_each_language_that_states_it(#[case] refusal: &str, #[case] typescript: &str, #[case(opt)] python: Option<&str>) {
    for (language, statements) in iter::chain([(Language::TypeScript, typescript)], python.map(|statements| (Language::Python, statements))) {
        let refusal = refusal.replace("<file>", &language.file("backend"));
        let printed = language.stated(statements).map_err(|error| error.to_string().replace('"', "'"));
        assert!(printed.as_ref().is_err_and(|found| found.contains(&refusal) && !found.contains("/sdks/")), "{language:?} printed {printed:?}, and a trace ends at the line of the author");
    }
}

#[rstest]
#[case::typescript(
    Language::TypeScript,
    &["undefined", "new Map([['eu', 1]])", "Promise.resolve('eu')", "9007199254740993", "NaN", "Symbol('eu')", "10n", "'\\ud800'", "node", "[new Set()]"]
)]
#[case::python(Language::Python, &["timedelta(1)", "{'eu'}", "b'eu'", "float('nan')", "'\\ud800'", "node", "[{1}]", "{1: 'eu'}"])]
fn every_value_no_document_holds_is_reported_in_one_run_at_its_line(#[case] language: Language, #[case] values: &[&str]) {
    let settings = values.iter().enumerate().map(|(index, value)| format!("'s{index}': {value},")).join("\n");
    let (statements, first, rows) = match language {
        Language::TypeScript => (format!("export default backend('studio', app('api', node('api'), {{ settings: {{\n{settings}\n}} }}));"), 2, 0),
        Language::Python => (format!("from datetime import timedelta; project = backend('studio', app('api', node('api'), settings={{\n{settings}\n}}))"), 3, 1),
    };
    let printed = language.stated(&statements).map_err(|error| error.to_string());
    let wanted = (0..values.len()).map(|index| format!("{}:{}: the value at `apps[0].settings.s{index}", language.file("backend"), first + rows * index));
    let reported = printed.as_ref().map_err(|text| text.lines().map(ToOwned::to_owned).collect_vec());
    assert!(reported.as_ref().is_err_and(|lines| lines.len() == values.len() && iter::zip(lines, wanted).all(|(found, wanted)| found.contains(&wanted))), "{reported:?}");
}

#[rstest]
#[case::names_nothing_declares_and_two_builders_share(
    json!({
        "title": "Backend",
        "properties": { "owner": { "type": "string", "x-builder": { "reference": ["proces"] } }, "region": { "$ref": "#/$defs/Region" } },
        "$defs": {
            "App": { "x-builder": { "builder": ["nmae"] }, "properties": { "name": { "type": "string" } } },
            "Cache": { "x-builder": { "builder": [] }, "properties": {} },
            "cache": { "x-builder": { "builder": [] }, "properties": {} },
        },
    }),
    &["`App` takes `nmae` by position", "`cache` makes a second builder", "`Backend` refers to `proces`", "`Backend` refers to `Region`"]
)]
#[case::fields_beside_flattened_variants(
    json!({ "title": "Backend", "properties": {}, "$defs": { "App": { "properties": { "name": { "type": "string" } }, "anyOf": [{ "type": "string" }] } } }),
    &["`$defs.App` states no type or more than one"]
)]
#[case::parameters_a_language_spells_alike(
    json!({
        "title": "Backend",
        "x-builder": { "builder": ["max-size", "max_size", "options"] },
        "properties": { "max-size": { "type": "integer" }, "max_size": { "type": "integer" }, "options": { "type": "string" }, "region": { "type": "string" } },
        "$defs": {
            "App": { "x-builder": { "builder": ["name"] }, "properties": { "name": { "type": "string" } } },
            "Group": { "x-builder": { "builder": ["declarations"] }, "properties": { "declarations": { "type": "string" }, "apps": { "items": { "$ref": "#/$defs/App" } } } },
        },
    }),
    &[
        "`Backend` gives two parameters the name `maxSize` in TypeScript",
        "`Backend` gives two parameters the name `options` in TypeScript",
        "`Backend` gives two parameters the name `max_size` in Python",
        "`Group` gives two parameters the name `declarations` in TypeScript",
        "`Group` gives two parameters the name `declarations` in Python",
    ]
)]
#[case::text_or_null(json!({ "title": "Backend", "properties": { "region": { "type": ["string", "null"] } } }), &["`properties.region.type` "])]
fn a_schema_whose_builders_would_lose_a_field_is_refused_at_each_place(#[case] schema: Value, #[case] wanted: &[&str]) -> Result<(), Failure> {
    let schema = schemars::Schema::try_from(schema)?;
    let faults = Bindings::compile(&schema).map(|_| ()).map_err(|errors| errors.iter().map(ToString::to_string).collect_vec());
    assert!(faults.as_ref().is_err_and(|found| found.len() == wanted.len() && iter::zip(found, wanted).all(|(found, start)| found.starts_with(start))), "{faults:?}");
    Ok(())
}

#[rstest]
#[case::typescript(zirbana_bindings::Language::TYPESCRIPT, "sdks/typescript/zirbana", &["values.ts", "package.json"], &[
    "node", "--input-type=module", "-e",
    "import { backend, delete_, none } from './definition.ts';
console.log(JSON.stringify(backend(5, { '2fa': true, 'read-only': true, window: { from: 'a', 'max-age': 1 }, rest: {}, rules: [delete_('a'), none('b')] })));",
])]
#[case::python(zirbana_bindings::Language::PYTHON, "sdks/python/zirbana", &["python/zirbana/_values.py", "python/zirbana/_lists.py"], &[
    "python3", "-B", "-c",
    "import json; from zirbana import Rest, Window, backend, delete, none
stated = backend(5, _2fa=True, read_only=True, window=Window({'from': 'a', 'max-age': 1}), rest=Rest(), rules=[delete('a'), none('b')])
print(json.dumps(stated, default=lambda held: {held._tag: held._record} if held._tag else held._record))",
])]
fn a_field_reaches_the_record_under_any_name(#[case] language: zirbana_bindings::Language, #[case] sdk: &str, #[case] runtime: &[&str], #[case] program: &[&str]) -> Result<(), Failure> {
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
    let project = TempDir::new_in(env!("CARGO_TARGET_TMPDIR"))?;
    let rendered = Bindings::compile(&schema).map_err(|errors| errors.first().to_string())?.render(language, "zirbana", "1.0.0").into_iter().map(|file| (file.path, file.source));
    let shipped = runtime.iter().map(|file| Ok((file.into(), fs_err::read_to_string(Path::new(ROOT).join(sdk).join(file))?)));
    rendered.map(Ok).chain(shipped).try_for_each(|file: io::Result<(PathBuf, String)>| {
        let (path, text) = file?;
        let path = project.path().join(path);
        fs_err::create_dir_all(path.with_file_name(""))?;
        fs_err::write(path, text)
    })?;
    let output = Command::new(program.first().ok_or("a program has a runtime")?).args(program.iter().skip(1)).env("PYTHONPATH", "python").current_dir(project.path()).output()?;
    let record = zirbana::decoding::read::<Value>(&output.stdout).ok();
    let rules = json!([{ "delete": { "in": "a" } }, { "none": { "in": "b" } }]);
    let wanted = json!({ "2fa": true, "max-size": 5, "read-only": true, "window": { "from": "a", "max-age": 1 }, "rest": {}, "rules": rules });
    assert_eq!(record, Some(wanted), "{}", printed(&output));
    Ok(())
}
