//! Match MetadataCredential.cs on Windows. GPUI adds a toolkit-specific prefix
//! and expects UTF-8. The installed app already has profile-scoped UTF-16 entries
//! so continue using those entries, including for sign-out and rollback.
use super::*;
use ::windows::{
    Win32::{
        Foundation::ERROR_NOT_FOUND,
        Security::Credentials::{
            CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredDeleteW, CredFree,
            CredReadW, CredWriteW,
        },
    },
    core::{HSTRING, PWSTR},
};

fn former(id: &str) -> Option<String> {
    id.strip_prefix("BlackPearl/TMDB/")
        .map(|hash| format!("Watchroom/TMDB/{hash}"))
}

fn read_entry(name: &str) -> Result<Option<String>> {
    let id = HSTRING::from(name);
    let mut result = std::ptr::null_mut();
    // SAFETY: CredReadW supplies an owned record and blob valid until CredFree.
    unsafe {
        if let Err(e) = CredReadW(&id, CRED_TYPE_GENERIC, None, &mut result) {
            if e.code() == ERROR_NOT_FOUND.to_hresult() {
                return Ok(None);
            }
            return Err(e.into());
        }
        let entry = &*result;
        let size = entry.CredentialBlobSize as usize;
        let decoded = if size == 0 {
            Ok(String::new())
        } else if entry.CredentialBlob.is_null() || !size.is_multiple_of(2) {
            Err(anyhow!("Invalid BlackPearl account entry."))
        } else {
            let bytes = std::slice::from_raw_parts(entry.CredentialBlob, size);
            let units = bytes
                .chunks_exact(2)
                .map(|b| u16::from_le_bytes([b[0], b[1]]))
                .collect::<Vec<_>>();
            String::from_utf16(&units).map_err(anyhow::Error::from)
        };
        CredFree(result.cast());
        decoded.map(Some)
    }
}

pub(super) fn load(id: &str) -> Result<Option<String>> {
    let value = read_entry(id)?;
    if value.is_none()
        && let Some(old) = former(id)
    {
        return read_entry(&old);
    }
    Ok(value)
}

fn clear(name: &str) -> Result<()> {
    // SAFETY: only the caller's BlackPearl profile-specific generic entry.
    if let Err(e) = unsafe { CredDeleteW(&HSTRING::from(name), CRED_TYPE_GENERIC, None) }
        && e.code() != ERROR_NOT_FOUND.to_hresult()
    {
        return Err(e.into());
    }
    Ok(())
}

pub(super) fn save(id: &str, payload: Option<Vec<u8>>) -> Result<()> {
    if let Some(bytes) = payload {
        let mut blob = std::str::from_utf8(&bytes)?
            .encode_utf16()
            .collect::<Vec<_>>();
        ensure!(
            blob.len() <= 1280,
            "This value exceeds the Windows account storage limit."
        );
        let mut name = id.encode_utf16().chain(Some(0)).collect::<Vec<_>>();
        let mut user = "BlackPearl"
            .encode_utf16()
            .chain(Some(0))
            .collect::<Vec<_>>();
        let entry = CREDENTIALW {
            Type: CRED_TYPE_GENERIC,
            TargetName: PWSTR(name.as_mut_ptr()),
            UserName: PWSTR(user.as_mut_ptr()),
            CredentialBlob: blob.as_mut_ptr().cast(),
            CredentialBlobSize: (blob.len() * 2) as u32,
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            ..Default::default()
        };
        // SAFETY: terminated strings and the counted UTF-16 data outlive the call.
        unsafe {
            CredWriteW(&entry, 0)?;
        }
    } else {
        clear(id)?;
    }
    if let Some(old) = former(id) {
        clear(&old)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_key_matches_the_previous_windows_app() {
        let path = Path::new(r"C:\Users\Test\AppData\Local\BlackPearl");
        let hash = format!(
            "{:X}",
            Sha256::digest(br"C:\USERS\TEST\APPDATA\LOCAL\BLACKPEARL")
        );
        let id = target(path, "TMDB");
        assert_eq!(id, format!("BlackPearl/TMDB/{hash}"));
        assert_eq!(former(&id).unwrap(), format!("Watchroom/TMDB/{hash}"));
        assert!(former(&target(path, "OpenSubtitles")).is_none());
    }
}
