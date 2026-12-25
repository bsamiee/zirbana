#![allow(warnings)]
use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;
use zirbana_placement::placement::placed;
use zirbana_placement::scheduling::*;
use zirbana_placement::selection::Change;
use zirbana_placement::services::NativeNames;

fn main() { std::env::args().skip(1).for_each(|sizes| measure(&sizes.split(',').map(|a| a.parse::<usize>().unwrap()).collect::<Vec<_>>())) }

fn measure(sizes: &[usize]) {
    let [apps, machines, tight, limit] = sizes[..] else { panic!("apps machines tight limit") };
    let app = |i: usize| format!(r#"{{"id":"app:a{i}","source":{{"node":{{"path":"./a{i}"}}}},"resources":{{"db":{{"postgres":{{}}}},"cache":{{"cache":{{}}}}}},"processes":{{"web":{{"port":{port},"memory":"{m}MiB","cpus":1}},"work":{{"memory":"{n}MiB"}},"move":{{"run":"release"}}}}}}"#, m = 256 + 64 * (i % 5), n = 128 + 32 * (i % 7), port = if tight == 1 { 3000 } else { 3000 + i });
    let machine = |i: usize| format!(r#"{{"id":"machine:m{i}","capacity":{{"ssh":{{"host":"10.0.0.{}"}}}}}}"#, i + 1);
    let place = |i: usize| format!(r#"{{"workload":"app:a{i}/process:web","replicas":{}}}"#, 1 + i % 3);
    let join = |v: Vec<String>| v.join(",");
    let all = join((0..machines).map(|i| format!(r#""machine:m{i}""#)).collect());
    let text = format!(r#"{{"schema":"{}","backend":"big","hosted":[{{"cloudflare.objectStorage":{{}}}}],"apps":[{}],"environments":[{{"id":"environment:production","machines":[{}],"place":[{}],"networks":[{{"id":"network:n","blocks":["10.0.0.0/16"],"subnets":[{{"cidr":"10.0.0.0/24","machines":[{all}]}}]}}]}}]}}"#,
        zirbana::project::Version::VERSION, join((0..apps).map(app).collect()), join((0..machines).map(machine).collect()), join((0..apps).map(place).collect()));
    let project = zirbana::project::Project::from_json(text.as_bytes()).unwrap_or_else(|e| panic!("{e}"));
    let document = project.document();
    let environment = &document.environments[0];
    let gib = 1024_u64.pow(3);
    let limits = |i: usize| Limits { available: true, cpus: Some(if tight > 1 { tight as u32 } else { 64 }), memory_bytes: Some((16 + 8 * (i as u64 % 3)) * gib), gpus: Some(0), disk_bytes: Some(400 * gib),
        failure_domain: Some(FailureDomain { provider: "p".into(), location: format!("z{}", i % 3) }), cost: Some(Price { currency: "USD".into(), per_second: rust_decimal::Decimal::new(1 + i as i64 % 4, 6) }), ..Limits::default() };
    let names = environment.machines.iter().map(|m| m.id.name().clone()).collect::<Vec<_>>();
    let evidence = Evidence { machines: names.iter().enumerate().map(|(i, n)| (n.clone(), limits(i))).collect::<BTreeMap<_, _>>(),
        addresses: names.iter().enumerate().map(|(i, n)| (n.clone(), BTreeSet::from([std::net::IpAddr::from([10, 0, 0, i as u8 + 1])]))).collect(), ..Evidence::default() };
    let start = Instant::now();
    let candidates = placed(document, environment, &NativeNames::default()).unwrap_or_else(|e| panic!("{e:?}"));
    let resolved = start.elapsed();
    let schedule = candidates.schedule(document, environment, Change::default(), evidence);
    let prepared = start.elapsed();
    let mut options = microlp::SolveOptions::default();
    options.time_limit = Some(std::time::Duration::from_secs(limit as u64));
    let solved = schedule.solve(options);
    let total = start.elapsed();
    println!("apps {apps} machines {machines} tight {tight}: placed {resolved:?}, schedule {:?}, solve {:?}, {}", prepared - resolved, total - prepared,
        match &solved { Ok(p) => format!("ok, {} refused, stopped {:?}, machines {}", p.refused.len(), p.termination, p.allocations().map(|a| a.machine.clone()).collect::<BTreeSet<_>>().len()), Err(e) => format!("refused: {}", e.to_string().lines().take(4).collect::<Vec<_>>().join(" | ").chars().take(300).collect::<String>()) });
}
