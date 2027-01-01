use core::{iter, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use zirbana_service_manager::supervision::{Attempts, OnChange, Restart, Scope};

use crate::app::api::Api;
use crate::app::process::{AppProcess, Lifecycle, Probe, Process, Trigger, UnknownPort};
use crate::app::source::{Dockerfile, Source};
use crate::container::Container;
use crate::daemon::{Daemon, HostDuty, Notify};
use crate::errors::{Refusal, Site, circular};
use crate::file;
use crate::program::{Destination, Program, ProgramKind, Wait};
use crate::reference::Address;
use crate::rules::Place;
use crate::view::View;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn check(places: &[Place<'_>]) -> Vec<Refusal> {
    let declared = places.iter().flat_map(|place| &place.programs).map(|program| &program.address).collect::<BTreeSet<_>>();
    let checked = places.iter().flat_map(|Place { view, programs, .. }| {
        let running = programs.iter().map(|program| (&program.address, program)).collect::<BTreeMap<_, _>>();
        let waits = programs.iter().flat_map(|program| program.waits(view).into_iter().map(move |Wait { earlier, at }| (program.address.clone(), earlier, at))).collect_vec();
        programs.iter().flat_map(|program| iter::chain(unfit(view, program), unready(view, program, &running, &declared))).chain(circular(&waits, "waits for")).collect_vec()
    });
    checked.collect()
}

fn unfit(view: &View<'_>, Program { address, at, kind, mounts, scope, trigger, .. }: &Program<'_>) -> Vec<Refusal> {
    const PRINTED: &str = "prints JSON, so `document` needs a name that ends in `.json`";
    const SIGNED_IN: &str = "runs as the user who signs in. State `scope` as `system`, or leave this out";
    let (keep, assignments) = (at.key("keep"), kind.assignments(at));
    let task = trigger.is_task().then(|| format!("runs {trigger}, and only a program that runs continuously takes this. Leave it out"));
    let (task, endless) = (task.as_deref(), (!trigger.is_task()).then_some("runs continuously, and only a program that ends has a time limit. State when it runs, or leave the limit out"));
    let unknown = UnknownPort.to_string();
    let unasked = |probe: &Probe, port| probe.check(port).is_err().then_some(unknown.as_str());
    let kept = |Lifecycle { ready, start_timeout, live, reload, drain, .. }: &Lifecycle, port: Option<NonZero<u16>>| {
        [
            (keep.key("ready"), ready.as_ref().and_then(|probe| task.or_else(|| unasked(probe, port)))),
            (keep.key("startTimeout"), task.filter(|_| *start_timeout != Lifecycle::START_TIMEOUT)),
            (keep.key("live"), live.as_ref().and_then(|live| task.or_else(|| unasked(&live.probe, port)))),
            (keep.key("reload"), reload.as_ref().and(task)),
            (keep.key("drain"), drain.and(task.or(port.is_none().then_some("listens on no `port`, so nobody is connected when it leaves")))),
        ]
    };
    let rows: Vec<(Site, Option<&str>)> = match *kind {
        ProgramKind::Process(running @ AppProcess { app, process: Process { entry, port, api, run, timeout, inputs, develop, keep, .. }, .. }) => {
            let served = matches!(app.source, Source::Files(_)).then_some("is a file server, and only an app with a program of its own takes this. Leave it out");
            let image = matches!(app.source, Source::Image(_)).then_some("runs an existing image, which has no program here to start in its place");
            let packed =
                matches!(app.source, Source::Dockerfile(Dockerfile { develop: None, .. })).then_some("keeps its source in the image. State in `develop.sync` of the Dockerfile where edits go");
            let unprinted =
                if let Some(Api::Openapi { document, print: Some(_) }) = api { image.or_else(|| document.extension().is_none_or(|extension| extension != "json").then_some(PRINTED)) } else { None };
            let unseeded = matches!(run, Trigger::Seed(key) if app.connection(key).is_none_or(|connection| connection.request.try_as_postgres_ref().is_none()));
            let read = assignments.iter().filter(|assignment| matches!(assignment.destination, Destination::File(..))).map(|assignment| (assignment.at.clone(), served));
            let own = [
                (at.key("entry"), entry.as_ref().and(served)),
                (at.key("run"), task.and(served)),
                (at.keys(&["run", "seed"]), unseeded.then_some("fills a new database, and its app has no PostgreSQL request under this key")),
                (at.key("inputs"), (!inputs.is_empty() && *run != Trigger::Release).then_some("is no release task, and only such a one runs again when its inputs change")),
                (at.key("timeout"), timeout.and(endless)),
                (at.key("port"), port.and(task)),
                (at.key("api"), api.as_ref().and(task.or(served).or(port.is_none().then_some("needs the `port` that answers what this describes")))),
                (at.keys(&["api", "openapi", "print"]), unprinted),
                (at.key("develop"), develop.as_ref().and(task.or(served).or(image).or(packed))),
            ];
            own.into_iter().chain(kept(keep, running.serving_port())).chain(read).collect()
        }
        ProgramKind::Container(Container { run, port, timeout, lifetime, keep, .. }) => {
            let own = [
                (at.key("run"), task.filter(|_| *run != Trigger::Manual).and(Some("is no process of an app, which alone has releases and schedules. State `continuous` or `manual`"))),
                (at.key("timeout"), timeout.and(endless)),
                (at.key("port"), port.and(task)),
                (at.key("lifetime"), lifetime.and(task)),
            ];
            own.into_iter().chain(kept(keep, *port)).collect()
        }
        ProgramKind::Daemon(Daemon { id, command, binary, user, files, timeout, restart, attempts, notify, watchdog, keep: declared @ Lifecycle { ready, live, reload, .. }, .. }) => {
            let (is_own, is_local) = (*scope == Some(Scope::User), view.environment.is_local());
            let (owned, rooted) = (is_own.then_some(SIGNED_IN), (!is_own).then_some("has no home folder in system scope. State a path from `/`"));
            let is_duty = HostDuty::try_from(id.name()).is_ok_and(|duty| !is_local || duty == HostDuty::Workloads);
            let lasting = (*restart == Some(Restart::Never)).then_some("stays down after a hang. State `restart` as `on-failure` or `always`, or leave this out");
            let unreached =
                (is_own && !is_local).then_some("needs system scope, as its machine probes and restarts services of the system alone. State `watchdog` in place of a probe to stay in user scope");
            let answered = notify.map(|_| "tells systemd itself when it is ready. State either this probe or `notify`");
            let reloaded = (*notify == Some(Notify::Reload)).then_some("gets a signal from systemd and tells it of the end of the reload. State either this or `notify` as `reload`");
            let pathed = binary.as_ref().filter(|_| command.program.bare().is_none());
            let pathed = pathed.map(|_| "uploads its `binary` under the name its command starts with. State a name in place of a path, or omit `binary`");
            let own = [
                (at.key("id"), is_duty.then_some("has the name of a daemon that the engine installs itself. Choose another one")),
                (at.key("command").index(0), pathed),
                (at.key("binary"), binary.as_ref().filter(|file| file.file_name().is_none()).map(|_| "uploads its `binary` from a path that names no file")),
                (at.key("user"), user.as_ref().and(owned)),
                (at.key("timeout"), timeout.and(endless)),
                (at.key("restart"), task.filter(|_| restart.is_some_and(|restart| restart != Restart::Never))),
                (at.key("attempts"), task.filter(|_| *attempts != Attempts::Unlimited)),
                (at.key("notify"), notify.and(task)),
                (at.key("watchdog"), watchdog.and(task.or(lasting))),
                (keep.key("ready"), ready.as_ref().and(answered)),
                (keep.key("live"), live.as_ref().and(lasting.or(unreached))),
                (keep.key("reload"), reload.as_ref().and(reloaded)),
            ];
            let files = files.iter().flat_map(|(path, file)| {
                let at = at.keys(&["files", path.as_ref()]);
                [
                    (at.key("change"), task.filter(|_| file.change != OnChange::Restart)),
                    (at.key("owner"), file.owner.as_ref().and(owned)),
                    (at, rooted.filter(|_| AsRef::<str>::as_ref(path).starts_with('~'))),
                ]
            });
            kept(declared, None).into_iter().chain(own).chain(files).collect()
        }
        ProgramKind::Command(_) | ProgramKind::Build(_) => return Vec::new(),
    };
    let refused = rows.into_iter().filter_map(|(field, reason)| Some((field, reason?))).unique_by(|(field, _)| field.clone());
    let refused = refused.map(|(field, reason)| field.refuse(format!("`{address}` {reason}")));
    refused.chain(file::check(assignments.iter().cloned(), mounts)).collect()
}

fn unready(view: &View<'_>, program: &Program<'_>, running: &BTreeMap<&Address, &Program<'_>>, declared: &BTreeSet<&Address>) -> Vec<Refusal> {
    let refused = program.after(view.document).filter_map(|(stated, earlier)| {
        let reason = match earlier.map(|earlier| (running.get(&earlier), declared.contains(&earlier))) {
            Err(reason) => reason,
            Ok((None, false)) => "is not declared".to_owned(),
            Ok((None, true)) if matches!(program.kind, ProgramKind::Process(..)) => return None,
            Ok((None, true)) => format!("`{}` does not run. Declare it there too, or leave it out of `after`", view.environment.id),
            Ok((Some(other), _)) if other.trigger.is_deferred() => format!("runs {} and is never ready", other.trigger),
            Ok((Some(other), _)) => {
                let (scope, separate) = program.scope.zip(other.scope).filter(|(scope, separate)| scope != separate)?;
                format!("runs in the `{separate}` scope. The service manager of the `{scope}` scope does not wait for that one, so state one `scope` for both")
            }
        };
        Some(program.at.key("after").refuse(format!("`{}` starts after `{stated}`, which {reason}", program.address)))
    });
    refused.collect()
}
