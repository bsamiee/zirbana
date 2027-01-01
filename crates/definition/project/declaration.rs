use core::{fmt, iter};
use std::collections::BTreeMap;

use heck::AsLowerCamelCase;
use itertools::{Either, Itertools};

use crate::app::App;
use crate::cluster::Cluster;
use crate::container::Container;
use crate::daemon::Daemon;
use crate::environment::Environment;
use crate::errors::{Refusal, Site, grouped};
use crate::filesystem::SharedFilesystem;
use crate::hosting::Instance;
use crate::machine::assets::{Disk, DiskSnapshot, Image, ReservedAddress};
use crate::machine::{Machine, MachinePool};
use crate::names::Name;
use crate::network::Vpc;
use crate::reference::{Address, Id, Kind, LOCAL, Origin, Renames, ResourceOptions, Segment};
use crate::view::View;
use crate::volume::Volume;

// --- [VALUES] --------------------------------------------------------------------------

const UNSTATED: &ResourceOptions = &ResourceOptions { .. };

// --- [TYPES] ---------------------------------------------------------------------------

// --- [LISTS]

pub trait Listed {
    const KIND: Kind;

    fn name(&self) -> &Name;
    fn own_address(&self) -> Address;
    fn origin(&self) -> &Origin { &Origin::Create }
    fn options(&self) -> &ResourceOptions { UNSTATED }
    fn owner(&self) -> Option<Address> { None }
    fn names(&self) -> impl Iterator<Item = &Name> { iter::chain([self.name()], self.options().aliases.iter().filter_map(|former| former.identity(Self::KIND))) }
}

pub trait Identifies<T: ?Sized>: fmt::Display {
    fn declared_name(&self) -> Option<&Name>;
}

pub trait Lookup<T> {
    fn find(&self, id: &(impl Identifies<T> + ?Sized)) -> Option<&T>;
    fn require(&self, id: &(impl Identifies<T> + ?Sized)) -> Result<&T, Undeclared>;
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("`{within}` declares no `{missing}`{}", beside(*kind, missing, declared))]
pub struct Undeclared {
    pub within: Address,
    pub kind: Kind,
    pub missing: String,
    pub declared: Vec<Name>,
}

impl From<Undeclared> for String {
    fn from(value: Undeclared) -> Self { value.to_string() }
}

// --- [DECLARATIONS]

pub trait Declared: Listed + Sized + 'static {
    fn list<'document>(view: &View<'document>) -> &'document [Self];
    fn site(view: &View<'_>) -> Site;
}

pub(crate) trait Check {
    fn check(&self, at: &Site, view: &View<'_>) -> Vec<Refusal>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Declaration<'document> {
    pub address: Address,
    pub at: Site,
    pub options: &'document ResourceOptions,
    pub origin: &'document Origin,
}

impl<'document> Declaration<'document> {
    pub(crate) const fn new(address: Address, at: Site) -> Self { Self { address, at, options: UNSTATED, origin: &Origin::Create } }
    pub(crate) fn managed(self, origin: &'document Origin, options: &'document ResourceOptions) -> Self { Self { options, origin, ..self } }
}

impl<'document, T: Listed> From<(Site, &'document T)> for Declaration<'document> {
    fn from((at, row): (Site, &'document T)) -> Self { Self { address: row.own_address(), at, options: row.options(), origin: row.origin() } }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'document> View<'document> {
    pub fn list<T: Declared>(&self) -> &'document [T] { T::list(self) }
    pub fn find<T: Declared>(&self, id: &(impl Identifies<T> + ?Sized)) -> Option<&'document T> { self.list::<T>().find(id) }

    pub fn require<T: Declared>(&self, id: &(impl Identifies<T> + ?Sized)) -> Result<&'document T, Undeclared> {
        self.list::<T>().require(id).map_err(|undeclared| Undeclared { within: T::site(self).subject, ..undeclared })
    }

    pub fn declarations(&self) -> Vec<Declaration<'document>> {
        let is_run = |held: &Declaration<'_>| self.find::<App>(&held.address).is_none_or(|app| self.runs(app));
        let here = Declaration::from((Site::from(Segment::Backend).key(LOCAL), &self.document.local.environment));
        let parts = iter::chain(self.apps().flat_map(App::declarations), self.environment.parts());
        iter::once(here).chain(self.listed().filter(is_run)).chain(parts).collect()
    }

