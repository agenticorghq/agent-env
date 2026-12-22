//! The few file and process operations that differ between Unix and Windows.
//!
//! On Unix this re-exports the standard extension traits. On Windows it offers the same names, so
//! callers need no conditional code. Windows has no Unix permission bits: files read as `0o644`,
//! requested modes are ignored, and comparisons that involve the executable bit must go through
//! [`HAS_MODES`].

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

pub const HAS_MODES: bool = cfg!(unix);
pub const PATH_LIST_SEPARATOR: char = if cfg!(windows) { ';' } else { ':' };

#[cfg(unix)]
pub use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt, symlink};
#[cfg(unix)]
pub use std::os::unix::process::ExitStatusExt;

#[cfg(windows)]
pub use windows::*;

/// Resolves a path without the `\\?\` prefix that Windows adds, because Git, `cmd.exe` and the
/// coding agents do not accept it.
pub fn canonicalize(path: impl AsRef<Path>) -> io::Result<PathBuf> {
    let full = fs::canonicalize(path)?;
    #[cfg(windows)]
    if let Some(plain) = full
        .to_str()
        .and_then(|s| s.strip_prefix(r"\\?\"))
        .filter(|s| !s.starts_with("UNC"))
    {
        return Ok(PathBuf::from(plain));
    }
    Ok(full)
}

/// Link target as stored in locks and journals, always with `/` separators.
pub fn link_target(path: &Path) -> io::Result<String> {
    let target = fs::read_link(path)?.to_string_lossy().into_owned();
    Ok(if cfg!(windows) {
        target.replace('\\', "/")
    } else {
        target
    })
}

/// Removes a file or a link, but never a real directory.
pub fn remove_file_or_link(path: &Path) -> io::Result<()> {
    #[cfg(windows)]
    if is_directory_link(path) {
        return fs::remove_dir(path);
    }
    fs::remove_file(path)
}

/// Renames over an existing file or link. Windows cannot replace a directory link in one step.
pub fn rename_over(from: &Path, to: &Path) -> io::Result<()> {
    #[cfg(windows)]
    if is_directory_link(to) {
        fs::remove_dir(to)?;
    }
    fs::rename(from, to)
}

/// Git for Windows checks text files out with CRLF by default, while locks describe LF content.
/// Returns the text with LF on Windows; binary files and other systems are left alone.
pub fn normalize_checkout(bytes: Vec<u8>) -> Vec<u8> {
    if !cfg!(windows) {
        return bytes;
    }
    match String::from_utf8(bytes) {
        Ok(text) if text.contains("\r\n") && !text.contains('\0') => {
            text.replace("\r\n", "\n").into_bytes()
        }
        Ok(text) => text.into_bytes(),
        Err(e) => e.into_bytes(),
    }
}

/// Sets the permission bits of an open file, where the system has them.
pub fn set_mode(file: &fs::File, mode: u32) -> io::Result<()> {
    #[cfg(unix)]
    file.set_permissions(fs::Permissions::from_mode(mode))?;
    #[cfg(windows)]
    let _ = (file, mode);
    Ok(())
}

/// Whether a process is running, or `None` where that cannot be told.
pub fn pid_alive(pid: i32) -> Option<bool> {
    #[cfg(unix)]
    {
        unsafe extern "C" {
            fn kill(pid: i32, sig: i32) -> i32;
        }
        if pid <= 0 {
            return Some(false);
        }
        // SAFETY: kill(pid, 0) only probes process existence without sending a signal.
        let rc = unsafe { kill(pid, 0) };
        Some(rc == 0 || io::Error::last_os_error().raw_os_error() == Some(1)) // EPERM
    }
    #[cfg(windows)]
    {
        let _ = pid;
        None
    }
}

#[cfg(windows)]
mod windows {
    use std::fs::{self, DirBuilder, OpenOptions, Permissions};
    use std::io;
    use std::os::windows::fs::{FileTypeExt, symlink_dir, symlink_file};
    use std::path::Path;
    use std::process::ExitStatus;

    const ERROR_PRIVILEGE_NOT_HELD: i32 = 1314;

    pub trait PermissionsExt {
        fn mode(&self) -> u32;
    }

    impl PermissionsExt for Permissions {
        fn mode(&self) -> u32 {
            0o644
        }
    }

    pub trait OpenOptionsExt {
        fn mode(&mut self, mode: u32) -> &mut Self;
    }

    impl OpenOptionsExt for OpenOptions {
        fn mode(&mut self, _mode: u32) -> &mut Self {
            self
        }
    }

    pub trait DirBuilderExt {
        fn mode(&mut self, mode: u32) -> &mut Self;
    }

    impl DirBuilderExt for DirBuilder {
        fn mode(&mut self, _mode: u32) -> &mut Self {
            self
        }
    }

    pub trait ExitStatusExt {
        fn signal(&self) -> Option<i32>;
    }

    impl ExitStatusExt for ExitStatus {
        fn signal(&self) -> Option<i32> {
            None
        }
    }

    pub(super) fn is_directory_link(path: &Path) -> bool {
        fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink_dir())
    }

    pub fn symlink(target: impl AsRef<Path>, link: impl AsRef<Path>) -> io::Result<()> {
        let link = link.as_ref();
        // Windows does not follow link targets written with `/`.
        let target = target.as_ref().to_string_lossy().replace('/', "\\");
        let resolved = link.parent().unwrap_or(Path::new("")).join(&target);
        let result = if resolved.is_file() {
            symlink_file(&target, link)
        } else {
            symlink_dir(&target, link)
        };
        result.map_err(|e| {
            if e.raw_os_error() == Some(ERROR_PRIVILEGE_NOT_HELD) {
                io::Error::new(
                    e.kind(),
                    "Windows refused to create a symbolic link; turn on Developer Mode in Windows settings and try again",
                )
            } else {
                e
            }
        })
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn directory_links_can_be_created_replaced_and_removed() {
        let tmp = tempfile::tempdir().unwrap();
        for dir in ["a", "b", "links"] {
            fs::create_dir(tmp.path().join(dir)).unwrap();
        }
        fs::write(tmp.path().join("b/file"), "b").unwrap();
        let link = tmp.path().join("links/skill");
        symlink("../a", &link).unwrap();
        assert_eq!(link_target(&link).unwrap(), "../a");

        let next = tmp.path().join("links/next");
        symlink("../b", &next).unwrap();
        rename_over(&next, &link).unwrap();
        assert_eq!(fs::read_to_string(link.join("file")).unwrap(), "b");

        remove_file_or_link(&link).unwrap();
        assert!(fs::symlink_metadata(&link).is_err());
        assert!(tmp.path().join("b/file").is_file());
    }

    #[test]
    fn checkouts_are_compared_with_lf_unless_binary() {
        assert_eq!(normalize_checkout(b"a\r\nb\r\n".to_vec()), b"a\nb\n");
        for binary in [&b"\0\r\n"[..], &b"\xff\r\n"[..]] {
            assert_eq!(normalize_checkout(binary.to_vec()), binary);
        }
    }

    #[test]
    fn canonical_paths_have_no_verbatim_prefix() {
        let path = canonicalize(std::env::temp_dir()).unwrap();
        assert!(!path.to_string_lossy().starts_with(r"\\?\"));
    }
}
