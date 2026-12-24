//! Local secret protection compatible with server.py's Windows DPAPI `"protected_token"` format.
#![allow(dead_code)]

use std::path::Path;

use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use serde_json::json;

#[cfg(windows)]
pub fn protect_secret(plaintext: &str) -> Result<String, String> {
    use std::ptr;
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{CryptProtectData, CRYPT_INTEGER_BLOB};

    let bytes = plaintext.as_bytes();
    let input = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(bytes.len()).map_err(|_| "Chave muito grande.".to_string())?,
        pbData: bytes.as_ptr() as *mut u8,
    };
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: ptr::null_mut(),
    };
    let ok = unsafe {
        CryptProtectData(
            &input,
            ptr::null(),
            ptr::null(),
            ptr::null_mut(),
            ptr::null(),
            0,
            &mut output,
        )
    };
    if ok == 0 || output.pbData.is_null() {
        return Err("Falha ao proteger a chave com Windows DPAPI.".to_string());
    }
    let slice = unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize) };
    let encoded = format!("dpapi:{}", BASE64.encode(slice));
    unsafe {
        LocalFree(output.pbData as _);
    }
    Ok(encoded)
}

#[cfg(windows)]
pub fn unprotect_secret(protected: &str) -> Result<String, String> {
    use std::ptr;
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{CryptUnprotectData, CRYPT_INTEGER_BLOB};

    let raw = protected
        .strip_prefix("dpapi:")
        .ok_or_else(|| "Formato de chave protegida desconhecido.".to_string())?;
    let bytes = BASE64
        .decode(raw)
        .map_err(|_| "Chave protegida inválida (base64).".to_string())?;
    let input = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(bytes.len()).map_err(|_| "Chave protegida muito grande.".to_string())?,
        pbData: bytes.as_ptr() as *mut u8,
    };
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: ptr::null_mut(),
    };
    let ok = unsafe {
        CryptUnprotectData(
            &input,
            ptr::null_mut(),
            ptr::null(),
            ptr::null_mut(),
            ptr::null(),
            0,
            &mut output,
        )
    };
    if ok == 0 || output.pbData.is_null() {
        return Err("Falha ao descriptografar a chave com Windows DPAPI.".to_string());
    }
    let slice = unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize) };
    let decoded = String::from_utf8(slice.to_vec())
        .map_err(|_| "A chave descriptografada não é UTF-8 válido.".to_string());
    unsafe {
        LocalFree(output.pbData as _);
    }
    decoded
}

/// Reads the MVSep token from `mvsep-config.json`, supporting both Windows DPAPI
/// (`"protected_token"`) and legacy plaintext (`"token"`).
#[cfg(windows)]
pub fn read_mvsep_token(config_path: &Path) -> Result<Option<String>, String> {
    let raw = match std::fs::read_to_string(config_path) {
        Ok(content) => content,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err.to_string()),
    };
    let payload: serde_json::Value =
        serde_json::from_str(&raw).map_err(|_| "mvsep-config.json inválido.".to_string())?;
    if let Some(protected) = payload.get("protected_token").and_then(|v| v.as_str()) {
        if !protected.trim().is_empty() {
            return unprotect_secret(protected).map(Some);
        }
    }
    if let Some(plain) = payload.get("token").and_then(|v| v.as_str()) {
        if !plain.trim().is_empty() {
            return Ok(Some(plain.trim().to_string()));
        }
    }
    Ok(None)
}

/// Saves the MVSep token on Windows using DPAPI `"protected_token"` so rollback to
/// Python (`VOXSTAGE_RUST_SERVER=0`) retains the saved API key seamlessly.
#[cfg(windows)]
pub fn save_mvsep_token(config_path: &Path, token: &str) -> Result<(), String> {
    let trimmed = token.trim();
    if trimmed.is_empty() {
        let _ = std::fs::remove_file(config_path);
        return Ok(());
    }
    let protected = protect_secret(trimmed)?;
    let temp = config_path.with_extension("json.tmp");
    let data = serde_json::to_vec(&json!({ "protected_token": protected }))
        .map_err(|err| err.to_string())?;
    std::fs::write(&temp, data).map_err(|err| err.to_string())?;
    std::fs::rename(&temp, config_path).map_err(|err| {
        let _ = std::fs::remove_file(&temp);
        err.to_string()
    })
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn dpapi_roundtrip_and_config_compat() {
        let secret = "mvsep_test_token_1234567890";
        let protected = protect_secret(secret).expect("DPAPI protect should succeed");
        assert!(protected.starts_with("dpapi:"));
        let recovered = unprotect_secret(&protected).expect("DPAPI unprotect should succeed");
        assert_eq!(recovered, secret);

        let dir = std::env::temp_dir().join(format!("voxstage-secret-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = dir.join("mvsep-config.json");
        save_mvsep_token(&cfg, secret).unwrap();
        let raw: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&cfg).unwrap()).unwrap();
        assert!(raw.get("protected_token").is_some());
        assert!(raw.get("token").is_none());
        assert_eq!(read_mvsep_token(&cfg).unwrap().as_deref(), Some(secret));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
