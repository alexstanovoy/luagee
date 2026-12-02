//! The folder loader (feature `fs`): the only part of the library that touches the host's files.

use crate::{Loader, ModuleName};

/// Modules as `<root>/<name>.lua` files, never outside the root: a symlink anywhere below the root, a file that is
/// not a regular one, or one larger than the bound, is not found. (Feature `fs`.)
#[derive(Clone, Debug)]
pub struct FolderLoader {
    root: std::path::PathBuf,
    max_bytes: u64,
}

impl FolderLoader {
    /// A loader reading below `root` (which must exist), files of at most `max_bytes`.
    pub fn new(root: &std::path::Path, max_bytes: u64) -> std::io::Result<FolderLoader> {
        Ok(FolderLoader {
            root: root.canonicalize()?,
            max_bytes,
        })
    }

    fn read(&self, module: &ModuleName) -> std::io::Result<Option<Vec<u8>>> {
        use std::io::Read as _;
        let mut path = self.root.clone();
        let file = module.file();
        let parts: Vec<&str> = file.split('/').collect();
        for (i, part) in parts.iter().enumerate() {
            path.push(part);
            let kind = std::fs::symlink_metadata(&path)?.file_type();
            let last = i + 1 == parts.len();
            // Every component must be what it says, never a link that could lead out of the root.
            if kind.is_symlink() || (last && !kind.is_file()) || (!last && !kind.is_dir()) {
                return Ok(None);
            }
        }
        let opened = open_leaf(&path)?;
        if !opened.metadata()?.is_file() || !path.canonicalize()?.starts_with(&self.root) {
            return Ok(None);
        }
        let mut bytes = Vec::new();
        opened
            .take(self.max_bytes.saturating_add(1))
            .read_to_end(&mut bytes)?;
        Ok((bytes.len() as u64 <= self.max_bytes).then_some(bytes))
    }
}

/// Opens a leaf module file for reading; on Unix adds `O_NOFOLLOW | O_NONBLOCK` so a TOCTOU swap to a
/// symlink fails with `ELOOP` and a swap to a FIFO never blocks waiting for a writer.
fn open_leaf(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    if let Some(flags) = unix_open_flags() {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(flags);
    }
    options.open(path)
}

#[cfg(unix)]
fn unix_open_flags() -> Option<i32> {
    #[cfg(all(
        target_os = "linux",
        any(
            target_arch = "x86",
            target_arch = "x86_64",
            target_arch = "riscv32",
            target_arch = "riscv64",
            target_arch = "s390x",
            target_arch = "loongarch64"
        )
    ))]
    {
        // O_NOFOLLOW (0o400000) | O_NONBLOCK (0o4000)
        Some(0x20000 | 0x0800)
    }
    #[cfg(all(
        target_os = "linux",
        any(
            target_arch = "arm",
            target_arch = "aarch64",
            target_arch = "powerpc",
            target_arch = "powerpc64"
        )
    ))]
    {
        // O_NOFOLLOW (0o100000) | O_NONBLOCK (0o4000)
        Some(0x10000 | 0x0800)
    }
    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    ))]
    {
        // O_NOFOLLOW (0x0100) | O_NONBLOCK (0x0004)
        Some(0x0100 | 0x0004)
    }
    #[cfg(not(any(
        all(
            target_os = "linux",
            any(
                target_arch = "x86",
                target_arch = "x86_64",
                target_arch = "riscv32",
                target_arch = "riscv64",
                target_arch = "s390x",
                target_arch = "loongarch64",
                target_arch = "arm",
                target_arch = "aarch64",
                target_arch = "powerpc",
                target_arch = "powerpc64"
            )
        ),
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    )))]
    {
        None
    }
}

impl Loader for FolderLoader {
    fn load(&mut self, module: &ModuleName) -> Option<Vec<u8>> {
        self.read(module).ok().flatten()
    }
}
