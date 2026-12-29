//! Protect the object being verified until the exact handle is renamed or
//! marked for deletion. Ordinary path-based verify-then-rename/remove would
//! re-resolve the filename between those operations.
use super::*;
use std::{
    mem::{offset_of, size_of},
    os::windows::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    },
};
use windows_sys::Win32::{
    Foundation::GENERIC_READ,
    Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, DELETE, FILE_ATTRIBUTE_REPARSE_POINT, FILE_DISPOSITION_INFO,
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
        FILE_RENAME_INFO, FILE_SHARE_READ, FILE_SHARE_WRITE, FileDispositionInfo, FileRenameInfo,
        GetFileInformationByHandle, SetFileInformationByHandle,
    },
};

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Identity(u32, u32, u32, u32, u32);

pub(super) fn identity(file: &File) -> Result<Identity> {
    let mut i = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the file outlives the call and i is a correctly sized writable record.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut i) } == 0 {
        return Err(io::Error::last_os_error().into());
    }
    Ok(Identity(
        i.dwVolumeSerialNumber,
        i.nFileIndexHigh,
        i.nFileIndexLow,
        i.ftCreationTime.dwHighDateTime,
        i.ftCreationTime.dwLowDateTime,
    ))
}

/// Pin the real directory ancestry against rename/removal while committing.
/// Count depends on directory depth, never on the number of selected mods.
pub(super) fn pin_dirs(path: &Path) -> Result<Vec<File>> {
    let path = std::path::absolute(path)?;
    root_check(&path)?;
    let mut chain: Vec<_> = path.ancestors().collect();
    chain.reverse();
    chain.into_iter().map(pin_dir).collect()
}

pub(super) fn pin_dir(path: &Path) -> Result<File> {
    let dir = OpenOptions::new()
        .read(true)
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)?;
    let meta = dir.metadata()?;
    ensure!(
        meta.is_dir() && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
        "Invalid modpack directory"
    );
    Ok(dir)
}

pub(super) fn open_source(path: &Path) -> Result<File> {
    open_file(path, GENERIC_READ)
}
pub(super) fn open_regular(path: &Path) -> Result<File> {
    open_file(path, GENERIC_READ | DELETE)
}
fn open_file(path: &Path, access: u32) -> Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .access_mode(access)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let m = file.metadata()?;
    ensure!(
        m.is_file() && m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
        "Invalid local mod file"
    );
    Ok(file)
}

pub(super) fn publish(file: &File, _: &Path, dest: &Path) -> Result<()> {
    let dest = std::path::absolute(dest)?;
    let name: Vec<u16> = dest.as_os_str().encode_wide().collect();
    let bytes = name
        .len()
        .checked_mul(size_of::<u16>())
        .context("Mod path too long")?;
    let size = offset_of!(FILE_RENAME_INFO, FileName)
        .checked_add(bytes)
        .context("Mod path too long")?
        .max(size_of::<FILE_RENAME_INFO>());
    let len = u32::try_from(size)?;
    // Aligned, zeroed storage for the structure and its trailing UTF-16 path.
    // ReplaceIfExists remains FALSE, RootDirectory remains NULL (absolute path).
    let mut words = vec![0usize; size.div_ceil(size_of::<usize>())];
    let info = words.as_mut_ptr().cast::<FILE_RENAME_INFO>();
    // SAFETY: storage is pointer-aligned and sized for both header and name;
    // all pointers are valid for this synchronous call and do not escape.
    let ok = unsafe {
        (*info).FileNameLength = bytes as u32;
        let dst = (&raw mut (*info).FileName).cast::<u16>();
        std::ptr::copy_nonoverlapping(name.as_ptr(), dst, name.len());
        SetFileInformationByHandle(file.as_raw_handle(), FileRenameInfo, info.cast(), len)
    };
    if ok == 0 {
        return Err(io::Error::last_os_error().into());
    }
    Ok(())
}

pub(super) fn unlink(file: &File, _: &Path) -> Result<()> {
    let info = FILE_DISPOSITION_INFO { DeleteFile: true };
    // SAFETY: valid borrowed handle and a correctly sized, initialized record.
    if unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileDispositionInfo,
            (&raw const info).cast(),
            size_of::<FILE_DISPOSITION_INFO>() as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error().into());
    }
    Ok(())
}
