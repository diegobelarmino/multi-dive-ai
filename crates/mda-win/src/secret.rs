//! Windows Credential Manager backed implementation of [`SecretStore`].
//!
//! Stores the DeepSeek API key and the voice STT provider API key. Values are
//! validated and kept in the OS credential vault; nothing is written to
//! repository or config files and values are never logged by this module.

use mda_platform::{PlatformError, PlatformResult, SecretKind, SecretStore};

const DEEPSEEK_TARGET: &str = "MultiDiveAI/DeepSeekApiKey";
const STT_TARGET: &str = "MultiDiveAI/SttApiKey";
const SECRET_USERNAME: &str = "MultiDive AI";
const MAX_API_KEY_CHARS: usize = 512;
const MIN_API_KEY_CHARS: usize = 8;

/// Validate and normalize an API key before it reaches the OS secret store.
/// Values are trimmed and rejected when empty, too short/long, or containing
/// whitespace/control characters. The returned string is never logged.
pub fn validate_api_key(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Informe a chave da API DeepSeek.".to_string());
    }
    let len = trimmed.chars().count();
    if len < MIN_API_KEY_CHARS {
        return Err(format!(
            "Chave DeepSeek muito curta (mínimo {MIN_API_KEY_CHARS} caracteres)."
        ));
    }
    if len > MAX_API_KEY_CHARS {
        return Err(format!(
            "Chave DeepSeek muito longa (máximo {MAX_API_KEY_CHARS} caracteres)."
        ));
    }
    if trimmed
        .chars()
        .any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return Err(
            "A chave DeepSeek não pode conter espaços ou caracteres de controle.".to_string(),
        );
    }
    Ok(trimmed.to_string())
}

/// Validate and normalize the voice STT provider API key before it reaches the
/// OS secret store. Uses the same bounds as the DeepSeek key (trimmed,
/// 8..=512 chars, no whitespace/control characters); never logged.
pub fn validate_stt_api_key(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Informe a chave da API de voz (STT).".to_string());
    }
    let len = trimmed.chars().count();
    if len < MIN_API_KEY_CHARS {
        return Err(format!(
            "Chave de voz (STT) muito curta (mínimo {MIN_API_KEY_CHARS} caracteres)."
        ));
    }
    if len > MAX_API_KEY_CHARS {
        return Err(format!(
            "Chave de voz (STT) muito longa (máximo {MAX_API_KEY_CHARS} caracteres)."
        ));
    }
    if trimmed
        .chars()
        .any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return Err(
            "A chave de voz (STT) não pode conter espaços ou caracteres de controle.".to_string(),
        );
    }
    Ok(trimmed.to_string())
}

fn target_name(kind: SecretKind) -> PlatformResult<&'static str> {
    match kind {
        SecretKind::DeepSeekApiKey => Ok(DEEPSEEK_TARGET),
        SecretKind::SttApiKey => Ok(STT_TARGET),
        SecretKind::Other => Err(PlatformError::Unsupported(
            "only the DeepSeek and voice STT API keys are stored by WindowsSecretStore".to_string(),
        )),
    }
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::ffi::c_void;
    use windows::core::PCWSTR;
    use windows::Win32::Security::Credentials::{
        CredDeleteW, CredFree, CredReadW, CredWriteW, CREDENTIALW, CRED_PERSIST_LOCAL_MACHINE,
        CRED_TYPE_GENERIC,
    };

    // HRESULT_FROM_WIN32(ERROR_NOT_FOUND = 1168).
    const HRESULT_NOT_FOUND: u32 = 0x8007_0490;

    fn wide(value: &str) -> Vec<u16> {
        value.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub(super) fn get_secret(kind: SecretKind) -> PlatformResult<Option<String>> {
        let target = target_name(kind)?;
        let mut target_w = wide(target);
        let mut credential: *mut CREDENTIALW = std::ptr::null_mut();
        let result = unsafe {
            CredReadW(
                PCWSTR(target_w.as_mut_ptr()),
                CRED_TYPE_GENERIC,
                None,
                &mut credential,
            )
        };
        if let Err(err) = result {
            if err.code().0 as u32 == HRESULT_NOT_FOUND {
                return Ok(None);
            }
            return Err(PlatformError::Secret(format!(
                "CredReadW({target}) failed: {err}"
            )));
        }
        if credential.is_null() {
            return Ok(None);
        }
        let stored = unsafe {
            let entry = &*credential;
            let bytes = if entry.CredentialBlobSize > 0 && !entry.CredentialBlob.is_null() {
                std::slice::from_raw_parts(entry.CredentialBlob, entry.CredentialBlobSize as usize)
                    .to_vec()
            } else {
                Vec::new()
            };
            CredFree(credential as *const c_void);
            bytes
        };
        let value = String::from_utf8(stored).map_err(|_| {
            PlatformError::Secret(format!("stored secret for {target} is not valid UTF-8"))
        })?;
        if value.trim().is_empty() {
            Ok(None)
        } else {
            Ok(Some(value))
        }
    }

    pub(super) fn set_secret(kind: SecretKind, value: &str) -> PlatformResult<()> {
        let target = target_name(kind)?;
        let normalized = match kind {
            SecretKind::SttApiKey => validate_stt_api_key(value),
            _ => validate_api_key(value),
        }
        .map_err(PlatformError::Secret)?;
        let mut target_w = wide(target);
        let mut user_w = wide(SECRET_USERNAME);
        let mut blob = normalized.into_bytes();
        let credential = CREDENTIALW {
            Flags: Default::default(),
            Type: CRED_TYPE_GENERIC,
            TargetName: windows::core::PWSTR(target_w.as_mut_ptr()),
            Comment: windows::core::PWSTR::null(),
            LastWritten: Default::default(),
            CredentialBlobSize: blob.len() as u32,
            CredentialBlob: blob.as_mut_ptr(),
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            AttributeCount: 0,
            Attributes: std::ptr::null_mut(),
            TargetAlias: windows::core::PWSTR::null(),
            UserName: windows::core::PWSTR(user_w.as_mut_ptr()),
        };
        let result = unsafe { CredWriteW(&credential, 0) };
        // Best-effort zeroization of the temporary copy on success and error.
        blob.fill(0);
        result
            .map_err(|err| PlatformError::Secret(format!("CredWriteW({target}) failed: {err}")))?;
        Ok(())
    }

    pub(super) fn delete_secret(kind: SecretKind) -> PlatformResult<()> {
        let target = target_name(kind)?;
        let mut target_w = wide(target);
        match unsafe { CredDeleteW(PCWSTR(target_w.as_mut_ptr()), CRED_TYPE_GENERIC, None) } {
            Ok(()) => Ok(()),
            Err(err) if err.code().0 as u32 == HRESULT_NOT_FOUND => Ok(()),
            Err(err) => Err(PlatformError::Secret(format!(
                "CredDeleteW({target}) failed: {err}"
            ))),
        }
    }
}

