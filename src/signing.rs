//! Update signing (Ed25519).
//!
//! The SHA-256 hash published next to the installer only protects against a
//! corrupted download: someone able to publish on the GitHub repository would
//! publish the hash too. The app therefore also requires a signature made
//! with a private key that never leaves the publishing PC (outside the
//! repository). The signature covers the version and the hash: an old signed
//! installer cannot be served again under a new version number.
//!
//! `updater.rs` calls [`verify`] before running a downloaded installer;
//! `scripts/release.ps1` calls the app with the [`cli`] arguments to sign.

/// Public key for updates (the private key is outside the repository).
const PUBLIC_KEY: [u8; 32] = [
    0xd9, 0x6b, 0x46, 0xfa, 0x32, 0xfb, 0x06, 0xb4, 0x45, 0x26, 0x62, 0x68, 0x89, 0x5b, 0x4b, 0x59,
    0x6e, 0x8d, 0xdf, 0x5b, 0xd5, 0x16, 0x3a, 0x14, 0xe7, 0x05, 0xa1, 0xef, 0xd6, 0xab, 0xb6, 0x81,
];

/// Bytes that get signed for a release. The "capture-lite-update" prefix is a
/// compatibility identifier (the app's former name): changing it would make
/// every installed version reject new updates.
fn message(version: &str, sha_hex: &str) -> Vec<u8> {
    // The hash is lower-cased so the tool that printed it does not matter.
    format!("capture-lite-update\n{version}\n{}", sha_hex.to_ascii_lowercase()).into_bytes()
}

/// Lower-case hexadecimal encoding.
fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Decodes exactly `N` bytes of hexadecimal (surrounding whitespace allowed).
/// Returns `None` on a wrong length or a non-hex character.
fn unhex<const N: usize>(s: &str) -> Option<[u8; N]> {
    let s = s.trim();
    // The ASCII check keeps the byte slicing below on character boundaries.
    if s.len() != N * 2 || !s.is_ascii() {
        return None;
    }
    let mut out = [0u8; N];
    for (i, o) in out.iter_mut().enumerate() {
        *o = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

/// Checks a signature against an arbitrary key (separate so tests can use a
/// throwaway key pair). iroh's key types are reused for Ed25519: the app
/// already depends on iroh for coaching, so no extra crypto crate is needed.
fn verify_with(key: &[u8; 32], version: &str, sha_hex: &str, sig_hex: &str) -> bool {
    let (Ok(pk), Some(sig)) = (iroh::PublicKey::from_bytes(key), unhex::<64>(sig_hex)) else {
        return false;
    };
    pk.verify(&message(version, sha_hex), &iroh::Signature::from_bytes(&sig)).is_ok()
}

/// True if `sig_hex` really signs (version, hash) with the update key.
pub fn verify(version: &str, sha_hex: &str, sig_hex: &str) -> bool {
    verify_with(&PUBLIC_KEY, version, sha_hex, sig_hex)
}

/// Publishing tools, called by `scripts/release.ps1`:
/// `--gen-update-key <key>` creates the private key (refuses to overwrite) and
/// writes the public key to `<key>.pub`; `--sign-update <version> <sha256> <key> <output>`
/// writes the signature. Returns `None` if neither argument is present,
/// otherwise the process exit code.
pub fn cli() -> Option<i32> {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let run = || -> Result<(), String> {
        match a.first().map(String::as_str) {
            Some("--gen-update-key") if a.len() == 2 => {
                let key = std::path::Path::new(&a[1]);
                // Overwriting the key would orphan every installed app.
                if key.exists() {
                    return Err("the key already exists".into());
                }
                let sk = iroh::SecretKey::generate();
                std::fs::write(key, hex(&sk.to_bytes())).map_err(|e| e.to_string())?;
                std::fs::write(key.with_extension("pub"), hex(sk.public().as_bytes())).map_err(|e| e.to_string())
            }
            Some("--sign-update") if a.len() == 5 => {
                let raw = std::fs::read_to_string(&a[3]).map_err(|e| e.to_string())?;
                let sk = iroh::SecretKey::from_bytes(&unhex::<32>(&raw).ok_or("unreadable key")?);
                // Refuse to sign with a key the shipped apps would not accept:
                // better to fail at release time than to publish a dead update.
                if sk.public().as_bytes() != &PUBLIC_KEY {
                    return Err("this key does not match the app's public key".into());
                }
                unhex::<32>(&a[2]).ok_or("invalid hash")?;
                let sig = sk.sign(&message(&a[1], &a[2]));
                std::fs::write(&a[4], hex(&sig.to_bytes())).map_err(|e| e.to_string())
            }
            // Known flag with the wrong number of arguments.
            _ => Err(String::new()),
        }
    };
    if !matches!(a.first().map(String::as_str), Some("--gen-update-key" | "--sign-update")) {
        return None;
    }
    Some(match run() {
        Ok(()) => 0,
        Err(e) => {
            // The app has no console: the error goes to a file instead.
            // The log file name keeps the app's former name (legacy, data).
            let _ = std::fs::write(std::env::temp_dir().join("capture-lite-sign.log"), e);
            1
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signature_binds_version_and_hash() {
        let sk = iroh::SecretKey::generate();
        let pk = *sk.public().as_bytes();
        let sha = "ab".repeat(32);
        let sig = hex(&sk.sign(&message("1.6.0", &sha)).to_bytes());
        assert!(verify_with(&pk, "1.6.0", &sha, &sig));
        assert!(!verify_with(&pk, "1.6.1", &sha, &sig), "other version");
        assert!(!verify_with(&pk, "1.6.0", &"cd".repeat(32), &sig), "other file");
        assert!(!verify_with(&pk, "1.6.0", &sha, "00"), "truncated signature");
        let other = *iroh::SecretKey::generate().public().as_bytes();
        assert!(!verify_with(&other, "1.6.0", &sha, &sig), "other key");
    }

    /// Signature produced by `--sign-update 9.9.9 abab…` with the real key.
    #[test]
    fn verifies_a_signature_from_the_release_key() {
        let sig = "cb1f2c0c414cd82e34f0d6656b8b5ce4a96703e2d510d920e50e30ad1cbd145184041aaf109b964b706bae89a825ceed70cb0c61d8e60dc16e58904a1d40e400";
        assert!(verify("9.9.9", &"ab".repeat(32), sig));
        assert!(!verify("9.9.8", &"ab".repeat(32), sig));
    }

    #[test]
    fn embedded_key_is_set() {
        assert_ne!(PUBLIC_KEY, [0; 32], "the update public key is not filled in");
        assert!(iroh::PublicKey::from_bytes(&PUBLIC_KEY).is_ok());
    }
}
