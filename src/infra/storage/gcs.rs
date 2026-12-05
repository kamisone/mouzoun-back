//! Google Cloud Storage implementation, built on Google's official Rust SDK.
//!
//! - Signed URLs are produced locally with the service-account key (no network call).
//! - Metadata operations use `StorageControl`, object writes use `Storage`.
//! - Both clients pool connections internally and are shared across buckets.

use std::{sync::Arc, time::Duration};

use anyhow::Context;
use async_trait::async_trait;
use axum::http::Method;
use bytes::Bytes;
use google_cloud_auth::{
    credentials::{self, Credentials, service_account},
    signer::Signer,
};
use google_cloud_gax::error::rpc::Code;
use google_cloud_storage::{
    builder::storage::SignedUrlBuilder,
    client::{Storage, StorageControl},
};
use serde_json::json;

use super::{Buckets, ObjectMeta, ObjectStorage, PutOptions, StorageError};
use crate::config::{GcsCredentials, StorageConfig};

struct GcsClients {
    storage: Storage,
    control: StorageControl,
    signer: Signer,
}

pub struct GcsBucket {
    clients: Arc<GcsClients>,
    name: String,
    /// The public bucket uses fine-grained access control: every object gets its ACL. The
    /// private bucket never holds public objects, so its objects keep the bucket's default
    /// (project-private) access, which also works under uniform bucket-level access.
    set_acl: bool,
    /// Bucket resource name: `projects/_/buckets/<name>`.
    resource: String,
    public_base_url: String,
}

/// Builds the GCS clients and the buckets. Fails fast on malformed credentials.
pub async fn connect(config: &StorageConfig) -> anyhow::Result<Buckets> {
    let (credentials, signer) = build_credentials(&config.credentials)?;
    let storage = Storage::builder()
        .with_credentials(credentials.clone())
        .build()
        .await
        .context("building GCS storage client")?;
    let control = StorageControl::builder()
        .with_credentials(credentials)
        .build()
        .await
        .context("building GCS control client")?;
    let clients = Arc::new(GcsClients {
        storage,
        control,
        signer,
    });

    let public = Arc::new(GcsBucket::new(
        clients.clone(),
        &config.bucket,
        config.public_base_url.clone(),
        true,
    ));

    // Signing is local: this proves the private key is usable before we accept traffic.
    public
        .signed_download_url("__startup_check__", Duration::from_secs(60), None)
        .await
        .context("GCS credentials cannot sign URLs (check GCS_PRIVATE_KEY)")?;

    Ok(match &config.private_bucket {
        Some(name) => Buckets::new(
            public,
            Arc::new(GcsBucket::new(
                clients,
                name,
                format!("https://storage.googleapis.com/{name}"),
                false,
            )),
        ),
        None => Buckets::single(public),
    })
}

fn build_credentials(creds: &GcsCredentials) -> anyhow::Result<(Credentials, Signer)> {
    match creds {
        GcsCredentials::ServiceAccount {
            project_id,
            client_email,
            private_key_id,
            private_key,
        } => {
            let key = json!({
                "type": "service_account",
                "project_id": project_id,
                "private_key_id": private_key_id,
                "private_key": private_key,
                "client_email": client_email,
                "token_uri": "https://oauth2.googleapis.com/token",
            });
            let credentials = service_account::Builder::new(key.clone())
                .build()
                .context("invalid GCS service-account credentials")?;
            let signer = service_account::Builder::new(key)
                .build_signer()
                .context("invalid GCS service-account signer")?;
            Ok((credentials, signer))
        }
        GcsCredentials::ApplicationDefault => {
            let credentials = credentials::Builder::default()
                .build()
                .context("no Application Default Credentials found")?;
            let signer = credentials::Builder::default()
                .build_signer()
                .context("Application Default Credentials cannot sign URLs")?;
            Ok((credentials, signer))
        }
    }
}

impl GcsBucket {
    fn new(clients: Arc<GcsClients>, bucket: &str, public_base_url: String, set_acl: bool) -> Self {
        Self {
            clients,
            name: bucket.to_owned(),
            set_acl,
            resource: format!("projects/_/buckets/{bucket}"),
            public_base_url,
        }
    }
}

