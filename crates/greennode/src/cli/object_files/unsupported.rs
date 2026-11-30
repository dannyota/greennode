use std::{fs::File, io, path::Path};

use greennode_sdk::{Clock, RequestContext};

use super::{FileFailure, LocalError};

pub(super) fn open_regular(_: &Path, _: bool) -> io::Result<File> {
    Err(io::ErrorKind::Unsupported.into())
}

pub(crate) struct Snapshot {
    pub(crate) file: File,
    pub(crate) size: i64,
}

impl Snapshot {
    pub(crate) fn create(
        _: &RequestContext,
        _: &dyn Clock,
        _: File,
        _: &Path,
    ) -> Result<Self, FileFailure> {
        Err(FileFailure::Io)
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

    pub(crate) fn publish(
        self,
        _: Stage,
        _: &RequestContext,
        _: &dyn Clock,
    ) -> Result<(), FileFailure> {
        Err(FileFailure::Io)
    }
}

pub(crate) fn close(_: File) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}