    pub fn renames(&self) -> Renames { renamed(&self.declarations()).0 }

    pub(crate) fn rows<T: Declared>(&self) -> impl Iterator<Item = (Site, &'document T)> + Clone + use<'document, T> {
        let site = T::site(self);
        self.list::<T>().iter().enumerate().map(move |(index, row)| (row.owner().map_or_else(|| site.index(index), Site::from), row))
    }

    pub(crate) fn usable<T: Declared>(&self, id: &(impl Identifies<T> + ?Sized)) -> Result<&'document T, String> {
        let row = self.require::<T>(id)?;
        row.owner().map_or(Ok(row), |owner| Err(format!("`{owner}` orders and retires `{}` by itself", row.own_address())))
    }
}

impl<T: Listed> Identifies<T> for Name {
    fn declared_name(&self) -> Option<&Name> { Some(self) }
}

impl<T: Listed> Identifies<T> for Address {
    fn declared_name(&self) -> Option<&Name> { self.identity(T::KIND) }
}

impl<T: Listed> Lookup<T> for [T] {
    fn find(&self, id: &(impl Identifies<T> + ?Sized)) -> Option<&T> {
        let name = id.declared_name()?;
        self.iter().find(|row| row.name() == name)
    }

    fn require(&self, id: &(impl Identifies<T> + ?Sized)) -> Result<&T, Undeclared> {
        self.find(id).ok_or_else(|| {
            let missing = id.declared_name().map_or_else(|| id.to_string(), |name| format!("{}:{name}", T::KIND));
            Undeclared { within: Segment::Backend.into(), kind: T::KIND, missing, declared: self.iter().map(|row| row.name().clone()).collect() }
        })
    }
}

macro_rules! declared {
    (@list document $view:ident $list:ident) => { &$view.document.$list };
    (@list $holder:ident $view:ident $list:ident) => { &$view.environment.$list };
    (@root document) => { backend };
    (@root $holder:ident) => { View::site };
    (@fact options) => { fn options(&self) -> &ResourceOptions { &self.options } };
    (@fact origin) => { fn origin(&self) -> &Origin { &self.origin } };
    (@check environment $view:tt $type:ty) => { $view.rows::<$type>().flat_map(move |(at, row)| row.check(&at, $view)) };
    (@check $holder:ident $view:tt $type:ty) => { iter::empty() };
    (@retain document $($rest:tt)*) => {};
    (@retain $holder:ident $environment:tt $former:ident $stays:ident $list:ident) => {
        let left = $former.$list.iter().filter(|row| $stays(&row.own_address()) && $environment.$list.find(row.name()).is_none()).cloned().collect::<Vec<_>>();
        $environment.$list.extend(left);
    };
    ($($holder:ident { $($list:ident: $type:ident $(<$($param:ident),+>)? as $kind:ident [$($fact:ident)*] $({ $($own:tt)* })?),+ $(,)? })+) => {
        $($(
            impl $(<$($param),+>)? Listed for $type $(<$($param),+>)? {
                const KIND: Kind = Kind::$kind;

                fn name(&self) -> &Name { self.id.name() }
                fn own_address(&self) -> Address { Address::from(&self.id) }
                $(declared! { @fact $fact })*
                $($($own)*)?
            }

            impl $(<$($param),+>)? Identifies<$type $(<$($param),+>)?> for Id<{ Kind::$kind }> {
                fn declared_name(&self) -> Option<&Name> { Some(self.name()) }
            }

            impl Declared for $type {
                fn list<'document>(view: &View<'document>) -> &'document [Self] { declared!(@list $holder view $list) }
                fn site(view: &View<'_>) -> Site { declared!(@root $holder)(view).key(&AsLowerCamelCase(stringify!($list)).to_string()) }
            }
        )+)+

        impl<'document> View<'document> {
            pub(crate) fn check_rows(&self) -> impl Iterator<Item = Refusal> { iter::empty()$($(.chain(declared!(@check $holder self $type)))+)+ }

            fn listed(&self) -> impl Iterator<Item = Declaration<'document>> { iter::empty()$($(.chain(self.rows::<$type>().map(Declaration::from)))+)+ }
        }

        impl Environment {
            pub fn retaining(mut self, former: &Self, stays: impl Fn(&Address) -> bool) -> Self {
                $($(declared! { @retain $holder self former stays $list })+)+
                self
            }
        }
    };
}

