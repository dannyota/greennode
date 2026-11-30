use std::{
    ffi::OsStr,
    fs::File,
    path::{Path, PathBuf},
};

use greennode_sdk::{
    ConfigSource, RequestContext,
    storage::{GetObjectInput, ObjectClient, PutObjectInput},
};
use serde::Serialize;
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;

use crate::cli::object_files::{self, Destination, Snapshot};

use super::{Action, CommandError, failed, flags::Values};

pub(super) enum Local {
    None,
    Source { source: File, temp_dir: PathBuf },
    Destination(Destination),
}

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
pub(super) struct Metadata {
    pub(super) content_length: i64,
    #[serde(rename = "SHA256")]
    pub(super) sha256: String,
    #[serde(rename = "ETag")]
    pub(super) etag: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) destination: Option<String>,
}

pub(super) async fn prepare(
    action: Action,
    flags: &Values<'_>,
    config: &dyn ConfigSource,
) -> Result<Local, CommandError> {
    if !action.transfer() {
        return Ok(Local::None);
    }
    let path = flags.path.to_owned();
    let replace = flags.replace;
    let temp_dir = (action == Action::Put).then(|| {
        config
            .var_os(OsStr::new("TMPDIR"))
            .filter(|path| !path.is_empty())
            .map_or_else(|| PathBuf::from("/tmp"), PathBuf::from)
    });
    Ok(tokio::task::spawn_blocking(move || {
        if let Some(temp_dir) = temp_dir {
            object_files::check_source(Path::new(&path))
                .map(|source| Local::Source { source, temp_dir })
        } else {
            Destination::check(Path::new(&path), replace).map(Local::Destination)
        }
    })
    .await
    .map_err(|_| failed("could not check object transfer file"))??)
}

pub(super) async fn perform(
    client: &ObjectClient,
    ctx: &RequestContext,
    flags: &Values<'_>,
    local: Local,
) -> Result<Metadata, CommandError> {
    let bucket = flags.bucket.to_owned();
    let key = flags.key.to_owned();
    match local {
        Local::Source { source, temp_dir } => {
            let context = ctx.clone();
            let snapshot =
                tokio::task::spawn_blocking(move || Snapshot::create(&context, source, &temp_dir))
                    .await
                    .map_err(|_| failed("could not snapshot object file"))?
                    .map_err(|_| failed("could not snapshot object file"))?;
            let mut file = tokio::fs::File::from_std(snapshot.file);
            let metadata = client
                .put_object(
                    ctx,
                    PutObjectInput {
                        bucket,
                        key,
                        body: &mut file,
                        content_length: snapshot.size,
                        replace: flags.replace,
                    },
                )
                .await?;
            Ok(Metadata {
                content_length: metadata.content_length,
                sha256: metadata.sha256,
                etag: metadata.etag,
                destination: None,
            })
        }
        Local::Destination(destination) => {
            const FAILED: &str = "could not complete object download";
            let mut output = client
                .get_object(
                    ctx,
                    GetObjectInput {
                        bucket,
                        key,
                        max_bytes: flags.max_download,
                    },
                )
                .await?;
            let (file, stage, destination) = tokio::task::spawn_blocking(move || {
                let (file, stage) = destination.stage().map_err(|_| failed(FAILED))?;
                Ok::<_, crate::cli::dispatch::LocalError>((file, stage, destination))
            })
            .await
            .map_err(|_| failed(FAILED))??;
            let mut file = tokio::fs::File::from_std(file);
            let mut sha = Sha256::new();
            let mut count = 0;
            while let Some(chunk) = output
                .body
                .next_chunk()
                .await
                .map_err(CommandError::download)?
            {
                file.write_all(&chunk).await.map_err(|_| failed(FAILED))?;
                sha.update(&chunk);
                count += chunk.len() as i64;
            }
            output.body.close();
            file.sync_all().await.map_err(|_| failed(FAILED))?;
            let context = ctx.clone();
            let file = file.into_std().await;
            tokio::task::spawn_blocking(move || {
                drop(file);
                destination.publish(stage, &context).map_err(failed)
            })
            .await
            .map_err(|_| failed(FAILED))??;
            Ok(Metadata {
                content_length: count,
                sha256: sha
                    .finalize()
                    .iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect(),
                etag: output.etag,
                destination: Some(flags.path.to_owned()),
            })
        }
        Local::None => Err(failed("object transfer file unavailable").into()),
    }
}
