use crate::names::Name;
use crate::quantities::Days;
use crate::reference::ResourceOptions;
use crate::schema::record;

// --- [TYPES] ---------------------------------------------------------------------------

#[record(Default)]
#[schemars(description = "Object storage bucket with optional sharing, public reads, expiration, and object locks.")]
pub struct Bucket {
    #[schemars(description = "Shared bucket name. Omit to create a bucket private to the app.")]
    pub name: Option<Name> = None,
    #[schemars(description = "Allow object reads without credentials to everybody who reaches the store. On a machine that is its private addresses alone. Defaults to `false`.")]
    pub public: bool = false,
    #[schemars(description = "Expire objects after this many whole days. Omit to keep objects until deleted.")]
    pub expire: Option<Days> = None,
    #[schemars(description = "Keep app credentials from deleting or replacing stored objects. Each stays held until `expire`, for 36,500 days at most, \
                              even after `lock` is turned off. Defaults to `false`.")]
    pub lock: bool = false,
    #[serde(flatten)]
    pub options: ResourceOptions = ResourceOptions { .. },
}
