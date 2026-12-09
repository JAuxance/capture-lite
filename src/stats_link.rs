//! Link to a stats page (U.GG, OP.GG, DPM.LOL…): link validation, site
//! recognition and retrieval of its logo.
//!
//! The logo is downloaded only once from the site itself (no third-party
//! service), then kept in %APPDATA%\Lookout\icons. Without a logo, a badge in
//! the site's colors replaces it.

use std::io::Read;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

/// How a stats site is presented in the UI.
pub struct Site {
    /// Display name ("OP.GG"), or the bare domain for an unknown site.
    pub name: String,
    /// Text of the fallback badge.
    pub short: String,
    /// Badge color (RGB).
    pub color: [u8; 3],
}

/// (domain, display name, badge, color)
const KNOWN: [(&str, &str, &str, [u8; 3]); 10] = [
    ("u.gg", "U.GG", "U", [0x5A, 0x6B, 0xF6]),
    ("op.gg", "OP.GG", "OP", [0x53, 0x83, 0xE8]),
    ("dpm.lol", "DPM.LOL", "D", [0x7C, 0x3A, 0xED]),
    ("leagueofgraphs.com", "League of Graphs", "LG", [0x2B, 0x9A, 0xD6]),
    ("mobalytics.gg", "Mobalytics", "M", [0x8A, 0x5C, 0xF6]),
    ("porofessor.gg", "Porofessor", "P", [0x2E, 0xA0, 0x8D]),
    ("lolalytics.com", "LoLalytics", "LA", [0xE0, 0x8A, 0x1E]),
    ("blitz.gg", "Blitz", "B", [0xE5, 0x3E, 0x3E]),
    ("deeplol.gg", "DeepLoL", "DL", [0x4C, 0x6E, 0xF5]),
    ("tracker.gg", "Tracker.gg", "TR", [0xF2, 0x5C, 0x2E]),
];

/// Known logos of sites that block the app from reading their page.
const KNOWN_ICONS: [(&str, &str); 1] = [("u.gg", "https://static.bigbrain.gg/assets/ugg/favicon/apple-touch-icon.png")];

/// Completes and validates a pasted link. Only http and https are accepted.
pub fn normalize(input: &str) -> Option<String> {
    let s = input.trim();
    if s.is_empty() || s.chars().any(char::is_whitespace) {
        return None;
    }
    // The link is later handed to the Windows shell: any other scheme
    // (file:, javascript:, custom protocols) must be refused here.
    let url = match s.split_once("://") {
        Some((scheme, _)) if scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https") => s.to_string(),
        Some(_) => return None,
        // No scheme typed ("op.gg/…"): assume https.
        None => format!("https://{s}"),
    };
    host(&url).map(|_| url)
}

/// Domain of an already complete link, lower-case, without "www." or port.
pub fn host(url: &str) -> Option<String> {
    let rest = url.split_once("://")?.1;
    let authority = rest.split(['/', '?', '#']).next()?;
    let authority = authority.rsplit('@').next()?; // skips any credentials
    let h = authority.split(':').next()?.trim_end_matches('.').to_lowercase();
    let h = h.strip_prefix("www.").unwrap_or(&h).to_string();
    // Must look like a real public domain: at least one dot, plain ASCII
    // labels. This also rejects "localhost" and bare machine names, and makes
    // the host safe to use as a cache file name.
    let valid = h.contains('.')
        && !h.starts_with('.')
        && h.split('.').all(|label| !label.is_empty())
        && h.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.');
    valid.then_some(h)
}

/// Site recognized from the domain (subdomains included: euw.op.gg…).
pub fn site(host: &str) -> Site {
    for (domain, name, short, color) in KNOWN {
        // The leading dot matters: "notu.gg" must not match "u.gg".
        if host == domain || host.ends_with(&format!(".{domain}")) {
            return Site { name: name.into(), short: short.into(), color };
        }
    }
    // Unknown site: gray badge with the first two letters of the label just
    // before the TLD ("stats.example.com" → "EX").
    let label = host.split('.').rev().nth(1).unwrap_or(host);
    Site { name: host.to_string(), short: label.chars().take(2).collect::<String>().to_uppercase(), color: [0x6E, 0x6E, 0x73] }
}

/// Folder where downloaded logos are cached.
fn icons_dir() -> PathBuf {
    crate::paths::migrate_dir(&dirs::data_dir().unwrap_or_else(|| PathBuf::from("."))).join("icons")
}