declared! {
    document {
        apps: App as App [options],
        environments: Environment as Environment [],
    }
    environment {
        instances: Instance as Instance [options origin],
        volumes: Volume<M> as Volume [options],
        machines: Machine as Machine [options origin] { fn owner(&self) -> Option<Address> { self.pool.as_ref().map(Address::from) } },
        machine_pools: MachinePool as MachinePool [options],
        clusters: Cluster as Cluster [options],
        disks: Disk as Disk [options origin],
        shared_filesystems: SharedFilesystem as SharedFilesystem [options] { fn origin(&self) -> &Origin { self.source.origin() } },
        snapshots: DiskSnapshot as Snapshot [options origin],
        addresses: ReservedAddress as Address [options origin],
        images: Image as Image [options origin],
        networks: Vpc as Network [options origin],
    }
    programs {
        containers: Container<O, I> as Container [options origin],
        daemons: Daemon<S, O> as Daemon [options origin],
    }
}

pub(crate) fn renamed(declarations: &[Declaration<'_>]) -> (Renames, Vec<Refusal>) {
    let declared = declarations.iter().rev().map(|declaration| (&declaration.address, &declaration.at)).collect::<BTreeMap<_, _>>();
    let aliases = declarations.iter().flat_map(|Declaration { address, at, options, .. }| at.rows("aliases", &options.aliases).map(move |(at, former)| (address, former, at)));
    let (mut refusals, aliases): (Vec<_>, Vec<_>) = aliases.partition_map(|(address, former, at)| match address.invalid_alias(former) {
        Some(reason) => Either::Left(at.refuse(reason)),
        None => Either::Right((former.segments().len(), (address, former, at))),
    });
    let mut renames = Renames::default();
    for (_, level) in &aliases.into_iter().sorted_by_key(|(depth, _)| *depth).chunk_by(|(depth, _)| *depth) {
        let claims = grouped::<_, _, BTreeMap<_, _>>(level.map(|(_, (address, former, at))| (renames.rewrite_ancestors(former), [(address, at)])));
        for (former, claimants) in claims {
            match (declared.get(&former), claimants.len()) {
                (Some(&live), _) => {
                    let others = claimants.into_iter().filter(|(address, _)| **address != former);
                    let reason = |address| format!("`{former}` is declared beside `{address}`. Drop the alias if its rename was applied, or pass the name on in a later apply");
                    refusals.extend(others.map(|(address, at)| at.refuse(reason(address)).beside(live.clone())));
                }
                (None, 1) => renames.aliases.extend(claimants.into_keys().map(|address| (former.clone(), address.clone()))),
                (None, _) => {
                    let names = claimants.keys().map(|address| format!("`{address}`")).join(" and ");
                    refusals.extend(Refusal::among(claimants.into_values(), |_| format!("`{former}` is the former address of {names}. One declaration alone can take its place")));
                }
            }
        }
    }
    (renames, refusals)
}

fn backend(_: &View<'_>) -> Site { Site::from(Segment::Backend) }

fn beside(kind: Kind, missing: &str, declared: &[Name]) -> impl fmt::Display {
    fmt::from_fn(move |out| {
        let mut names = iter::chain(kind.reserved(), declared.iter().map(AsRef::<str>::as_ref)).filter(|name| format!("{kind}:{name}") != missing).peekable();
        if names.peek().is_some() { write!(out, " beside {}", names.format_with(", ", |name, write| write(&format_args!("`{name}`")))) } else { Ok(()) }
    })
}
