use std::{fs::File, io, path::Path};

use greennode_sdk::{
    Clock, ContextEnd, RequestContext, Secret,
    storage::{MAX_PUT_OBJECT_SIZE, ObjectCredentials},
};

use super::dispatch::LocalError;

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod unix;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) use unix::{Destination, Snapshot, close};

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
#[path = "object_files/unsupported.rs"]
mod unix;
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) use unix::{Destination, Snapshot, close};

const CREDENTIAL_BYTES: usize = 16 * 1024;

pub(crate) fn credentials(path: &Path) -> Result<ObjectCredentials, LocalError> {
    use std::io::Read;
    let error = || {
        LocalError {
        code: "NoCredentials",
        message: "vngcloud: invalid config: vngcloud: credentials file error: S3 credentials file is missing, unsafe, or malformed".into(),
        exit: 3,
    }
    };
    let file = unix::open_regular(path, true).map_err(|_| error())?;
    let mut raw = zeroize::Zeroizing::new(Vec::new());
    let mut reader = file.take(CREDENTIAL_BYTES as u64 + 1);
    reader.read_to_end(&mut raw).map_err(|_| error())?;
    close(reader.into_inner()).map_err(|_| error())?;
    parse_credentials(&raw).ok_or_else(error)
}

fn parse_credentials(raw: &[u8]) -> Option<ObjectCredentials> {
    if raw.len() > CREDENTIAL_BYTES {
        return None;
    }
    let mut section = false;
    let mut access = None;
    let mut secret = None;
    for line in std::str::from_utf8(raw).ok()?.split('\n') {
        let line = line
            .strip_suffix('\r')
            .unwrap_or(line)
            .trim_matches([' ', '\t']);
        if line.is_empty() || line.starts_with(['#', ';']) {
            continue;
        }
        if line == "[default]" && !section {
            section = true;
            continue;
        }
        let (key, value) = line.split_once('=')?;
        let value = value.trim_matches([' ', '\t']);
        if !section
            || value.is_empty()
            || value.contains(['"', '\'', '#', '$', ';', '`'])
            || value.contains("%(")
            || value.bytes().any(|byte| byte.is_ascii_control())
        {
            return None;
        }
        let slot = match key.trim_matches([' ', '\t']) {
            "aws_access_key_id" => &mut access,
            "aws_secret_access_key" => &mut secret,
            _ => return None,
        };
        if slot.is_some() {
            return None;
        }
        *slot = Some(Secret::new(value));
    }
    Some(ObjectCredentials {
        access_key_id: access?,
        secret_access_key: secret?,
    })
}

pub(crate) fn check_source(path: &Path) -> Result<File, LocalError> {
    let error = || LocalError::usage("--body must name a readable regular file");
    let file = unix::open_regular(path, false).map_err(|_| error())?;
    if file.metadata().map_err(|_| error())?.len() > MAX_PUT_OBJECT_SIZE as u64 {
        return Err(LocalError::usage("--body exceeds 5000000000 bytes"));
    }
    Ok(file)
}

pub(crate) enum FileFailure {
    Io,
    Context(ContextEnd),
    Published(&'static str),
}

impl From<io::Error> for FileFailure {
    fn from(_: io::Error) -> Self {
        Self::Io
    }
}

pub(crate) fn context_check(ctx: &RequestContext, clock: &dyn Clock) -> Result<(), FileFailure> {
    ctx.check(clock)
        .map_or(Ok(()), |end| Err(FileFailure::Context(end)))
}
