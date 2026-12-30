use std::collections::BTreeSet;

use url::Url;

use crate::names::{Name, text};
use crate::quantities::Days;
use crate::reference::ResourceOptions;
use crate::resource::Copies;
use crate::schema::{Annotation, record};

// --- [TYPES] ---------------------------------------------------------------------------

#[record(Default)]
#[schemars(description = "Object storage bucket with optional sharing, public reads, expiration, and object locks.")]
pub struct Bucket {
    #[schemars(description = "Shared bucket name. Omit to create a bucket private to the app.", transform = Annotation::Named("bucket"))]
    pub name: Option<Name> = None,
    #[schemars(description = "Allow object reads without credentials to everybody who reaches the store. On a machine that is its private addresses alone. Defaults to `false`.")]
    pub public: bool = false,
    #[schemars(description = "Expire objects after this many whole days. Omit to keep objects until deleted.")]
    pub expire: Option<Days> = None,
    #[schemars(description = "Keep app credentials from deleting or replacing stored objects. Each stays held until `expire`, for 36,500 days at most, \
                              even after `lock` is turned off. Defaults to `false`.")]
    pub lock: bool = false,
    #[schemars(description = "Web origins, such as `https://shop.example.com`, whose pages can read and write objects with a signed URL. Omit to answer no page.")]
    pub origins: BTreeSet<WebOrigin> = BTreeSet::new(),
    #[schemars(description = "What a sanitized copy of these objects leaves out. State `{}` to copy all of them. Omit to keep them where they are, so a copy starts empty.")]
    pub copies: Option<Copies> = None,
    #[serde(flatten)]
    pub options: ResourceOptions = ResourceOptions { .. },
}

text! {
    WebOrigin(
        named "a web origin such as `https://shop.example.com` or `http://localhost:5173`: scheme and host as a browser sends them, with a port that is not the default one, no path and no `*`",
        r"https?://[^/?#@*\s]+"
    ) like "https://shop.example.com"
        where |origin: &str| !origin.contains('*') && Url::parse(origin).is_ok_and(|url| matches!(url.scheme(), "http" | "https") && url.origin().ascii_serialization() == origin);
}

crate::Rewrite! { WebOrigin }
