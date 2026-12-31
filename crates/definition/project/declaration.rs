use core::borrow::Borrow;
use core::{fmt, iter};

use heck::AsLowerCamelCase;
use itertools::Itertools;

use crate::app::App;
use crate::cluster::Cluster;
use crate::container::Container;
use crate::daemon::Daemon;
use crate::environment::Environment;
use crate::errors::{Refusal, Site, Subject};
use crate::filesystem::SharedFilesystem;
use crate::hosting::Instance;
use crate::machine::assets::{Disk, DiskSnapshot, Image, ReservedAddress};
use crate::machine::{Machine, MachinePool};
use crate::names::Name;
use crate::network::Vpc;
use crate::reference::{Address, FormerAddress, Id, Kind, Origin, Renames, ResourceOptions};
use crate::values::View;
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
}

pub trait Identifies<T: ?Sized>: Borrow<Name> {}

impl<T: Listed> Identifies<T> for Name {}

pub trait Lookup<T> {
    fn find(&self, id: &(impl Identifies<T> + ?Sized)) -> Option<&T>;

    fn require(&self, id: &(impl Identifies<T> + ?Sized)) -> Result<&T, Undeclared>;
}

impl<T: Listed> Lookup<T> for [T] {
    fn find(&self, id: &(impl Identifies<T> + ?Sized)) -> Option<&T> { self.iter().find(|row| row.name() == Borrow::<Name>::borrow(id)) }

    fn require(&self, id: &(impl Identifies<T> + ?Sized)) -> Result<&T, Undeclared> {
        self.find(id).ok_or_else(|| Undeclared { kind: T::KIND, name: Borrow::<Name>::borrow(id).clone(), declared: self.iter().map(|row| row.name().clone()).collect() })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("the definition holds no {kind} `{name}`{}", beside(*kind, name, declared))]
pub struct Undeclared {
    pub kind: Kind,
    pub name: Name,
    pub declared: Vec<Name>,
}

fn beside(kind: Kind, missing: &Name, declared: &[Name]) -> impl fmt::Display {
    fmt::from_fn(move |out| {
        let mut names = iter::chain(kind.reserved(), declared.iter().map(AsRef::<str>::as_ref)).filter(|name| *name != AsRef::<str>::as_ref(missing)).peekable();
        if names.peek().is_some() { write!(out, ", where it holds {}", names.format_with(", ", |name, write| write(&format_args!("`{name}`")))) } else { Ok(()) }
    })
}

// --- [DECLARATIONS]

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

    pub(crate) fn renaming(&self) -> (&Address, &[FormerAddress]) { (&self.address, &self.options.aliases) }
}

impl<'document, T: Listed> From<(Site, &'document T)> for Declaration<'document> {
    fn from((at, row): (Site, &'document T)) -> Self { Self { address: row.own_address(), at, options: row.options(), origin: row.origin() } }
}

pub trait Declared: Listed + Sized + 'static {
    fn list(view: View<'_>) -> &[Self];

    fn site(view: View<'_>) -> Site;
}

pub(crate) trait Check {
    fn check(&self, at: &Site, view: View<'_>) -> Vec<Refusal>;
}

macro_rules! declared {
    (@list document $view:ident $list:ident) => { &$view.document.$list };
    (@list place $view:ident $list:ident) => { $view.environment.map_or(&$view.document.local.$list, |environment| &environment.$list) };
    (@list environment $view:ident $list:ident) => { $view.environment.map_or(&[], |environment| &environment.$list) };
    (@root document) => { backend };
    (@root $holder:ident) => { View::site };
    (@fact options) => { fn options(&self) -> &ResourceOptions { &self.options } };
    (@fact origin) => { fn origin(&self) -> &Origin { &self.origin } };
    (@check document $view:tt $type:ty) => { iter::empty() };
    (@check $holder:ident $view:tt $type:ty) => { $view.rows::<$type>().flat_map(move |(at, row)| row.check(&at, $view)) };
    ($($holder:ident { $($list:ident: $type:ident $(<$($param:ident),+>)? as $kind:ident [$($fact:ident)*] $({ $($own:tt)* })?),+ $(,)? })+) => {
        $($(
            impl $(<$($param),+>)? Listed for $type $(<$($param),+>)? {
                const KIND: Kind = Kind::$kind;

                fn name(&self) -> &Name { self.id.name() }

                fn own_address(&self) -> Address { Address::from(&self.id) }

                $(declared! { @fact $fact })*

                $($($own)*)?
            }

            impl $(<$($param),+>)? Identifies<$type $(<$($param),+>)?> for Id<{ Kind::$kind }> {}

            impl Declared for $type {
                fn list(view: View<'_>) -> &[Self] { declared!(@list $holder view $list) }

                fn site(view: View<'_>) -> Site { declared!(@root $holder)(view).key(&AsLowerCamelCase(stringify!($list)).to_string()) }
            }
        )+)+

        impl<'document> View<'document> {
            fn listed(self) -> impl Iterator<Item = Declaration<'document>> { iter::empty()$($(.chain(self.rows::<$type>().map(Declaration::from)))+)+ }

            pub(crate) fn check_rows(self) -> impl Iterator<Item = Refusal> { iter::empty()$($(.chain(declared!(@check $holder self $type)))+)+ }
        }
    };
}

declared! {
    document {
        apps: App as App [options],
        environments: Environment as Environment [],
    }
    place {
        instances: Instance as Instance [options origin],
        volumes: Volume<M> as Volume [options],
        containers: Container<K, O, I> as Container [options origin],
        daemons: Daemon<K, S, O> as Daemon [options origin],
    }
    environment {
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
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn backend(_: View<'_>) -> Site { Site::from(Subject::Backend) }

impl<'document> View<'document> {
    pub fn list<T: Declared>(self) -> &'document [T] { T::list(self) }

    pub(crate) fn rows<T: Declared>(self) -> impl Iterator<Item = (Site, &'document T)> + Clone {
        let site = T::site(self);
        self.list::<T>().iter().enumerate().map(move |(index, row)| (row.owner().map_or_else(|| site.index(index), Site::from), row))
    }

    pub fn find<T: Declared>(self, id: &(impl Identifies<T> + ?Sized)) -> Option<&'document T> { self.list::<T>().find(id) }

    pub fn require<T: Declared>(self, id: &(impl Identifies<T> + ?Sized)) -> Result<&'document T, Undeclared> { self.list::<T>().require(id) }

    pub(crate) fn usable<T: Declared>(self, id: &(impl Identifies<T> + ?Sized)) -> Result<&'document T, String> {
        let row = self.require::<T>(id).map_err(|undeclared| undeclared.to_string())?;
        row.owner().map_or(Ok(row), |owner| Err(format!("`{owner}` orders and retires `{}` by itself", row.own_address())))
    }

    pub fn declarations(self) -> Vec<Declaration<'document>> {
        let is_run = |held: &Declaration<'_>| Id::<{ Kind::App }>::try_from(&held.address).ok().and_then(|app| self.find(&app)).is_none_or(|app| self.runs(app));
        let parts = iter::chain(self.apps().flat_map(App::declarations), self.environment.into_iter().flat_map(Environment::parts));
        self.listed().filter(is_run).chain(parts).collect()
    }

    pub fn declaration(self, address: &Address) -> Option<Declaration<'document>> { self.declarations().into_iter().find(|declaration| declaration.address == *address) }

    pub fn renames(self) -> Renames { Renames::new(self.declarations().iter().map(Declaration::renaming)) }
}