#[async_trait]
impl ObjectStorage for GcsBucket {
    async fn put(&self, key: &str, bytes: Bytes, options: &PutOptions) -> Result<(), StorageError> {
        let mut write = self
            .clients
            .storage
            .write_object(&self.resource, key, bytes)
            .set_content_type(&options.content_type);
        if self.set_acl {
            write = write.set_predefined_acl(options.acl.predefined());
        }
        if let Some(cc) = &options.cache_control {
            write = write.set_cache_control(cc);
        }
        if let Some(cd) = &options.content_disposition {
            write = write.set_content_disposition(cd);
        }
        write.send_unbuffered().await.map_err(backend)?;
        Ok(())
    }

    async fn signed_download_url(
        &self,
        key: &str,
        ttl: Duration,
        download_filename: Option<&str>,
    ) -> Result<String, StorageError> {
        let mut builder = SignedUrlBuilder::for_object(&self.resource, key)
            .with_method(Method::GET)
            .with_expiration(ttl);
        if let Some(name) = download_filename {
            builder = builder.with_query_param(
                "response-content-disposition",
                format!("attachment; filename=\"{name}\""),
            );
        }
        builder
            .sign_with(&self.clients.signer)
            .await
            .map_err(|e| StorageError::Signing(e.to_string()))
    }

    async fn get(&self, key: &str) -> Result<Option<Bytes>, StorageError> {
        let mut response = match self
            .clients
            .storage
            .read_object(&self.resource, key)
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) if is_not_found(&e) => return Ok(None),
            Err(e) => return Err(backend(e)),
        };
        let mut out = bytes::BytesMut::new();
        while let Some(chunk) = response.next().await {
            out.extend_from_slice(&chunk.map_err(backend)?);
        }
        Ok(Some(out.freeze()))
    }

    async fn list(&self, prefix: &str) -> Result<Vec<String>, StorageError> {
        let mut keys = Vec::new();
        let mut token = String::new();
        loop {
            let page = self
                .clients
                .control
                .list_objects()
                .set_parent(&self.resource)
                .set_prefix(prefix)
                .set_page_token(token)
                .send()
                .await
                .map_err(backend)?;
            keys.extend(page.objects.into_iter().map(|o| o.name));
            if page.next_page_token.is_empty() {
                return Ok(keys);
            }
            token = page.next_page_token;
        }
    }

    async fn head(&self, key: &str) -> Result<Option<ObjectMeta>, StorageError> {
        match self
            .clients
            .control
            .get_object()
            .set_bucket(&self.resource)
            .set_object(key)
            .send()
            .await
        {
            Ok(obj) => Ok(Some(ObjectMeta {
                size: u64::try_from(obj.size).unwrap_or_default(),
                content_type: obj.content_type,
            })),
            Err(e) if is_not_found(&e) => Ok(None),
            Err(e) => Err(backend(e)),
        }
    }

    async fn delete(&self, key: &str) -> Result<(), StorageError> {
        match self
            .clients
            .control
            .delete_object()
            .set_bucket(&self.resource)
            .set_object(key)
            .send()
            .await
        {
            Ok(_) => Ok(()),
            Err(e) if is_not_found(&e) => Ok(()),
            Err(e) => Err(backend(e)),
        }
    }

    fn public_url(&self, key: &str) -> String {
        format!("{}/{key}", self.public_base_url)
    }

    fn bucket_name(&self) -> &str {
        &self.name
    }

    async fn check(&self) -> Result<(), StorageError> {
        // A 404 on a probe key proves the credentials and bucket access work.
        self.head("__healthcheck__").await.map(|_| ())
    }
}

fn is_not_found(e: &google_cloud_storage::Error) -> bool {
    e.http_status_code() == Some(404) || e.status().is_some_and(|s| s.code == Code::NotFound)
}

fn backend(e: google_cloud_storage::Error) -> StorageError {
    StorageError::Backend(e.to_string())
}
