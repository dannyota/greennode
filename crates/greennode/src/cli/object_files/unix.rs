use std::{
    ffi::OsString,
    fs::File,
    io::{self, Read, Seek, Write},
    os::fd::OwnedFd,
    path::Path,
    sync::Arc,
};

use greennode_sdk::{Clock, RequestContext, storage::MAX_PUT_OBJECT_SIZE};
use rustix::{
    fs::{
        AtFlags, FileType, Mode, OFlags, fchmod, fstat, linkat, open, openat, renameat, statat,
        unlinkat,
    },
    io::Errno,
    process::geteuid,
};

use super::{FileFailure, LocalError, context_check};

const BASE: OFlags = OFlags::RDONLY
    .union(OFlags::CLOEXEC)
    .union(OFlags::NONBLOCK);
const PRIVATE: Mode = Mode::RUSR.union(Mode::WUSR);

pub(super) fn open_regular(path: &Path, private: bool) -> io::Result<File> {
    let flags = if private {
        BASE | OFlags::NOFOLLOW
    } else {
        BASE
    };
    let fd = open(path, flags, Mode::empty())?;
    let stat = fstat(&fd)?;
    if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile
        || (private && (stat.st_uid != geteuid().as_raw() || stat.st_mode & 0o7777 != 0o600))
    {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(File::from(fd))
}

pub(crate) fn close(file: File) -> io::Result<()> {
    nix::unistd::close(file).map_err(Into::into)
}

impl From<Errno> for FileFailure {
    fn from(_: Errno) -> Self {
        Self::Io
    }
}

pub(crate) struct Snapshot {
    pub(crate) file: File,
    pub(crate) size: i64,
}

impl Snapshot {
    pub(crate) fn create(
        ctx: &RequestContext,
        clock: &dyn Clock,
        source: File,
        temp_dir: &Path,
    ) -> Result<Self, FileFailure> {
        context_check(ctx, clock)?;
        let dir = open(
            temp_dir,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )?;
        let (mut file, mut stage) = Stage::create(Arc::new(dir))?;
        stage.remove()?;
        let mut source = source.take(MAX_PUT_OBJECT_SIZE as u64 + 1);
        let mut size = 0;
        let mut buffer = zeroize::Zeroizing::new(vec![0; 32 * 1024]);
        loop {
            context_check(ctx, clock)?;
            let count = source.read(&mut buffer)?;
            context_check(ctx, clock)?;
            if count == 0 {
                break;
            }
            size += count as i64;
            if size > MAX_PUT_OBJECT_SIZE {
                return Err(FileFailure::Io);
            }
            file.write_all(&buffer[..count])?;
        }
        close(source.into_inner())?;
        file.flush()?;
        file.sync_all()?;
        file.rewind()?;
        context_check(ctx, clock)?;
        Ok(Self { file, size })
    }
}

pub(crate) struct Destination {
    dir: Arc<OwnedFd>,
    name: OsString,
    replace: bool,
}

impl Destination {
    pub(crate) fn check(path: &Path, replace: bool) -> Result<Self, LocalError> {
        let name = path
            .file_name()
            .filter(|_| {
                path.as_os_str()
                    .as_encoded_bytes()
                    .rsplit(|byte| *byte == b'/')
                    .next()
                    .is_some_and(|suffix| !matches!(suffix, b"" | b"." | b".."))
            })
            .ok_or_else(|| {
                LocalError::usage("object destination is occupied or is not a regular file")
            })?;
        let parent = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let dir = open(
            parent,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|_| {
            LocalError::usage("object destination parent must be an existing directory")
        })?;
        let destination = Self {
            dir: Arc::new(dir),
            name: name.to_owned(),
            replace,
        };
        destination.check_entry()?;
        Ok(destination)
    }

    fn check_entry(&self) -> Result<(), LocalError> {
        match statat(&self.dir, &self.name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(stat)
                if self.replace
                    && FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile =>
            {
                Ok(())
            }
            Err(Errno::NOENT) => Ok(()),
            Ok(_) => Err(LocalError::usage(
                "object destination is occupied or is not a regular file",
            )),
            Err(_) => Err(LocalError::usage("could not check object destination")),
        }
    }

    pub(crate) fn stage(&self) -> io::Result<(File, Stage)> {
        self.check_entry()
            .map_err(|_| io::ErrorKind::PermissionDenied)?;
        Stage::create(self.dir.clone())
    }

    pub(crate) fn publish(
        self,
        stage: Stage,
        ctx: &RequestContext,
        clock: &dyn Clock,
    ) -> Result<(), FileFailure> {
        self.publish_with(stage, ctx, clock, Stage::remove)
    }

    fn publish_with(
        self,
        mut stage: Stage,
        ctx: &RequestContext,
        clock: &dyn Clock,
        remove: impl FnOnce(&mut Stage) -> io::Result<()>,
    ) -> Result<(), FileFailure> {
        context_check(ctx, clock)?;
        if self.replace {
            self.check_entry().map_err(|_| FileFailure::Io)?;
            context_check(ctx, clock)?;
            renameat(&self.dir, &stage.name, &self.dir, &self.name)?;
            stage.present = false;
        } else {
            linkat(
                &self.dir,
                &stage.name,
                &self.dir,
                &self.name,
                AtFlags::empty(),
            )?;
            if remove(&mut stage).is_err() {
                stage.present = false;
                return Err(FileFailure::Published(
                    "download completed and was published; keep the completed file and do not retry: download was published; remove the extra .vngcloud-object-* temporary link from the destination directory",
                ));
            }
        }
        const DIR_UNSYNCED: FileFailure = FileFailure::Published(
            "download completed and was published; keep the completed file and do not retry: download was published; destination directory sync failed",
        );
        drop(stage);
        let dir = Arc::try_unwrap(self.dir).map_err(|_| DIR_UNSYNCED)?;
        let synced = rustix::fs::fsync(&dir);
        let closed = nix::unistd::close(dir);
        synced.map_err(|_| DIR_UNSYNCED)?;
        closed.map_err(|_| DIR_UNSYNCED)
    }
}

pub(crate) struct Stage {
    dir: Arc<OwnedFd>,
    name: String,
    present: bool,
}

impl Stage {
    fn create(dir: Arc<OwnedFd>) -> io::Result<(File, Self)> {
        let nonce = getrandom::u64().map_err(|_| io::ErrorKind::Other)?;
        let name = format!(".vngcloud-object-{nonce:016x}");
        let fd = openat(
            &dir,
            &name,
            OFlags::RDWR | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            PRIVATE,
        )?;
        let stage = Self {
            dir,
            name,
            present: true,
        };
        fchmod(&fd, PRIVATE)?;
        Ok((File::from(fd), stage))
    }

    fn remove(&mut self) -> io::Result<()> {
        unlinkat(&self.dir, &self.name, AtFlags::empty())?;
        self.present = false;
        Ok(())
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        if self.present {
            let _ = self.remove();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Temporary(std::path::PathBuf);
    impl Temporary {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "object-publication-{:016x}",
                getrandom::u64().unwrap()
            ));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for Temporary {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn create_only_publication_does_not_clobber_a_racing_file() {
        let dir = Temporary::new();
        let name = dir.0.join("download");
        let target = Destination::check(&name, false).ok().unwrap();
        let (mut file, stage) = target.stage().unwrap();
        file.write_all(b"staged").unwrap();
        close(file).unwrap();
        std::fs::write(&name, "racing").unwrap();
        let (ctx, _) = RequestContext::new();
        assert!(matches!(
            target.publish(stage, &ctx, &greennode_sdk::SystemClock),
            Err(FileFailure::Io)
        ));
        assert!(std::fs::read_to_string(name).is_ok_and(|text| text == "racing"));
        assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 1);
    }

    #[test]
    fn post_publish_unlink_failure_keeps_download_and_names_cleanup() {
        let dir = Temporary::new();
        let name = dir.0.join("download");
        let target = Destination::check(&name, false).ok().unwrap();
        let (mut file, stage) = target.stage().unwrap();
        file.write_all(b"complete").unwrap();
        close(file).unwrap();
        let (ctx, _) = RequestContext::new();
        let error = target.publish_with(stage, &ctx, &greennode_sdk::SystemClock, |_| {
            Err(io::ErrorKind::PermissionDenied.into())
        });
        assert!(
            matches!(error, Err(FileFailure::Published(message)) if message.contains("remove the extra .vngcloud-object-"))
        );
        assert!(std::fs::read_to_string(name).is_ok_and(|text| text == "complete"));
        assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 2);
    }

    #[test]
    fn file_operations_keep_injected_deadline_cause() {
        let dir = Temporary::new();
        let name = dir.0.join("download");
        let target = Destination::check(&name, false).ok().unwrap();
        let (file, stage) = target.stage().unwrap();
        close(file).unwrap();
        let clock = greennode_sdk::TestClock::new(greennode_sdk::SystemClock.utc_now());
        let (ctx, _) = RequestContext::new();
        let duration = std::time::Duration::from_secs(30);
        let ctx = ctx.child_with_deadline(clock.monotonic_now() + duration);
        clock.advance(duration);
        assert!(matches!(
            target.publish(stage, &ctx, &clock),
            Err(FileFailure::Context(
                greennode_sdk::ContextEnd::DeadlineExceeded
            ))
        ));
        let name = dir.0.join("source");
        std::fs::write(&name, "source").unwrap();
        let file = open_regular(&name, false).unwrap();
        assert!(matches!(
            Snapshot::create(&ctx, &clock, file, &dir.0),
            Err(FileFailure::Context(
                greennode_sdk::ContextEnd::DeadlineExceeded
            ))
        ));
    }
}
