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

struct Credential(*mut CREDENTIALW);
impl Drop for Credential {
    fn drop(&mut self) {
        unsafe {
            if !self.0.is_null() {
                let cred = &*self.0;
                if !cred.CredentialBlob.is_null()
                    && (1..=CRED_MAX_CREDENTIAL_BLOB_SIZE).contains(&cred.CredentialBlobSize)
                {
                    let blob =
                        std::slice::from_raw_parts_mut(cred.CredentialBlob, cred.CredentialBlobSize as usize);
                    zeroize::Zeroize::zeroize(blob);
                }
                CredFree(self.0.cast());
            }
        }
    }
}

fn decode(blob: &[u8]) -> Result<(Zeroizing<String>, Zeroizing<String>)> {
    let data = std::str::from_utf8(blob)?;
    let (host, key) = data.split_once('\0').context("Invalid saved destination")?;
    crate::endpoint::validate(host, key)?;
    Ok((Zeroizing::new(host.to_owned()), Zeroizing::new(key.to_owned())))
}

pub fn read(slot: usize) -> Result<Option<(Zeroizing<String>, Zeroizing<String>)>> {
    unsafe {
        let mut ptr = std::ptr::null_mut();
        if let Err(e) = CredReadW(&HSTRING::from(name(slot)), CRED_TYPE_GENERIC, None, &mut ptr) {
            if e.code() == ERROR_NOT_FOUND.to_hresult() {
                return Ok(None);
            }
            return Err(e.into());
        }
        ensure!(!ptr.is_null(), "Missing saved destination");
        let allocation = Credential(ptr);
        let cred = &*allocation.0;
        ensure!(
            !cred.CredentialBlob.is_null()
                && (1..=CRED_MAX_CREDENTIAL_BLOB_SIZE).contains(&cred.CredentialBlobSize),
            "Invalid saved destination"
        );
        // CredRead owns both pointers in one allocation. Parse in place and
        // free the complete credential on every return path, including errors.
        let blob = std::slice::from_raw_parts(cred.CredentialBlob, cred.CredentialBlobSize as usize);
        decode(blob).map(Some)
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
        let len = server.len() + 1 + key.len();
        ensure!(
            len <= CRED_MAX_CREDENTIAL_BLOB_SIZE as usize,
            "{}",
            tr("Clave demasiado larga", "Stream key too long")
        );
        let mut data = Zeroizing::new(Vec::with_capacity(len));
        data.extend_from_slice(server.as_bytes());
        data.push(0);
        data.extend_from_slice(key.as_bytes());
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

#[test]
fn malformed_saved_destinations_are_rejected_without_using_the_credential_store() -> Result<()> {
    let server = "rtmps://example.com/app";
    let (saved, key) = decode(b"rtmps://example.com/app\0fixture")?;
    assert_eq!(saved.as_str(), server);
    assert_eq!(key.as_str(), "fixture");
    for data in [
        b"fixture".as_slice(),
        b"rtmps://example.com/app\0fixture\0extra",
        b"rtmps://user@example.com/app\0fixture",
        b"rtmps://example.com/app\0fixture\xff",
    ] {
        let error = decode(data).unwrap_err();
        assert!(!format!("{error:#}").contains("fixture"));
    }
    Ok(())
}
