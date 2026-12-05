//! Object storage abstraction.
//!
//! Business code talks to [`ObjectStorage`]; [`gcs::GcsBucket`] is the production
//! implementation. `memory::InMemoryStorage` backs the test-suite only (`test-utils` feature).
//!
//! Two buckets ([`Buckets`]): the public one (fine-grained access control, every site photo
//! written `publicRead`) and the private one (invoices, personal and internal files, never
//! public, served through short-lived signed URLs). The API and the media worker write every
//! object themselves (server to server, so no bucket needs CORS); browsers never upload to a
//! bucket directly. Without `GCS_PRIVATE_BUCKET_NAME`, private files stay in the public bucket
//! with a `private` ACL (development, and production until the private bucket is created).

pub mod gcs;
#[cfg(any(test, feature = "test-utils"))]
pub mod memory;

use std::{sync::Arc, time::Duration};

use async_trait::async_trait;
use bytes::Bytes;

/// One bucket. Implementations must be cheap to share (`Arc<dyn ObjectStorage>`).
#[async_trait]
pub trait ObjectStorage: Send + Sync + 'static {
    /// Writes an object with its content type, cache policy and ACL (replaces any same key).
    async fn put(&self, key: &str, bytes: Bytes, options: &PutOptions) -> Result<(), StorageError>;

    /// Time-limited download URL (private objects).
    async fn signed_download_url(
        &self,
        key: &str,
        ttl: Duration,
        download_filename: Option<&str>,
    ) -> Result<String, StorageError>;

    /// Whole object, `None` if it does not exist (the media worker reads uploads with it).
    async fn get(&self, key: &str) -> Result<Option<Bytes>, StorageError>;

    /// Keys under `prefix` (every version of a media asset, abandoned uploads).
    async fn list(&self, prefix: &str) -> Result<Vec<String>, StorageError>;

    /// Object metadata, `None` if the object does not exist.
    async fn head(&self, key: &str) -> Result<Option<ObjectMeta>, StorageError>;

    /// Idempotent: deleting a missing object succeeds.
    async fn delete(&self, key: &str) -> Result<(), StorageError>;

    /// Stable public URL (only meaningful for `public-read` objects).
    fn public_url(&self, key: &str) -> String;

    /// Bucket name, as stored in `media_assets.bucket`.
    fn bucket_name(&self) -> &str;

    /// Cheap authenticated round-trip, used by startup diagnostics.
    async fn check(&self) -> Result<(), StorageError>;
}

/// One bucket.
pub type SharedStorage = Arc<dyn ObjectStorage>;

/// The application's two buckets. `private` may be the same bucket as `public` (see the module
/// documentation).
#[derive(Clone)]
pub struct Buckets {
    pub public: SharedStorage,
    pub private: SharedStorage,
}

impl Buckets {
    pub fn new(public: SharedStorage, private: SharedStorage) -> Self {
        Self { public, private }
    }

    /// Both roles in one bucket.
    pub fn single(bucket: SharedStorage) -> Self {
        Self {
            public: bucket.clone(),
            private: bucket,
        }
    }

    pub fn separate_private(&self) -> bool {
        self.public.bucket_name() != self.private.bucket_name()
    }

    /// Where new files of this visibility go.
    pub fn for_private(&self, private: bool) -> &SharedStorage {
        if private { &self.private } else { &self.public }
    }

    /// The bucket a row names (`media_assets.bucket`): files written before the private bucket
    /// existed stay readable where they are.
    pub fn by_name(&self, name: &str) -> &SharedStorage {
        if name == self.private.bucket_name() {
            &self.private
        } else {
            &self.public
        }
    }

    /// The bucket that holds a private file known by its key only (invoice PDFs): the private
    /// bucket, else the public one where older files were written.
    pub async fn locate_private(&self, key: &str) -> Result<&SharedStorage, StorageError> {
        if self.separate_private()
            && self.private.head(key).await?.is_none()
            && self.public.head(key).await?.is_some()
        {
            return Ok(&self.public);
        }
        Ok(&self.private)
    }
}

/// Access of one object, set when it is written (GCS predefined ACLs).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObjectAcl {
    /// Anyone can read it at its public URL (site photos). The project keeps full control.
    PublicRead,
    /// Only the project (owner, IAM grants) can read it; others get a signed URL.
    Private,
}

impl ObjectAcl {
    /// Name of the predefined ACL in the GCS API.
    pub fn predefined(self) -> &'static str {
        match self {
            Self::PublicRead => "publicRead",
            Self::Private => "private",
        }
    }
}

#[derive(Debug, Clone)]
pub struct PutOptions {
    pub content_type: String,
    pub acl: ObjectAcl,
    pub cache_control: Option<String>,
    /// `inline; filename="..."` for PDFs and SVGs shown in the browser.
    pub content_disposition: Option<String>,
}

impl PutOptions {
    pub fn new(content_type: impl Into<String>, acl: ObjectAcl, cache_control: &str) -> Self {
        Self {
            content_type: content_type.into(),
            acl,
            cache_control: Some(cache_control.to_string()),
            content_disposition: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ObjectMeta {
    pub size: u64,
    pub content_type: String,
}

#[derive(Debug, thiserror::Error)]
pub enum StorageError {
    #[error("storage signing failed: {0}")]
    Signing(String),
    #[error("storage request failed: {0}")]
    Backend(String),
}
