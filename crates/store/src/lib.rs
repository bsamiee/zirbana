//! Everything stored, in two forms of one interface: the file form that serves `local`, one record per backend in the engine's folder, holding
//! each instance's secrets by the catalog's words and its loopback ports, and each share's credential, drawn from a random source its caller
//! passes; and the bucket form of every named environment, each unit's state, credentials, and history sealed to the root key in the
//! account's bucket beside the unit's lock.

mod bucket;
mod file;
mod record;

pub use bucket::{Holder, Kept, Store, Unit, checked, listed, locked, object, opened, r2, reached, released, sealed};
pub use file::{StoreError, files, updated};
pub use record::{Asked, Holds, Instance, Lost, Part, Record, Replaced, Share, drawn, ported, shared, structure_hash};
