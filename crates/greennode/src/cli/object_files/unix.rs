use std::{
    ffi::OsString,
    fs::File,
    io::{self, Read, Seek, Write},
    os::fd::OwnedFd,
    path::Path,
    sync::Arc,
};

use greennode_sdk::{RequestContext, storage::MAX_PUT_OBJECT_SIZE};
use rustix::{
    fs::{
        AtFlags, FileType, Mode, OFlags, fchmod, fstat, linkat, open, openat, renameat, statat,
        unlinkat,
    },
    io::Errno,
    process::geteuid,
};

use super::{LocalError, context_check};

const BASE: OFlags = OFlags::RDONLY
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC)
    .union(OFlags::NONBLOCK);
const PRIVATE: Mode = Mode::RUSR.union(Mode::WUSR);

pub(super) fn open_regular(path: &Path, private: bool) -> io::Result<File> {
    let fd = open(path, BASE, Mode::empty())?;
    let stat = fstat(&fd)?;
    if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile
        || (private && (stat.st_uid != geteuid().as_raw() || stat.st_mode & 0o7777 != 0o600))
    {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(File::from(fd))
}

pub(crate) struct Snapshot {
    pub(crate) file: File,
    pub(crate) size: i64,
}

impl Snapshot {
    pub(crate) fn create(ctx: &RequestContext, source: File, temp_dir: &Path) -> io::Result<Self> {
        context_check(ctx)?;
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
            context_check(ctx)?;
            let count = source.read(&mut buffer)?;
            context_check(ctx)?;
            if count == 0 {
                break;
            }
            size += count as i64;
            if size > MAX_PUT_OBJECT_SIZE {
                return Err(io::ErrorKind::InvalidData.into());
            }
            file.write_all(&buffer[..count])?;
        }
        file.sync_all()?;
        file.rewind()?;
        context_check(ctx)?;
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
        &self,
        mut stage: Stage,
        ctx: &RequestContext,
    ) -> Result<(), &'static str> {
        const FAILED: &str = "could not complete object download";
        context_check(ctx).map_err(|_| FAILED)?;
        if self.replace {
            self.check_entry().map_err(|_| FAILED)?;
            context_check(ctx).map_err(|_| FAILED)?;
            renameat(&self.dir, &stage.name, &self.dir, &self.name).map_err(|_| FAILED)?;
            stage.present = false;
        } else {
            linkat(
                &self.dir,
                &stage.name,
                &self.dir,
                &self.name,
                AtFlags::empty(),
            )
            .map_err(|_| FAILED)?;
            if stage.remove().is_err() {
                stage.present = false;
                return Err(
                    "download completed and was published; keep the completed file and do not retry: download was published; remove the extra .vngcloud-object-* temporary link from the destination directory",
                );
            }
        }
        rustix::fs::fsync(&self.dir).map_err(|_| "download completed and was published; keep the completed file and do not retry: download was published; destination directory sync failed")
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
