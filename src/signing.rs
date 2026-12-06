//! Signature des mises à jour (Ed25519).
//!
//! L'empreinte SHA-256 publiée à côté de l'installeur ne protège que du
//! téléchargement abîmé : quelqu'un qui pourrait publier sur le dépôt GitHub
//! publierait aussi l'empreinte. L'app exige donc en plus une signature faite
//! avec une clé privée qui ne quitte jamais le PC de publication (hors du
//! dépôt). La signature porte sur la version et l'empreinte : un ancien
//! installeur signé ne peut pas être resservi sous un nouveau numéro.

/// Clé publique des mises à jour (la clé privée est hors du dépôt).
const PUBLIC_KEY: [u8; 32] = [
    0xd9, 0x6b, 0x46, 0xfa, 0x32, 0xfb, 0x06, 0xb4, 0x45, 0x26, 0x62, 0x68, 0x89, 0x5b, 0x4b, 0x59,
    0x6e, 0x8d, 0xdf, 0x5b, 0xd5, 0x16, 0x3a, 0x14, 0xe7, 0x05, 0xa1, 0xef, 0xd6, 0xab, 0xb6, 0x81,
];

fn message(version: &str, sha_hex: &str) -> Vec<u8> {
    format!("capture-lite-update\n{version}\n{}", sha_hex.to_ascii_lowercase()).into_bytes()
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn unhex<const N: usize>(s: &str) -> Option<[u8; N]> {
    let s = s.trim();
    if s.len() != N * 2 || !s.is_ascii() {
        return None;
    }
    let mut out = [0u8; N];
    for (i, o) in out.iter_mut().enumerate() {
        *o = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

fn verify_with(key: &[u8; 32], version: &str, sha_hex: &str, sig_hex: &str) -> bool {
    let (Ok(pk), Some(sig)) = (iroh::PublicKey::from_bytes(key), unhex::<64>(sig_hex)) else {
        return false;
    };
    pk.verify(&message(version, sha_hex), &iroh::Signature::from_bytes(&sig)).is_ok()
}

/// Vrai si `sig_hex` signe bien (version, empreinte) avec la clé des mises à jour.
pub fn verify(version: &str, sha_hex: &str, sig_hex: &str) -> bool {
    verify_with(&PUBLIC_KEY, version, sha_hex, sig_hex)
}

/// Outils de publication, appelés par `scripts/release.ps1` :
/// `--gen-update-key <clé>` crée la clé privée (refuse d'écraser) et écrit la
/// clé publique dans `<clé>.pub` ; `--sign-update <version> <sha256> <clé> <sortie>`
/// écrit la signature. Renvoie `None` si aucun de ces arguments n'est présent.
pub fn cli() -> Option<i32> {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let run = || -> Result<(), String> {
        match a.first().map(String::as_str) {
            Some("--gen-update-key") if a.len() == 2 => {
                let key = std::path::Path::new(&a[1]);
                if key.exists() {
                    return Err("la clé existe déjà".into());
                }
                let sk = iroh::SecretKey::generate();
                std::fs::write(key, hex(&sk.to_bytes())).map_err(|e| e.to_string())?;
                std::fs::write(key.with_extension("pub"), hex(sk.public().as_bytes())).map_err(|e| e.to_string())
            }
            Some("--sign-update") if a.len() == 5 => {
                let raw = std::fs::read_to_string(&a[3]).map_err(|e| e.to_string())?;
                let sk = iroh::SecretKey::from_bytes(&unhex::<32>(&raw).ok_or("clé illisible")?);
                if sk.public().as_bytes() != &PUBLIC_KEY {
                    return Err("cette clé ne correspond pas à la clé publique de l'app".into());
                }
                unhex::<32>(&a[2]).ok_or("empreinte invalide")?;
                let sig = sk.sign(&message(&a[1], &a[2]));
                std::fs::write(&a[4], hex(&sig.to_bytes())).map_err(|e| e.to_string())
            }
            _ => Err(String::new()),
        }
    };
    if !matches!(a.first().map(String::as_str), Some("--gen-update-key" | "--sign-update")) {
        return None;
    }
    Some(match run() {
        Ok(()) => 0,
        Err(e) => {
            // L'app n'a pas de console : l'erreur va dans un fichier à côté.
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
        assert!(!verify_with(&pk, "1.6.1", &sha, &sig), "autre version");
        assert!(!verify_with(&pk, "1.6.0", &"cd".repeat(32), &sig), "autre fichier");
        assert!(!verify_with(&pk, "1.6.0", &sha, "00"), "signature tronquée");
        let other = *iroh::SecretKey::generate().public().as_bytes();
        assert!(!verify_with(&other, "1.6.0", &sha, &sig), "autre clé");
    }

    /// Signature produite par `--sign-update 9.9.9 abab…` avec la vraie clé.
    #[test]
    fn verifies_a_signature_from_the_release_key() {
        let sig = "cb1f2c0c414cd82e34f0d6656b8b5ce4a96703e2d510d920e50e30ad1cbd145184041aaf109b964b706bae89a825ceed70cb0c61d8e60dc16e58904a1d40e400";
        assert!(verify("9.9.9", &"ab".repeat(32), sig));
        assert!(!verify("9.9.8", &"ab".repeat(32), sig));
    }

    #[test]
    fn embedded_key_is_set() {
        assert_ne!(PUBLIC_KEY, [0; 32], "clé publique des mises à jour non renseignée");
        assert!(iroh::PublicKey::from_bytes(&PUBLIC_KEY).is_ok());
    }
}
