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
    if cfg!(any(target_os = "linux", target_os = "android")) {
        // Linux UAPI asm/fcntl.h overrides these two asm-generic flags independently.
        let nofollow = if cfg!(any(
            target_arch = "arm",
            target_arch = "aarch64",
            target_arch = "m68k",
            target_arch = "powerpc",
            target_arch = "powerpc64",
        )) {
            1 << 15
        } else {
            1 << 17
        };
        let nonblock = if cfg!(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_arch = "mips32r6",
            target_arch = "mips64r6",
        )) {
            1 << 7
        } else if cfg!(any(target_arch = "sparc", target_arch = "sparc64")) {
            1 << 14
        } else {
            1 << 11
        };
        Some(nofollow | nonblock)
    } else if cfg!(any(
        target_vendor = "apple",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly",
    )) {
        Some(0x0100 | 0x0004)
    } else {
        None
    }
}

impl Loader for FolderLoader {
    fn load(&mut self, module: &ModuleName) -> Option<Vec<u8>> {
        self.read(module).ok().flatten()
    }
}

#[cfg(all(
    test,
    target_os = "linux",
    any(
        target_arch = "arm",
        target_arch = "aarch64",
        target_arch = "powerpc",
        target_arch = "powerpc64"
    )
))]
#[test]
fn leaf_flags_match_linux_arm_and_powerpc_uapi() {
    assert_eq!(unix_open_flags(), Some(0o100000 | 0o4000));
}