/// Credential Manager backed secret store.
#[derive(Debug, Default, Clone, Copy)]
pub struct WindowsSecretStore;

impl SecretStore for WindowsSecretStore {
    fn get(&self, kind: SecretKind) -> PlatformResult<Option<String>> {
        #[cfg(windows)]
        {
            imp::get_secret(kind)
        }
        #[cfg(not(windows))]
        {
            let _ = kind;
            Err(PlatformError::Unsupported(
                "WindowsSecretStore is only available on Windows".to_string(),
            ))
        }
    }

    fn set(&self, kind: SecretKind, value: &str) -> PlatformResult<()> {
        #[cfg(windows)]
        {
            imp::set_secret(kind, value)
        }
        #[cfg(not(windows))]
        {
            let _ = (kind, value);
            Err(PlatformError::Unsupported(
                "WindowsSecretStore is only available on Windows".to_string(),
            ))
        }
    }

    fn delete(&self, kind: SecretKind) -> PlatformResult<()> {
        #[cfg(windows)]
        {
            imp::delete_secret(kind)
        }
        #[cfg(not(windows))]
        {
            let _ = kind;
            Err(PlatformError::Unsupported(
                "WindowsSecretStore is only available on Windows".to_string(),
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_api_keys_and_rejects_bad_values() {
        assert_eq!(
            validate_api_key("  sk-test-1234567890  ").unwrap(),
            "sk-test-1234567890"
        );
        for bad in [
            "",
            "   ",
            "short",
            "sk-has space",
            "sk-has\nnewline",
            "sk-\u{0007}bell",
        ] {
            assert!(
                validate_api_key(bad).is_err(),
                "expected rejection for {bad:?}"
            );
        }
        let long = format!("sk-{}", "a".repeat(MAX_API_KEY_CHARS));
        assert!(validate_api_key(&long).is_err());
    }

    #[test]
    fn only_deepseek_kind_has_a_target_and_others_are_unsupported() {
        assert_eq!(
            target_name(SecretKind::DeepSeekApiKey).unwrap(),
            "MultiDiveAI/DeepSeekApiKey"
        );
        assert!(matches!(
            target_name(SecretKind::Other),
            Err(PlatformError::Unsupported(_))
        ));
        let store = WindowsSecretStore;
        assert!(matches!(
            store.get(SecretKind::Other),
            Err(PlatformError::Unsupported(_))
        ));
    }

    #[test]
    fn stt_kind_maps_to_its_own_credential_target() {
        assert_eq!(
            target_name(SecretKind::SttApiKey).unwrap(),
            "MultiDiveAI/SttApiKey"
        );
        assert!(matches!(
            target_name(SecretKind::Other),
            Err(PlatformError::Unsupported(_))
        ));
    }

    #[test]
    fn validates_stt_api_keys_and_mentions_voice_in_errors() {
        assert_eq!(
            validate_stt_api_key("  el-key-12345678  ").unwrap(),
            "el-key-12345678"
        );
        for bad in [
            "",
            "   ",
            "short",
            "el-key has space",
            "el-key\nnewline",
            "el-\u{0007}bell",
        ] {
            let err = validate_stt_api_key(bad).expect_err("expected rejection");
            assert!(
                err.contains("voz") || err.contains("STT"),
                "message should mention voice/STT: {err}"
            );
        }
        let long = format!("el-{}", "a".repeat(MAX_API_KEY_CHARS));
        assert!(validate_stt_api_key(&long).is_err());
    }
}