/// Cache file of a host's logo.
fn cache_path(host: &str) -> PathBuf {
    icons_dir().join(format!("{host}.png"))
}

/// Logo already in the cache, if any (no network access).
pub fn cached_icon(host: &str) -> Option<image::RgbaImage> {
    image::open(cache_path(host)).ok().map(|i| i.to_rgba8())
}

// Some sites refuse requests that do not come from a recognized browser.
const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0 Safari/537.36";

/// Downloads at most `limit` bytes of `url`. The cap protects against a
/// site answering with an endless or huge body.
fn get_bytes(agent: &ureq::Agent, url: &str, limit: u64) -> Option<Vec<u8>> {
    let resp = agent.get(url).set("User-Agent", USER_AGENT).call().ok()?;
    let mut bytes = Vec::new();
    resp.into_reader().take(limit).read_to_end(&mut bytes).ok()?;
    Some(bytes)
}

/// Value of an attribute in a tag (`tag_lower` is the same tag in lower case).
fn attr(tag: &str, tag_lower: &str, name: &str) -> Option<String> {
    let needle = format!("{name}=");
    let mut from = 0;
    // The name is searched in the lower-cased copy; the value is read from
    // the original so that URLs keep their case.
    while let Some(i) = tag_lower[from..].find(&needle) {
        let at = from + i;
        from = at + needle.len();
        // Must be a whole attribute name: "href=" should not match inside
        // "data-href=".
        if !tag_lower[..at].ends_with(|c: char| c.is_ascii_whitespace()) {
            continue;
        }
        let rest = &tag[from..];
        return Some(match rest.chars().next()? {
            q @ ('"' | '\'') => rest[1..].split(q).next()?.to_string(),
            // Unquoted value: runs to the next space or the end of the tag.
            _ => rest.split(|c: char| c.is_ascii_whitespace() || c == '>').next()?.to_string(),
        });
    }
    None
}

/// Icons declared in the page (`<link rel="icon" …>`), best first.
/// A small hand-written scan rather than an HTML parser: only `<link>` tags
/// matter and no extra dependency is needed.
fn icon_links(html: &str, host: &str) -> Vec<String> {
    let lower = html.to_ascii_lowercase(); // same positions as `html`
    let mut found: Vec<(u32, String)> = Vec::new();
    let mut pos = 0;
    while let Some(i) = lower[pos..].find("<link") {
        let start = pos + i;
        let end = lower[start..].find('>').map_or(lower.len(), |e| start + e);
        pos = end;
        let (tag, tag_lower) = (&html[start..end], &lower[start..end]);
        let Some(rel) = attr(tag, tag_lower, "rel").map(|r| r.to_ascii_lowercase()) else { continue };
        let Some(href) = attr(tag, tag_lower, "href") else { continue };
        // Skipped: Safari mask icons (monochrome) and SVGs, which the
        // `image` crate cannot decode.
        if !rel.contains("icon") || rel.contains("mask") || href.to_ascii_lowercase().split('?').next().unwrap_or("").ends_with(".svg") {
            continue;
        }
        let size = attr(tag, tag_lower, "sizes").and_then(|s| s.split(['x', 'X']).next()?.parse::<u32>().ok()).unwrap_or(16);
        // Apple touch icons are large, square and opaque: preferred over favicons.
        let score = if rel.contains("apple-touch") { 1000 + size } else { size };
        // Resolve absolute, protocol-relative and site-relative links.
        let url = if href.starts_with("https://") || href.starts_with("http://") {
            href
        } else if let Some(rest) = href.strip_prefix("//") {
            format!("https://{rest}")
        } else {
            format!("https://{host}/{}", href.trim_start_matches("./").trim_start_matches('/'))
        };
        found.push((score, url));
    }
    found.sort_by(|a, b| b.0.cmp(&a.0));
    found.into_iter().map(|(_, u)| u).collect()
}

