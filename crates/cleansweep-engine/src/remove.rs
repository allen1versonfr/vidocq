//! Removing a duplicate without ever deleting it outright: to the Windows Recycle Bin, or, where there isn't one,
//! into <root>/_duplicates.
//!
//! On a drive without a Recycle Bin (most USB sticks and SD cards, network drives) Windows' "delete to the bin" call
//! deletes for good, silently. So only files on fixed local drives are sent to it.

use crate::scan::TRASH_NAME;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf, Prefix};
use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
use windows_sys::Win32::UI::Shell::{
    SHFileOperationW, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT,
    FOF_WANTNUKEWARNING, FO_DELETE, SHFILEOPSTRUCTW,
};

const DRIVE_FIXED: u32 = 3;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Removed {
    Recycled,
    Moved,
}

/// True when `path` is on a fixed local drive, which has a Recycle Bin.
pub fn can_recycle(path: &Path) -> bool {
    let Ok(p) = std::path::absolute(path) else {
        return false;
    };
    let Some(Component::Prefix(x)) = p.components().next() else {
        return false;
    };
    let Prefix::Disk(d) = x.kind() else {
        return false;
    }; // a network share has none
    unsafe { GetDriveTypeW([d as u16, b':' as u16, b'\\' as u16, 0].as_ptr()) == DRIVE_FIXED }
}

/// True only if Windows reports success and the file is gone from its folder.
fn recycle(path: &Path) -> bool {
    let Ok(p) = std::path::absolute(path) else {
        return false;
    };
    let list: Vec<u16> = p.as_os_str().encode_wide().chain([0, 0]).collect(); // the list of files ends with two nulls
    let mut op: SHFILEOPSTRUCTW = unsafe { std::mem::zeroed() };
    op.wFunc = FO_DELETE;
    op.pFrom = list.as_ptr();
    op.fFlags =
        (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI | FOF_WANTNUKEWARNING)
            as _;
    let r = unsafe { SHFileOperationW(&mut op) };
    r == 0 && op.fAnyOperationsAborted == 0 && !p.exists()
}

/// Remove one duplicate. `use_bin` false always keeps it in _duplicates (the tests, so they never touch the real bin).
pub fn remove_copy(root: &Path, path: &Path, use_bin: bool) -> io::Result<Removed> {
    if use_bin && can_recycle(path) && recycle(path) {
        return Ok(Removed::Recycled);
    }
    move_to_trash(root, path)?;
    Ok(Removed::Moved)
}

/// Move one duplicate into <root>/_duplicates, keeping its relative path. Never replaces a file already there.
pub fn move_to_trash(root: &Path, path: &Path) -> io::Result<PathBuf> {
    let rel = path
        .strip_prefix(root)
        .map_err(|_| io::Error::other("That file isn't in the scanned folder."))?;
    let wanted = root.join(TRASH_NAME).join(rel);
    std::fs::create_dir_all(wanted.parent().unwrap())?;
    let stem = wanted
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let ext = wanted
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    let mut dest = wanted.clone();
    let mut n = 2;
    while dest.exists() {
        dest = wanted.with_file_name(format!("{stem} ({n}){ext}"));
        n += 1;
    }
    std::fs::rename(path, &dest)?; // always the same drive: _duplicates is inside the scanned folder
    Ok(dest)
}
