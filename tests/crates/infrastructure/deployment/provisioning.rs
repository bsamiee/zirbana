use core::convert::identity;
use core::future::pending;
use core::pin::pin;
use core::sync::atomic::{AtomicBool, Ordering};
use core::{assert_matches, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use async_trait::async_trait;
use http::StatusCode;
use itertools::Itertools;
use jiff::Timestamp;
use rstest::rstest;
use serde_json::{Map, Value, json};
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zirbana::app::process::{Lifecycle, Trigger};
use zirbana::literal;
use zirbana::project::Document;
use zirbana::reference::{Address, Origin, Segment};
use zirbana_accounts::{Identity, ObjectReference};
use zirbana_accounts_tests::{Bytes, Cloud, Internet, Loss, Outcome, Reply, Shelf, connected};
use zirbana_compute::{disks, machines};
use zirbana_declarations::incus::{self, Endpoint, Launch};
use zirbana_declarations::{Disk, DiskFilesystem, Environment, Machine, ProcessRun, VolumeAccess};
use zirbana_declarations::{app, backend, container, disk, disk_snapshot, environment, nfs, node, place, postgres, shared_filesystem, subnet, volume, vpc};
use zirbana_deployment::definition::target::Apps;
use zirbana_deployment::host::Run;
use zirbana_deployment::inspection::{Recovery, Requests, Settlement};
use zirbana_deployment::plan::inventory::holdings::{Held, Holdings};
use zirbana_deployment::plan::report::Plan;
use zirbana_deployment::releases::Applied;
use zirbana_deployment::state::work::lifecycle::MachineStage;
use zirbana_deployment::state::work::machines::MachineOrder;
use zirbana_deployment::state::work::storage::{self, AttachedServer, Attachment, DiskDetails, Filesystem, MountedDisk};
use zirbana_deployment::state::work::workloads::{Attempt, Exit, Process, Program, Purpose, TaskRun};
use zirbana_deployment::state::work::{Infrastructure, Receipt, Work};
use zirbana_deployment::{Context, DeploymentError};
use zirbana_faults::{Failpoint, Fault, Pause};
use zirbana_placement::{candidates::Assignment, resources};
use zirbana_project_tests::document;
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::record::{Record, Request};
use zirbana_state::Scope;
use zirbana_volumes::mounts::{self, Format, Mount, Source};

use crate::environments::{Checkout, OWNER, bought, lost, object, unserved};
use crate::server;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const CREATED: Timestamp = Timestamp::constant(1_795_592_607, 0);

const REMADE: Timestamp = Timestamp::constant(1_795_593_018, 0);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
struct SilentOnce {
    incus: Arc<Shelf>,
    is_silent: AtomicBool,
}

#[async_trait]
impl Cloud for SilentOnce {
    async fn answer(&self, request: zirbana_accounts_tests::Request<Bytes>) -> Reply {
        let is_unheard = self.incus.writes(&request) && self.is_silent.swap(false, Ordering::Relaxed);
        if is_unheard { pending().await } else { self.incus.answer(request).await }
    }

    async fn reset(&self) -> Outcome { self.incus.reset().await }

    fn is_near(&self) -> bool { false }
}

pub(crate) struct Studio<'cloud> {
    pub incus: Arc<Shelf>,
    pub internet: &'cloud Internet,
    pub checkout: Checkout,
}

pub(crate) fn studio(run: impl AsyncFnOnce(&Studio<'_>) -> Outcome) -> Outcome { supplied(identity, run) }

fn supplied<Supplier: Cloud + 'static>(supplier: impl FnOnce(Arc<Shelf>) -> Supplier, run: impl AsyncFnOnce(&Studio<'_>) -> Outcome) -> Outcome {
    let incus = Arc::new(Shelf::incus(|_| ()));
    connected(supplier(Arc::clone(&incus)), |internet, runtime| {
        let studio = Studio { incus, internet, checkout: Checkout::of(Document::new(literal!(Name, "tools")))? };
        temp_env::with_var("SSH_AUTH_SOCK", None::<&str>, || runtime.block_on(Box::pin(run(&studio))))
    })
}

