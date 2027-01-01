//! One generic Windows credential per destination. Keep the ingest URL and
//! key together so changing the host never silently redirects a saved key.
use crate::i18n::tr;
use anyhow::{Context, Result, ensure};
use windows::{
    Win32::{Foundation::ERROR_NOT_FOUND, Security::Credentials::*},
    core::{HSTRING, PWSTR},
};
use zeroize::Zeroizing;

fn name(slot: usize) -> String {
    format!("Midulive/WindowsBeta/Destination/{}", slot + 1)
}

pub fn read(slot: usize) -> Result<Option<(String, String)>> {
    unsafe {
        let mut ptr = std::ptr::null_mut();
        if let Err(e) = CredReadW(&HSTRING::from(name(slot)), CRED_TYPE_GENERIC, None, &mut ptr) {
            if e.code() == ERROR_NOT_FOUND.to_hresult() {
                return Ok(None);
            }
            return Err(e.into());
        }
        let cred = &*ptr;
        let blob = if cred.CredentialBlobSize == 0 {
            Vec::new()
        } else {
            std::slice::from_raw_parts(cred.CredentialBlob, cred.CredentialBlobSize as usize).to_vec()
        };
        CredFree(ptr.cast());
        let blob = Zeroizing::new(blob);
        let data = std::str::from_utf8(&blob)?;
        let (host, key) = data.split_once('\0').context("Invalid saved destination")?;
        crate::endpoint::validate(host, key)?;
        Ok(Some((host.to_owned(), key.to_owned())))
    }
}
pub fn save(slot: usize, server: &str, key: &str) -> Result<()> {
    let name = name(slot);
    unsafe {
        if key.is_empty() {
            if let Err(e) = CredDeleteW(&HSTRING::from(name), CRED_TYPE_GENERIC, None)
                && e.code() != ERROR_NOT_FOUND.to_hresult()
            {
                return Err(e.into());
            }
            return Ok(());
        }
        let mut target: Vec<_> = name.encode_utf16().chain([0]).collect();
        crate::endpoint::validate(server, key)?;
        let mut data = Zeroizing::new(format!("{server}\0{key}").into_bytes());
        ensure!(
            data.len() <= CRED_MAX_CREDENTIAL_BLOB_SIZE as usize,
            "{}",
            tr("Clave demasiado larga", "Stream key too long")
        );
        let cred = CREDENTIALW {
            Type: CRED_TYPE_GENERIC,
            TargetName: PWSTR(target.as_mut_ptr()),
            CredentialBlob: data.as_mut_ptr(),
            CredentialBlobSize: data.len() as u32,
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            ..Default::default()
        };
        CredWriteW(&cred, 0)?;
        Ok(())
    }
}