/// Downloads the logo from the site and caches it: icons declared in the
/// home page, then standard locations (Apple icon, favicon).
/// Blocking (network): call it from a background thread.
pub fn fetch_icon(host: &str) -> Option<image::RgbaImage> {
    let tls = native_tls::TlsConnector::new().ok()?;
    let agent = ureq::AgentBuilder::new().tls_connector(Arc::new(tls)).timeout(Duration::from_secs(6)).build();
    // Main domain in addition to the subdomain: euw.op.gg → op.gg
    let labels: Vec<&str> = host.split('.').collect();
    let mut hosts = vec![host.to_string()];
    if labels.len() > 2 {
        hosts.push(labels[labels.len() - 2..].join("."));
    }
    for h in &hosts {
        let mut candidates = get_bytes(&agent, &format!("https://{h}/"), 1_500_000)
            .map(|html| icon_links(&String::from_utf8_lossy(&html), h))
            .unwrap_or_default();
        // Keep only the best few: each candidate costs a request.
        candidates.truncate(4);
        // Hard-coded logos go first, for sites whose page cannot be read.
        let known = KNOWN_ICONS.iter().filter(|(d, _)| h == d || h.ends_with(&format!(".{d}"))).map(|(_, u)| u.to_string());
        candidates.splice(0..0, known);
        candidates.extend(["apple-touch-icon.png", "favicon.ico", "favicon.png"].map(|f| format!("https://{h}/{f}")));
        for url in candidates {
            let Some(bytes) = get_bytes(&agent, &url, 2_000_000) else { continue };
            let Ok(img) = image::load_from_memory(&bytes) else { continue };
            // Tracking pixels and placeholders are not logos.
            if img.width() < 16 || img.height() < 16 {
                continue;
            }
            let icon = image::imageops::resize(&img.to_rgba8(), 64, 64, image::imageops::FilterType::Lanczos3);
            let _ = std::fs::create_dir_all(icons_dir());
            // Cached under the host that was asked for, even when the logo
            // came from the main domain.
            let _ = icon.save(cache_path(host));
            return Some(icon);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn completes_and_validates_links() {
        assert_eq!(normalize("op.gg/summoners/euw/Me-EUW").as_deref(), Some("https://op.gg/summoners/euw/Me-EUW"));
        assert_eq!(normalize("  https://u.gg/lol/profile/euw1/me-euw/overview ").as_deref(), Some("https://u.gg/lol/profile/euw1/me-euw/overview"));
        assert!(normalize("file:///C:/Windows").is_none());
        assert!(normalize("javascript:alert(1)").is_none());
        assert!(normalize("not a link").is_none());
        assert!(normalize("localhost").is_none());
    }

    #[test]
    fn extracts_host() {
        assert_eq!(host("https://www.op.gg/summoners/euw/x").as_deref(), Some("op.gg"));
        assert_eq!(host("https://EUW.OP.GG:443/x?y#z").as_deref(), Some("euw.op.gg"));
        assert_eq!(host("https://user@dpm.lol/Me-EUW").as_deref(), Some("dpm.lol"));
    }

    #[test]
    fn finds_icons_in_page() {
        let html = r##"<head><link rel="stylesheet" href="/a.css">
            <link rel="icon" type="image/png" sizes="32x32" href="https://static.bigbrain.gg/favicon-32x32.png">
            <link rel="mask-icon" href="/pin.svg" color="#5bbad5">
            <LINK REL="apple-touch-icon" sizes="180x180" href="/apple.png">
            <link rel='SHORTCUT ICON' href=//cdn.example.gg/fav.png />"##;
        assert_eq!(
            icon_links(html, "u.gg"),
            ["https://u.gg/apple.png", "https://static.bigbrain.gg/favicon-32x32.png", "https://cdn.example.gg/fav.png"]
        );
    }

    #[test]
    fn recognizes_sites() {
        assert_eq!(site("u.gg").name, "U.GG");
        assert_eq!(site("euw.op.gg").name, "OP.GG");
        assert_eq!(site("dpm.lol").name, "DPM.LOL");
        assert_eq!(site("leagueofgraphs.com").name, "League of Graphs");
        let other = site("stats.example.com");
        assert_eq!((other.name.as_str(), other.short.as_str()), ("stats.example.com", "EX"));
        // a domain that merely ends the same way is not mistaken for it
        assert_eq!(site("notu.gg").name, "notu.gg");
    }
}

#[cfg(test)]
mod network_tests {
    /// Network access: `cargo test -- --ignored`
    #[test]
    #[ignore]
    fn fetches_real_logos() {
        for h in ["u.gg", "euw.op.gg", "dpm.lol", "leagueofgraphs.com", "porofessor.gg", "lolalytics.com", "mobalytics.gg"] {
            let ok = super::fetch_icon(h).is_some();
            println!("{h}: {}", if ok { "logo" } else { "badge" });
        }
    }
}
