use std::{fs::File, io, path::Path};

use greennode_sdk::RequestContext;

use super::LocalError;

pub(super) fn open_regular(_: &Path, _: bool) -> io::Result<File> {
    Err(io::ErrorKind::Unsupported.into())
}

pub(crate) struct Snapshot {
    pub(crate) file: File,
    pub(crate) size: i64,
}

impl Snapshot {
    pub(crate) fn create(_: &RequestContext, _: File, _: &Path) -> io::Result<Self> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

pub(crate) struct Destination;
pub(crate) struct Stage;

impl Destination {
    pub(crate) fn check(_: &Path, _: bool) -> Result<Self, LocalError> {
        Err(LocalError::usage(
            "object file transfers are unsupported on this platform",
        ))
    }

    pub(crate) fn stage(&self) -> io::Result<(File, Stage)> {
        Err(io::ErrorKind::Unsupported.into())
    }

    pub(crate) fn publish(&self, _: Stage, _: &RequestContext) -> Result<(), &'static str> {
        Err("object file transfers are unsupported on this platform")
    }
}
