use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{self, Write};
use std::path::{Component, Path};

#[cfg(unix)]
use rustix::fs::{
    AtFlags, CWD, Dir, FileType, Mode, OFlags, fstat, mkdirat, openat, renameat, statat, unlinkat,
};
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
                if stat.st_nlink != 1 {
                    return Err(io::ErrorKind::InvalidInput.into());
                }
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
                self.read(&name)?;
                pages.push(name);
            }
        }
        Ok(pages)
    }

    pub(super) fn write(&self, name: &str, contents: &str, aliases: &[OsString]) -> io::Result<()> {
        let nonce = getrandom::u64().map_err(|_| io::ErrorKind::Other)?;
        let temporary = format!(".greennode-wiki-{nonce:016x}");
        let mut file = self.create_page(&temporary)?;
        let result = (|| {
            file.write_all(contents.as_bytes())?;
            drop(file);
            for alias in aliases {
                self.remove(alias)?;
            }
            self.replace(&temporary, name)
        })();
        if result.is_err() {
            let _ = self.remove(temporary.as_ref());
        }
        result
    }

    #[cfg(unix)]
    fn create_page(&self, name: &str) -> io::Result<File> {
        Ok(openat(
            &self.fd,
            name,
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR | Mode::RGRP | Mode::ROTH,
        )?
        .into())
    }

    #[cfg(not(unix))]
    fn create_page(&self, name: &str) -> io::Result<File> {
        File::create_new(self.path.join(name))
    }

    fn replace(&self, temporary: &str, name: &str) -> io::Result<()> {
        #[cfg(unix)]
        renameat(&self.fd, temporary, &self.fd, name)?;
        #[cfg(not(unix))]
        std::fs::rename(self.path.join(temporary), self.path.join(name))?;
        Ok(())
    }

    #[cfg(unix)]
    pub(super) fn read(&self, name: &OsStr) -> io::Result<File> {
        let fd = openat(
            &self.fd,
            name,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )?;
        let stat = fstat(&fd)?;
        if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile || stat.st_nlink != 1 {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        Ok(fd.into())
    }

    #[cfg(not(unix))]
    pub(super) fn read(&self, name: &OsStr) -> io::Result<File> {
        let mut options = std::fs::OpenOptions::new();
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.custom_flags(
                windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT,
            );
        }
        let file = options.read(true).open(self.path.join(name))?;
        let metadata = file.metadata()?;
        if !metadata.is_file() || is_link(&metadata) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        #[cfg(windows)]
        if winapi_util::file::information(&file)?.number_of_links() != 1 {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        Ok(file)
    }

    pub(super) fn remove(&self, name: &OsStr) -> io::Result<()> {
        #[cfg(unix)]
        unlinkat(&self.fd, name, AtFlags::empty())?;
        #[cfg(not(unix))]
        std::fs::remove_file(self.path.join(name))?;
        Ok(())
    }
}

fn check_entry(name: &OsStr, link: bool, regular: bool) -> io::Result<bool> {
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