impl Studio<'_> {
    // --- [DEFINITIONS]

    pub(crate) fn capacity(&self) -> incus::Machine { incus::machine(Endpoint::unix(self.internet.socket.display().to_string()), "default").pool("default") }

    pub(crate) fn server(&self, name: &str) -> Machine { server(name, self.capacity().launch(Launch::new("debian"))) }

    fn sized(&self, cpus: i64) -> Environment { environment("production").machines(server("web", self.capacity().cpus(cpus).launch(Launch::new("debian")))) }

    pub(crate) fn declaring(&self, environment: &Environment) -> Outcome<Checkout> { Ok(self.checkout.beside(document(&backend("tools").environments(environment))?)?) }

    // --- [RUNS]

    pub(crate) async fn apply(&self, environment: &Environment) -> Outcome<Applied> { Ok(self.declaring(environment)?.apply().await?) }

    pub(crate) async fn losing(&self, point: &Arc<Failpoint>, loss: Loss, environment: &Environment) -> Outcome<Applied> { self.internet.losing_writes(point, loss, self.apply(environment)).await }

    async fn cut(&self, order: usize, environment: &Environment) -> Outcome<Applied> { self.losing(&Fault::Unreachable.at(order), Loss::Closed, environment).await }

    async fn settle(&self, environment: &Environment, requests: Requests) -> Outcome<Result<Recovery, DeploymentError>> {
        Ok(self.declaring(environment)?.operate("state repair", async |operator| operator.settle(requests).await).await)
    }

    // --- [RECORDS]

    async fn order(&self) -> Outcome<Request<Infrastructure>> {
        let Record { current, latest, .. } = self.checkout.state().await?.record(&"disk:data".parse()?).cloned().ok_or("the disk has no record")?;
        Ok(latest.or(current).ok_or("the disk has no request")?)
    }

    async fn verdict(&self) -> Outcome<Option<bool>> { Ok(self.order().await?.outcome.map(|outcome| outcome.result.is_ok())) }

    pub(crate) async fn recorded(&self, environment: &Environment) -> Outcome {
        for declared in self.declaring(environment)?.document.environments.iter().flat_map(|named| &named.machines) {
            let server = bought(object::<machines::Machine>(None, declared.id.name().as_ref()), ());
            self.checkout.place(&declared.id.to_string(), Request::completed(MachineOrder::from(declared), server)).await?;
        }
        Ok(())
    }

    async fn left_on(&self, former: &str, environment: &Environment) -> Outcome<Identity> {
        let identity = Identity { id: "default/ledger".to_owned(), immutable: format!("default/ledger@{CREATED}") };
        let declared = self.declaring(environment)?.document.environments.pop().ok_or("no environment is declared")?;
        let (machine, disk) = declared.machines.first().zip(declared.disks.first()).ok_or("no disk is declared")?;
        let scope = json!(machine.capacity.provider_scope().ok_or("the machine has no supplier")?.without_placement());
        let ordered = storage::Disk { scope, size: disk.size, kind: None, snapshot: None, filesystem: disk.filesystem, placement: None, origin: Origin::Create };
        let details = DiskDetails { bytes: Some(20 << 30), kind: None, initialization: None };
        let made = bought(ObjectReference::new::<disks::Disk>(identity.clone(), Some(OWNER)), details);
        self.checkout.place("disk:data", Request::completed(ordered, made)).await?;
        self.checkout.place("disk:data/attachment", attached(former)).await?;
        Ok(identity)
    }

    // --- [SUPPLIER]

    pub(crate) fn stand(&self, name: &str, status_code: u16, disk: Option<&str>) {
        let devices = disk.into_iter().map(|volume| (volume.to_owned(), json!({ "type": "disk", "pool": "default", "source": volume }))).collect::<Value>();
        let config = json!({ "volatile.uuid": name, "user.owning-request": OWNER, "limits.cpu": "1" });
        let server = json!({ "name": name, "status_code": status_code, "config": config, "devices": devices });
        self.incus.change(|objects| objects.stock("instances", &format!("instances/{name}"), &server));
    }

    pub(crate) fn store(&self, name: &str, owner: Option<Uuid>) {
        let mark = owner.map(|owner| ("user.owning-request".to_owned(), json!(owner)));
        let config = mark.into_iter().chain([("size".to_owned(), json!("20GiB"))]).collect::<Value>();
        self.incus.change(|objects| objects.stock("custom", &volume_path(name), &json!({ "name": name, "created_at": CREATED, "config": config })));
    }

    pub(crate) fn edit(&self, path: &str, stated: &Value) { self.incus.change(|objects| objects.edit(path, stated).map(drop)); }

    fn servers(&self) -> Value {
        let shown = |(path, held): (&String, &Value)| (path.replace("instances/", ""), json!([held["status_code"], held["devices"].as_object().into_iter().flat_map(Map::keys).collect_vec()]));
        self.incus.change(|objects| objects.rows("instances").map(shown).collect())
    }

    fn holders(&self) -> Vec<String> {
        self.incus.change(|objects| objects.rows("instances").filter(|(_, held)| held["devices"].get("ledger").is_some()).map(|(path, _)| path.replace("instances/", "")).collect())
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

pub(crate) fn volume_path(name: &str) -> String { format!("storage-pools/default/volumes/custom/{name}") }

fn attached(name: &str) -> Request<Infrastructure> {
    let machine = literal!(Id<Machine>, name);
    let place = AttachedServer { machine: machine.clone(), object: object::<machines::Machine>(None, name), interface: None };
    Request::completed(Attachment { on: machine, interface: None }, place)
}

fn data(on: &Machine) -> Disk { disk("data", on).size("20GiB") }

fn earlier(plan: &Plan) -> Outcome<BTreeMap<Address, BTreeSet<Address>>> {
    let changes = plan.changes.as_ref().ok_or("the plan names no changes")?;
    let earlier = changes.iter().fold(BTreeMap::<Address, BTreeSet<Address>>::new(), |mut earlier, change| {
        let direct = || change.dependencies.keys().chain(&change.after);
        let all = direct().filter_map(|need| earlier.get(need)).flatten().chain(direct()).cloned().collect();
        earlier.insert(change.address.clone(), all);
        earlier
    });
    Ok(earlier)
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [ORDERS]

#[rstest]
#[case::that_its_supplier_can_still_show(|_: &Studio<'_>, _: &str, _: Uuid| (), [None; 2], 1)]
#[case::whose_disk_came_late(|studio: &Studio<'_>, name: &str, order: Uuid| studio.store(name, Some(order)), [Some(true); 2], 0)]
#[case::whose_disk_nobody_can_look_for(|studio: &Studio<'_>, name: &str, _: Uuid| studio.incus.change(|objects| objects.hide(&volume_path(name), StatusCode::FORBIDDEN)), [None; 2], 1)]
#[case::whose_name_somebody_else_took(|studio: &Studio<'_>, name: &str, _: Uuid| studio.store(name, Some(OWNER)), [None, Some(false)], 1)]
fn a_lost_order_is_settled_by_what_its_supplier_shows_and_never_sent_beside_its_disk(#[case] later: fn(&Studio<'_>, &str, Uuid), #[case] want: [Option<bool>; 2], #[case] orders: usize) -> Outcome {
    studio(async |studio| {
        let web = studio.server("web");
        let declared = environment("production").machines(&web).disks(data(&web).detached(true));
        studio.cut(0, &declared).await?;
        let lost = studio.order().await?.id;
        let volume = format!("volume-{}", lost.simple());
        later(studio, &volume, lost);
        studio.settle(&declared, Requests::All).await??;
        let repaired = studio.verdict().await?;
        drop(studio.settle(&declared, Requests::One { request: lost, object: None }).await?);
        assert_eq!(([repaired, studio.verdict().await?], studio.order().await?.id), (want, lost), "after a repair, and after an operator gave the order up");
        assert_eq!(studio.internet.written(), 0, "neither of them orders anything");
        studio.incus.change(|objects| objects.show(&volume_path(&volume)));
        studio.apply(&declared).await?;
        assert_eq!(studio.internet.written(), orders, "disks that the next apply orders");
        Ok(())
    })
}

#[test]
fn an_operator_settles_a_lost_order_with_the_disk_it_names_once_the_supplier_shows_it() -> Outcome {
    studio(async |studio| {
        let web = studio.server("web");
        let declared = environment("production").machines(&web).disks(data(&web).detached(true));
        let naming = async |request: Uuid, object: &str| studio.settle(&declared, Requests::One { request, object: Some(format!("default/{object}")) }).await;
        studio.cut(0, &declared).await?;
        let lost = studio.order().await?;
        let volume = format!("volume-{}", lost.id.simple());
        assert_matches!(naming(Uuid::from_u128(1), &volume).await?, Err(DeploymentError::Unsupported { .. }));
        let elsewhere = naming(lost.id, "elsewhere").await??;
        assert_eq!((elsewhere.is_partial(), studio.order().await?), (true, lost.clone()), "{elsewhere}");
        studio.store(&volume, Some(lost.id));
        let named = naming(lost.id, &volume).await??;
        let settled = Settlement::Settled { object: Some(format!("default/{volume}")) };
        assert_eq!((named.resources, studio.verdict().await?), (BTreeMap::from([("disk:data".parse()?, settled)]), Some(true)));
        Ok(())
    })
}

#[test]
fn a_snapshot_is_taken_of_the_ordered_disk_alone() -> Outcome {
    studio(async |studio| {
        let web = studio.server("web");
        let data = data(&web).detached(true);
        let declared = environment("production").machines(&web).disks(&data).snapshots(disk_snapshot("first", &data));
        studio.cut(0, &declared).await?;
        let order = studio.order().await?.id;
        let volume = format!("volume-{}", order.simple());
        studio.store(&volume, Some(order));
        studio.settle(&declared, Requests::All).await??;
        let taken = async |created: Timestamp| {
            studio.edit(&volume_path(&volume), &json!({ "created_at": created }));
            studio.apply(&declared).await?;
            Outcome::<_>::Ok(studio.internet.written())
        };
        assert_eq!([taken(REMADE).await?, taken(CREATED).await?], [0, 1], "of another disk with its name, and of the ordered one");
        Ok(())
    })
}

#[test]
fn a_repair_settles_a_lost_resize_by_what_was_sent_and_not_by_a_later_declaration() -> Outcome {
    studio(async |studio| {
        studio.store("ledger", Some(OWNER));
        let web = studio.server("web");
        let sized = |size: &str| environment("production").machines(&web).disks(disk("data", &web).size(size).detached(true));
        studio.left_on("old", &sized("20GiB")).await?;
        studio.cut(0, &sized("37GiB")).await?;
        let resize = studio.order().await?.id;
        studio.apply(&sized("53GiB")).await?;
        assert_eq!((studio.order().await?.id, studio.internet.written()), (resize, 0), "another size waits for the open request");
        studio.edit(&volume_path("ledger"), &json!({ "config": { "size": "37GiB" } }));
        studio.settle(&sized("53GiB"), Requests::All).await??;
        assert_eq!((studio.order().await?.id, studio.verdict().await?, studio.internet.written()), (resize, Some(true), 0));
        Ok(())
    })
}

#[test]
fn a_seed_whose_machine_left_ends_on_the_word_of_an_operator_and_is_due_again() -> Outcome {
    studio(async |studio| {
        let (address, database) = ("app:shop/process:fill".parse::<Address>()?, "app:shop/database:db".parse::<Address>()?);
        let run = resources::Run { process: "app:shop/process:fill".parse()?, trigger: Trigger::Seed("db".parse()?), on: Assignment::default(), keep: Lifecycle::default(), .. };
        let fill = Process { run, program: Program::default(), .. };
        let (purpose, target) = (Purpose::Seed(database.clone()), Some(literal!(Id<Machine>, "old").into()));
        let run = TaskRun { purpose, target, id: "fill".to_owned(), at: Timestamp::UNIX_EPOCH, timeout: None, exit: Some(Exit { status: 1, cause: None }) };
        let sent = Request::open(fill, Attempt::Started(run));
        let shop = app("shop", node("shop")).resources("db", postgres()).processes("fill", zirbana_declarations::Process::new().run(ProcessRun::seed("db")));
        let checkout = studio.checkout.beside(document(&backend("tools").apps(shop).environments(environment("production")))?)?;
        checkout.update(|state| state.place(&address, sent.clone())).await?;
        let settle = async |object: Option<&str>| {
            let requests = Requests::One { request: sent.id, object: object.map(str::to_owned) };
            checkout.operate("state settle", async |operator| operator.settle(requests).await).await
        };
        assert_matches!(settle(Some("archives/shop_db")).await, Err(DeploymentError::Resource { .. }), "nobody can name an object for it");
        let closed = settle(None).await?;
        assert_matches!(closed.resources.get(&address), Some(Settlement::Closed { .. }), "{closed}");
        let left = checkout.state().await?.record(&address).and_then(Record::open).and_then(|open| open.receipt.clone());
        assert_eq!(left, Some(Receipt::from(Attempt::Due(database))), "what the next `apply` finds of it");
        Ok(())
    })
}

#[rstest]
#[case::while_it_applies(|_: &CancellationToken| ())]
#[case::while_a_cancelled_run_finishes(CancellationToken::cancel)]
fn an_apply_that_lost_its_claim_waits_for_no_answer(#[case] meanwhile: fn(&CancellationToken)) -> Outcome {
    let silent = |incus| SilentOnce { incus, is_silent: AtomicBool::new(true) };
    supplied(silent, async |studio| {
        let web = studio.server("web");
        let disks = ["data", "index"].map(|name| disk(name, &web).size("20GiB").detached(true));
        let checkout = studio.declaring(&environment("production").machines(&web).disks(disks))?;
        let (run, apps, second) = (Run::new("apply", checkout.host.started), Apps::new(), Pause::before(1));
        let operator = Context::new(&run, &checkout.host, &checkout.document).operator(&checkout.environment)?;
        let point = Arc::clone(&second.point);
        let mut applying = pin!(studio.internet.losing_writes(&point, Loss::Closed, Box::pin(operator.apply(&apps))));
        let paused = second.during(&mut applying).await?;
        meanwhile(run.cancellation());
        checkout.partition([checkout.document.backend.as_ref(), checkout.environment.as_ref()]).take_over(&Scope::everything()).await?;
        paused.resume();
        let ended = timeout(Duration::from_secs(5), applying).await;
        assert_eq!((ended.is_ok(), studio.internet.written()), (true, 2), "the run ends while its supplier still owes an answer");
        Ok(())
    })
}

// --- [OWNERSHIP]

#[test]
fn an_adopted_disk_stays_adopted_until_the_definition_only_reads_it() -> Outcome {
    studio(async |studio| {
        studio.store("ledger", None);
        let web = studio.server("web");
        let declared = |disk: Disk| environment("production").machines(&web).disks(disk.detached(true));
        let mark = || studio.incus.change(|objects| objects.get(&volume_path("ledger"))?.pointer("/config/user.owning-request")?.as_str()?.parse::<Uuid>().ok());
        let owner = async || Outcome::<_>::Ok(studio.checkout.state().await?.object(&"disk:data".parse()?).and_then(|object| object.owner));

        studio.apply(&declared(disk("data", &web).adopt("default/ledger"))).await?;
        let adoption = Some(studio.order().await?.id);
        assert_eq!((owner().await?, mark()), (adoption, adoption));
        studio.apply(&declared(data(&web))).await?;
        assert_eq!((owner().await?, mark()), (adoption, adoption), "without `adopt`");
        let refused = studio.apply(&declared(disk("data", &web).existing("default/other"))).await?;
        assert_eq!((owner().await?, mark()), (adoption, adoption), "the environment manages the first disk still: {}", refused.plan);
        studio.apply(&declared(disk("data", &web).existing("default/ledger"))).await?;
        assert_eq!((owner().await?, mark()), (None, Some(Uuid::nil())), "`existing` takes the mark off");
        studio.apply(&environment("production").machines(&web)).await?;
        assert!(studio.incus.change(|objects| objects.get(&volume_path("ledger")).is_some()), "nothing removes a disk that was only read");
        Ok(())
    })
}

// --- [ATTACHMENTS]

#[rstest]
#[case::for_new_disks(&[("audit", None, Some("web")), ("data", None, Some("web")), ("logs", None, Some("web")), ("queue", None, Some("worker"))])]
#[case::for_a_disk_that_moves_between_others(&[("audit", None, Some("web")), ("data", Some("web"), Some("worker")), ("logs", Some("worker"), Some("worker"))])]
#[case::for_machines_that_exchange_their_disks(&[("data", Some("web"), Some("worker")), ("queue", Some("worker"), Some("web"))])]
#[case::for_a_disk_that_only_leaves(&[("data", Some("web"), None)])]
fn one_change_at_a_time_acts_on_a_machine(#[case] moves: &[(&str, Option<&str>, Option<&str>)]) -> Outcome {
    studio(async |studio| {
        let disks = moves.iter().map(|(name, _, to)| disk(*name, studio.server(to.unwrap_or("web"))).size("1GiB").detached(to.is_none()));
        let declared = environment("production").machines(["web", "worker"].map(|name| studio.server(name))).disks(disks);
        for (name, from) in moves.iter().filter_map(|(name, from, _)| Some((name, (*from)?))) {
            studio.checkout.place(&format!("disk:{name}/attachment"), attached(from)).await?;
        }
        let plan = studio.declaring(&declared)?.inspect().await?;
        let earlier = earlier(&plan)?;
        for machine in ["web", "worker"] {
            let arriving = moves.iter().filter(|(_, _, to)| *to == Some(machine)).map(|(name, ..)| format!("disk:{name}/attachment"));
            let leaving = moves.iter().filter(|(_, from, to)| *from == Some(machine) && to != from).map(|(name, ..)| format!("disk:{name}/attachment/release"));
            let acting = arriving.chain(leaving).chain([format!("machine:{machine}")]).map(|address| address.parse()).collect::<Result<Vec<Address>, _>>()?;
            let is_ordered = |one: &Address, other: &Address| [(one, other), (other, one)].into_iter().any(|(first, then)| earlier.get(then).is_some_and(|needs| needs.contains(first)));
            let unordered = acting.iter().array_combinations().filter(|[one, other]| !is_ordered(one, other)).collect_vec();
            assert_eq!(unordered, Vec::<[&Address; 2]>::new(), "changes that can act on {machine} at once: {plan}");
        }
        Ok(())
    })
}

#[test]
fn a_program_starts_after_the_disk_of_another_machine_serves_its_files() -> Outcome {
    studio(async |studio| {
        let machines = ["files", "web"].map(|name| studio.server(name));
        let [files, web] = &machines;
        let media = disk("media", files).size("20GiB").filesystem(DiskFilesystem::Xfs);
        let served = shared_filesystem("media", nfs(&media));
        let shared = volume("files").storage(&served).access(VolumeAccess::shared());
        let reader = container("reader", unserved("reader")).mounts("/files", &shared);
        let office = vpc("office", "10.20.0.0/16").subnets(subnet("10.20.1.0/24").machines(&machines));
        let stored = environment("production").machines(&machines).networks(office).disks(media).shared_filesystems(served).volumes(shared);
        let plan = studio.declaring(&stored.place(place(&reader).on(web)).containers(reader))?.inspect().await?;
        let before = earlier(&plan)?.remove(&"container:reader".parse()?).ok_or_else(|| plan.to_string())?;
        let needed = ["disk:media/filesystem", "shared-filesystem:media", "shared-filesystem:media/machine:web", "volume:files/machine:web"].map(str::parse::<Address>);
        assert_eq!(&needed.into_iter().collect::<Result<BTreeSet<_>, _>>()? - &before, BTreeSet::new(), "{plan}");
        Ok(())
    })
}

#[rstest]
#[case::nobody_holds(None, None, "web")]
#[case::a_server_nobody_declares_holds(Some(("old", 103)), None, "old")]
#[case::a_server_nobody_expected_holds(Some(("other", 103)), None, "other")]
#[case::a_lost_machine_can_still_write_to(Some(("old", 103)), Some(MachineStage::Fencing), "old")]
#[case::a_lost_machine_holds_that_is_off(Some(("old", 102)), Some(MachineStage::Fencing), "web")]
#[case::a_lost_machine_held_that_is_gone(None, Some(MachineStage::Fencing), "web")]
fn a_disk_moves_once_nobody_else_can_write_to_it(#[case] holder: Option<(&str, u16)>, #[case] loss: Option<MachineStage>, #[case] want: &str) -> Outcome {
    studio(async |studio| {
        studio.store("ledger", Some(OWNER));
        studio.stand("web", 103, None);
        holder.into_iter().for_each(|(name, status)| studio.stand(name, status, Some("ledger")));
        let web = studio.server("web");
        let declared = environment("production").machines(loss.iter().map(|_| studio.server("old")).chain([web.clone()])).disks(data(&web));
        studio.recorded(&declared).await?;
        studio.left_on("old", &declared).await?;
        if let Some(stage) = loss {
            studio.checkout.place("operation/machine:old", lost(stage)).await?;
        }
        let applied = studio.apply(&declared).await?;
        assert_eq!(studio.holders(), [want], "{}", applied.plan);
        Ok(())
    })
}

#[rstest]
#[case::while_its_server_stays_off(102)]
#[case::and_somebody_started_its_server(103)]
fn a_server_runs_again_only_once_its_disk_has_left_after_a_cut_detach(#[case] meanwhile: u16) -> Outcome {
    studio(async |studio| {
        studio.store("ledger", Some(OWNER));
        studio.stand("old", 110, Some("ledger"));
        let old = studio.server("old");
        let declared = environment("production").machines(&old).disks(data(&old).filesystem(DiskFilesystem::Ext4).detached(true));
        studio.recorded(&declared).await?;
        let disk = studio.left_on("old", &declared).await?;
        let mount = Mount { path: "/var/lib/zirbana/disks/ledger".into(), source: Source::Device(mounts::DiskFilesystem { uuid: OWNER, format: Format::Ext4 }) };
        let mounted = MountedDisk { disk, machine: object::<machines::Machine>(None, "old").identity, mount, device_bytes: 20 << 30, capacity_bytes: 20 << 30 };
        let filesystem = Filesystem { on: literal!(Id<Machine>, "old"), format: Format::Ext4, size: Some("20GiB".parse()?) };
        studio.checkout.place("disk:data/filesystem", Request::completed(filesystem, mounted)).await?;

        studio.cut(1, &declared).await?;
        assert_eq!(studio.servers(), json!({ "old": [102, ["ledger"]] }), "the server is off before its disk leaves");
        studio.edit("instances/old", &json!({ "status_code": meanwhile }));
        studio.apply(&declared).await?;
        assert_eq!(studio.servers(), json!({ "old": [103, []] }));
        Ok(())
    })
}

#[rstest]
#[case::back_to_its_first_server("old")]
#[case::on_to_a_third_server("next")]
fn a_disk_declared_elsewhere_after_a_cut_detach_ends_there_with_no_request_open(#[case] chosen: &str) -> Outcome {
    studio(async |studio| {
        studio.store("ledger", Some(OWNER));
        [("next", 103, None), ("old", 102, Some("ledger")), ("web", 103, None)].into_iter().for_each(|(name, status, disk)| studio.stand(name, status, disk));
        let on = |name: &str| environment("production").machines(["next", "old", "web"].map(|name| studio.server(name))).disks(data(&studio.server(name)));
        studio.recorded(&on("web")).await?;
        studio.left_on("old", &on("web")).await?;
        studio.cut(0, &on("web")).await?;
        studio.apply(&on(chosen)).await?;
        let release = "disk:data/attachment".parse::<Address>()?.child(Segment::Release);
        let state = studio.checkout.state().await?;
        assert_eq!((studio.holders(), state.record(&release).and_then(Record::open)), (vec![chosen.to_owned()], None));
        Ok(())
    })
}

// --- [SIZES]

#[rstest]
#[case::that_was_cut_before_the_new_size_arrived(Fault::Unreachable.at(1), Loss::Closed, ("1", 102))]
#[case::that_was_cut_after_the_new_size_arrived(Fault::Unreachable.at(2), Loss::Closed, ("2", 102))]
#[case::that_its_supplier_refused(Fault::LostRequest.at(1), Loss::Denied, ("1", 103))]
fn a_server_runs_after_a_resize(#[case] point: Arc<Failpoint>, #[case] loss: Loss, #[case] (cpus, status): (&str, u16)) -> Outcome {
    studio(async |studio| {
        studio.stand("web", 103, None);
        let web = || studio.incus.change(|objects| objects.get("instances/web").map(|held| [held["config"]["limits.cpu"].clone(), held["status_code"].clone()]));
        studio.recorded(&studio.sized(1)).await?;
        studio.losing(&point, loss, &studio.sized(2)).await?;
        assert_eq!(web(), Some([json!(cpus), json!(status)]), "{point}");
        studio.apply(&studio.sized(2)).await?;
        assert_eq!(web(), Some([json!("2"), json!(103)]), "after the next apply");
        Ok(())
    })
}

// --- [STORAGE_POOLS]

#[test]
fn a_server_takes_another_storage_pool_for_the_next_disks_of_its_machine() -> Outcome {
    studio(async |studio| {
        studio.stand("web", 103, None);
        let storing = |pool: &str| environment("production").machines(server("web", studio.capacity().pool(pool).launch(Launch::new("debian"))));
        studio.recorded(&storing("default")).await?;
        let applied = studio.apply(&storing("fast")).await?;
        let (state, declared) = (studio.checkout.state().await?, studio.declaring(&storing("fast"))?.ordered()?);
        let ordered = state.record(&"machine:web".parse()?).and_then(|record| record.current.as_ref()).map(|request| &request.work);
        assert_matches!(ordered, Some(Work::Machine(order)) if order.capacity == declared.capacity, "{applied}");
        Ok(())
    })
}

#[test]
fn a_plan_reads_an_account_once_for_the_volumes_of_each_storage_pool() -> Outcome {
    studio(async |studio| {
        let machines = [("web", "default"), ("worker", "fast")];
        studio.incus.change(|objects| {
            objects.publish("storage-pools", &json!({}));
            for (_, pool) in machines {
                objects.stock("storage-pools", &format!("storage-pools/{pool}"), &json!({ "name": pool }));
                objects.stock("custom", &format!("storage-pools/{pool}/volumes/custom/ledger"), &json!({ "name": "ledger", "created_at": CREATED, "config": { "size": "20GiB" } }));
            }
        });
        machines.into_iter().for_each(|(name, _)| studio.stand(name, 103, None));
        let machines = machines.map(|(name, pool)| server(name, studio.capacity().pool(pool)).existing(name));
        let plan = studio.declaring(&environment("production").machines(machines))?.inspect().await?;
        let [Holdings { held: Held::Compute(stock), .. }] = plan.inventory.holdings.as_slice() else { return Err(plan.to_string().into()) };
        let volumes = stock.disks.iter().flat_map(|disks| &disks.resources).map(|disk| disk.found.identity.id.as_str()).sorted().collect_vec();
        assert_eq!(volumes, ["default/ledger", "fast/ledger"], "{plan}");
        Ok(())
    })
}

// --- [DRIFT]

#[rstest]
#[case::as_it_was_ordered("1", 103, Action::Keep, &[])]
#[case::that_somebody_stopped("1", 102, Action::Update, &["running"])]
#[case::that_somebody_resized("2", 103, Action::Update, &["cpus"])]
fn the_changes_and_the_drift_of_a_plan_agree_on_a_server(#[case] cpus: &str, #[case] status: u16, #[case] action: Action, #[case] want: &[&str]) -> Outcome {
    studio(async |studio| {
        studio.stand("web", status, None);
        studio.edit("instances/web", &json!({ "config": { "limits.cpu": cpus } }));
        let declared = studio.sized(1);
        studio.recorded(&declared).await?;
        let (plan, web) = (studio.declaring(&declared)?.inspect().await?, "machine:web".parse::<Address>()?);
        let planned = plan.changes.as_ref().and_then(|changes| changes.find(&web)).map(|change| change.action);
        let fields = plan.drift.iter().flat_map(|report| &report.differences).filter(|difference| difference.address == web).flat_map(|difference| &difference.fields);
        assert_eq!((planned, &*fields.filter(|field| field.is_drifted()).map(|field| field.name.as_str()).collect_vec()), (Some(action), want), "{plan}");
        Ok(())
    })
}

#[test]
fn a_borrowed_server_of_another_size_is_refused_once_beside_what_it_has() -> Outcome {
    studio(async |studio| {
        studio.stand("web", 103, None);
        studio.edit("instances/web", &json!({ "config": { "limits.cpu": "2" } }));
        let borrowed = server("web", studio.capacity().cpus(1)).existing("web");
        let report = studio.declaring(&environment("production").machines(borrowed))?.drift().await?;
        let web = "machine:web".parse::<Address>()?;
        let fields = report.differences.iter().filter(|difference| difference.address == web).flat_map(|difference| &difference.fields).map(|field| field.name.as_str());
        let refusals = report.unread.iter().filter(|unread| unread.address.as_ref() == Some(&web));
        assert_eq!((fields.collect_vec(), refusals.count()), (vec!["cpus"], 1), "{report}");
        Ok(())
    })
}
