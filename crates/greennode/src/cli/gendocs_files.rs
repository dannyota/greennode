use std::ffi::OsString;
use std::fs::File;
use std::io::{self, Write};
use std::path::{Component, Path};

#[cfg(unix)]
use rustix::fs::{AtFlags, CWD, Dir, FileType, Mode, OFlags, mkdirat, openat, statat, unlinkat};
#[cfg(unix)]
use rustix::io::Errno;

pub(super) struct Directory {
    #[cfg(unix)]
    fd: rustix::fd::OwnedFd,
    #[cfg(not(unix))]
    path: std::path::PathBuf,
}

impl Directory {
    #[cfg(unix)]
    pub(super) fn create(path: &Path) -> io::Result<Self> {
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let mut fd = openat(
            CWD,
            if path.is_absolute() { "/" } else { "." },
            flags,
            Mode::empty(),
        )?;
        for component in path.components() {
            if matches!(component, Component::RootDir | Component::CurDir) {
                continue;
            }
            let name = component.as_os_str();
            fd = match openat(&fd, name, flags, Mode::empty()) {
                Err(Errno::NOENT) => {
                    match mkdirat(
                        &fd,
                        name,
                        Mode::RUSR
                            | Mode::WUSR
                            | Mode::XUSR
                            | Mode::RGRP
                            | Mode::XGRP
                            | Mode::ROTH
                            | Mode::XOTH,
                    ) {
                        Ok(()) | Err(Errno::EXIST) => {}
                        Err(error) => return Err(error.into()),
                    }
                    openat(&fd, name, flags, Mode::empty())?
                }
                result => result?,
            };
        }
        Ok(Self { fd })
    }

    #[cfg(not(unix))]
    pub(super) fn create(path: &Path) -> io::Result<Self> {
        let mut current = std::path::PathBuf::new();
        for component in path.components() {
            current.push(component);
            if matches!(component, Component::Prefix(_)) {
                continue;
            }
            match std::fs::symlink_metadata(&current) {
                Ok(metadata) if metadata.is_dir() && !is_link(&metadata) => {}
                Ok(_) => return Err(io::ErrorKind::InvalidInput.into()),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    std::fs::create_dir(&current)?;
                }
                Err(error) => return Err(error),
            }
        }
        if current.as_os_str().is_empty() {
            current.push(".");
        }
        Ok(Self { path: current })
    }

    #[cfg(unix)]
    pub(super) fn pages(&self) -> io::Result<Vec<OsString>> {
        use std::os::unix::ffi::OsStringExt;

        let mut pages = Vec::new();
        for entry in Dir::read_from(&self.fd)? {
            let entry = entry?;
            let name = entry.file_name();
            if matches!(name.to_bytes(), b"." | b"..") {
                continue;
            }
            let stat = statat(&self.fd, name, AtFlags::SYMLINK_NOFOLLOW)?;
            let kind = FileType::from_raw_mode(stat.st_mode);
            let name = OsString::from_vec(name.to_bytes().to_vec());
            if check_entry(
                &name,
                kind == FileType::Symlink,
                kind == FileType::RegularFile,
            )? {
                pages.push(name);
            }
        }
        Ok(pages)
    }

    #[cfg(not(unix))]
    pub(super) fn pages(&self) -> io::Result<Vec<OsString>> {
        let mut pages = Vec::new();
        for entry in std::fs::read_dir(&self.path)? {
            let entry = entry?;
            let name = entry.file_name();
            let metadata = std::fs::symlink_metadata(entry.path())?;
            if check_entry(&name, is_link(&metadata), metadata.is_file())? {
                pages.push(name);
            }
        }
        Ok(pages)
    }

    pub(super) fn write(&self, name: &str, contents: &str) -> io::Result<()> {
        let mut file = self.open(name.as_ref(), true)?;
        file.set_len(0)?;
        file.write_all(contents.as_bytes())
    }

    pub(super) fn read(&self, name: &std::ffi::OsStr) -> io::Result<File> {
        self.open(name, false)
    }

    #[cfg(unix)]
    fn open(&self, name: &std::ffi::OsStr, write: bool) -> io::Result<File> {
        let access = if write {
            OFlags::WRONLY | OFlags::CREATE
        } else {
            OFlags::RDONLY
        };
        let fd = openat(
            &self.fd,
            name,
            access | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR | Mode::RGRP | Mode::ROTH,
        )?;
        let file = File::from(fd);
        if !file.metadata()?.is_file() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        Ok(file)
    }

    #[cfg(not(unix))]
    fn open(&self, name: &std::ffi::OsStr, write: bool) -> io::Result<File> {
        let mut options = std::fs::OpenOptions::new();
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.custom_flags(
                windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT,
            );
        }
        let file = options
            .read(!write)
            .write(write)
            .create(write)
            .open(self.path.join(name))?;
        let metadata = file.metadata()?;
        if !metadata.is_file() || is_link(&metadata) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        Ok(file)
    }

    pub(super) fn remove(&self, name: &std::ffi::OsStr) -> io::Result<()> {
        #[cfg(unix)]
        unlinkat(&self.fd, name, AtFlags::empty())?;
        #[cfg(not(unix))]
        std::fs::remove_file(self.path.join(name))?;
        Ok(())
    }
}

fn check_entry(name: &std::ffi::OsStr, link: bool, regular: bool) -> io::Result<bool> {
    let page = name.to_str().is_some_and(|name| {
        let name = greennode_sdk::go_case::go_lower(name);
        name == "cli.md" || (name.starts_with("cli-") && name.ends_with(".md"))
    });
    if link || (page && !regular) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(page)
}

#[cfg(not(unix))]
fn is_link(metadata: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    metadata.file_type().is_symlink()
}
