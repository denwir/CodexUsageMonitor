use hmac::{Hmac, KeyInit, Mac};
use sha2::{Digest, Sha256};

// These lowercase hexadecimal values are stored in SQLite or the configuration.
// Keep the v1 payload and encoding stable across cryptographic library upgrades.
pub(crate) fn history_scope(key: &[u8; 32], workspace: &str, email: &str) -> Option<String> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).ok()?;
    mac.update(b"CodexUsageMonitor history scope v1");
    mac.update(&(workspace.len() as u64).to_le_bytes());
    mac.update(workspace.as_bytes());
    mac.update(email.as_bytes());
    Some(lower_hex(&mac.finalize().into_bytes()))
}

pub(crate) fn monitor_id(device_path: &str) -> String {
    lower_hex(&Sha256::digest(device_path.to_lowercase().as_bytes()))
}

fn lower_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        output.push(char::from(HEX[usize::from(byte >> 4)]));
        output.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_scope_matches_legacy_hmac() {
        // Multibyte workspace tests that the v1 prefix stores UTF-8 length in bytes.
        assert_eq!(
            history_scope(&[13; 32], "тест", "fixture@example.invalid").as_deref(),
            Some("a2dd726720edf38ef84e9a987b039d10bf2120bd129d7bf765253233a548a652"),
        );
    }

    #[test]
    fn monitor_id_matches_legacy_sha256() {
        // Synthetic CCD path exercises Unicode case normalization and a leading zero.
        assert_eq!(
            monitor_id(r"\\?\DISPLAY#Fixture-12#Écran"),
            "0bc3ac3e3768c8ad131c7567da1767057ad7d849ea121f613c2f66e33748e2cf",
        );
    }
}
