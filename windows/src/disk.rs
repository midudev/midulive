use std::{
    fs::File,
    io,
    os::windows::{ffi::OsStrExt, io::AsRawHandle},
    path::Path,
};
use windows::{
    Win32::{Foundation::HANDLE, Storage::FileSystem::*},
    core::PCWSTR,
};

pub fn free_bytes(dir: &Path) -> io::Result<u64> {
    let path: Vec<_> = dir.as_os_str().encode_wide().chain([0]).collect();
    let mut available = 0;
    unsafe { GetDiskFreeSpaceExW(PCWSTR(path.as_ptr()), Some(&mut available), None, None)? };
    Ok(available)
}

pub fn check_output(file: &File) -> io::Result<()> {
    let mut info = FILE_STANDARD_INFO::default();
    unsafe {
        GetFileInformationByHandleEx(
            HANDLE(file.as_raw_handle()),
            FileStandardInfo,
            (&raw mut info).cast(),
            size_of_val(&info) as u32,
        )?;
    }
    if info.DeletePending {
        return Err(io::Error::other(crate::i18n::tr(
            "Se ha eliminado el archivo de grabación",
            "The recording file was deleted",
        )));
    }
    Ok(())
}
