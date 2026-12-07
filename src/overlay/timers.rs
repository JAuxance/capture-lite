//! Calcul des timers (bâtiments, Flash) à partir de l'état de la partie.
//! Logique pure, sans fenêtre : testée ci-dessous.
//!
//! Le jeu affiche déjà les timers du drake et du Nashor : on ne garde que les
//! bâtiments qui réapparaissent (inhibiteurs, tourelles du Nexus).

use crate::lol::LiveEvent;

pub const INHIB_RESPAWN: f64 = 300.0;
/// Tourelles du Nexus : réapparition 3 min après destruction (saison 2025).
pub const NEXUS_TURRET_RESPAWN: f64 = 180.0;
pub const FLASH_BASE: f64 = 300.0;
/// Accélération des sorts d'invocateur.
pub const IONIAN_HASTE: f64 = 10.0;
pub const COSMIC_HASTE: f64 = 18.0;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Lane {
    Top,
    Mid,
    Bot,
}

/// `blue` : bâtiment de l'équipe bleue (ORDER).
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Obj {
    Inhib { blue: bool, lane: Lane },
    /// Les deux tourelles d'un Nexus partagent un seul emplacement.
    NexusTurret { blue: bool },
}

impl Obj {
    /// Position sur la minimap, de 0 à 1 (x vers la droite, y vers le bas ;
    /// base bleue en bas à gauche).
    pub fn map_pos(self) -> (f32, f32) {
        match self {
            Obj::Inhib { blue: true, lane: Lane::Top } => (0.079, 0.760),
            Obj::Inhib { blue: true, lane: Lane::Mid } => (0.215, 0.784),
            Obj::Inhib { blue: true, lane: Lane::Bot } => (0.232, 0.917),
            Obj::Inhib { blue: false, lane: Lane::Top } => (0.757, 0.080),
            Obj::Inhib { blue: false, lane: Lane::Mid } => (0.780, 0.215),
            Obj::Inhib { blue: false, lane: Lane::Bot } => (0.915, 0.239),
            // Juste au-dessus du Nexus bleu, juste en dessous du rouge.
            Obj::NexusTurret { blue: true } => (0.120, 0.840),
            Obj::NexusTurret { blue: false } => (0.880, 0.160),
        }
    }
}

/// Timers d'un emplacement : temps de partie de chaque réapparition à venir,
/// du plus proche au plus lointain (deux pour les tourelles du Nexus).
#[derive(Clone, PartialEq, Debug)]
pub struct ObjTimer {
    pub obj: Obj,
    pub at: Vec<f64>,
}

/// « Barracks_T1_L1 » → inhibiteur bleu du haut. T1 = ORDER, T2 = CHAOS ;
/// L = top, C = mid, R = bot.
pub fn parse_inhib(name: &str) -> Option<(bool, Lane)> {
    let mut parts = name.split('_');
    if parts.next()? != "Barracks" {
        return None;
    }
    let blue = team_blue(parts.next()?)?;
    let lane = match parts.next()?.chars().next()? {
        'L' => Lane::Top,
        'C' => Lane::Mid,
        'R' => Lane::Bot,
        _ => return None,
    };
    Some((blue, lane))
}

/// « Turret_T2_C_01_A » → (rouge, tourelle 1). Seules les tourelles du Nexus
/// (centre, 01 et 02) sont reconnues : les autres ne réapparaissent pas.
pub fn parse_nexus_turret(name: &str) -> Option<(bool, u8)> {
    let mut parts = name.split('_');
    if parts.next()? != "Turret" {
        return None;
    }
    let blue = team_blue(parts.next()?)?;
    if parts.next()? != "C" {
        return None;
    }
    match parts.next()? {
        "01" => Some((blue, 1)),
        "02" => Some((blue, 2)),
        _ => None,
    }
}

fn team_blue(t: &str) -> Option<bool> {
    match t {
        "T1" => Some(true),
        "T2" => Some(false),
        _ => None,
    }
}

/// Timers en cours au temps `now` (réapparitions encore à venir).
pub fn objective_timers(events: &[LiveEvent], now: f64) -> Vec<ObjTimer> {
    // Dernière destruction de chaque bâtiment (nom complet = clé).
    let mut last: Vec<(Obj, &str, f64)> = Vec::new();
    for e in events {
        let (obj, respawn) = match e.name.as_str() {
            "InhibKilled" => match parse_inhib(&e.detail) {
                Some((blue, lane)) => (Obj::Inhib { blue, lane }, INHIB_RESPAWN),
                None => continue,
            },
            "TurretKilled" => match parse_nexus_turret(&e.detail) {
                Some((blue, _)) => (Obj::NexusTurret { blue }, NEXUS_TURRET_RESPAWN),
                None => continue,
            },
            _ => continue,
        };
        let at = e.time + respawn;
        match last.iter_mut().find(|(_, name, _)| *name == e.detail) {
            Some(l) => l.2 = l.2.max(at),
            None => last.push((obj, &e.detail, at)),
        }
    }
    let mut out: Vec<ObjTimer> = Vec::new();
    for (obj, _, at) in last.into_iter().filter(|l| l.2 > now) {
        match out.iter_mut().find(|t| t.obj == obj) {
            Some(t) => t.at.push(at),
            None => out.push(ObjTimer { obj, at: vec![at] }),
        }
    }
    for t in &mut out {
        t.at.sort_by(f64::total_cmp);
    }
    out
}

/// Délai de Flash en secondes selon l'accélération des sorts d'invocateur.
pub fn flash_cooldown(ionian: bool, cosmic: bool) -> f64 {
    let haste = if ionian { IONIAN_HASTE } else { 0.0 } + if cosmic { COSMIC_HASTE } else { 0.0 };
    FLASH_BASE * 100.0 / (100.0 + haste)
}

/// Rôle court pour le chat, `None` si la partie n'a pas de rôles.
pub fn role_short(position: &str) -> Option<&'static str> {
    Some(match position {
        "TOP" => "top",
        "JUNGLE" => "jgl",
        "MIDDLE" => "mid",
        "BOTTOM" => "adc",
        "UTILITY" => "supp",
        _ => return None,
    })
}

/// « 14:32 » (temps de partie), arrondi à la seconde supérieure.
pub fn fmt_clock(secs: f64) -> String {
    let s = secs.max(0.0).ceil() as u64;
    format!("{}:{:02}", s / 60, s % 60)
}

/// Annonce vocale du retour d'un Flash : « Ahri, Flash disponible ».
pub fn flash_back_message(champion: &str) -> String {
    format!("{champion}, Flash disponible")
}



/// Ping d'un Flash ennemi lu dans le chat.
#[derive(Clone, Debug, PartialEq)]
pub struct FlashPing {
    /// Temps de partie du message (« 03:12 » en début de ligne).
    pub said_at: f64,
    /// Indice de l'ennemi dans la liste passée à `parse_flash_ping`.
    pub enemy: usize,
    /// Temps de partie du retour du Flash.
    pub back_at: f64,
}

/// Texte comparable : sans espaces (l'OCR en ajoute entre les caractères
/// chinois), en minuscules, ponctuation pleine chasse ramenée à l'ASCII.
pub fn normalize(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_whitespace())
        .map(|c| match c {
            '：' => ':',
            '（' => '(',
            '）' => ')',
            '－' | '—' | '–' => '-',
            c => c,
        })
        .flat_map(char::to_lowercase)
        .collect()
}

/// Lit « mm:ss » au début de `s` : (secondes, reste du texte).
fn leading_clock(s: &str) -> Option<(f64, &str)> {
    let (m, rest) = s.split_once(':')?;
    if m.is_empty() || m.len() > 3 || !m.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let sec: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if sec.len() != 2 {
        return None;
    }
    Some((m.parse::<f64>().ok()? * 60.0 + sec.parse::<f64>().ok()?, &rest[2..]))
}

/// Premier délai après le mot Flash : « 298秒 », « 298s » ou « 4:58 ».
/// Sans nombre, le ping dit seulement « Flash disponible ».
fn remaining_after(s: &str) -> Option<f64> {
    let start = s.find(|c: char| c.is_ascii_digit())?;
    let tail = &s[start..];
    if let Some((v, _)) = leading_clock(tail) {
        return Some(v);
    }
    let digits: String = tail.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

/// Reconnaît un ping « Flash utilisé » d'un ennemi dans une ligne du chat,
/// par exemple « 03:12 Pseudo (伊泽瑞尔): 飞斯 闪现 - 298秒 ».
/// `enemies` : noms possibles de chaque ennemi (langue du jeu, anglais).
/// `flash_words` : « Flash » dans la langue du jeu, et ses variantes.
pub fn parse_flash_ping(line: &str, enemies: &[Vec<String>], flash_words: &[String]) -> Option<FlashPing> {
    let text = normalize(line);
    let (said_at, rest) = leading_clock(&text)?;
    // Après « Pseudo (Champion): » : le champion de l'auteur ne compte pas.
    let content = match rest.find("):") {
        Some(i) => &rest[i + 2..],
        None => rest.split_once(':').map(|(_, c)| c).unwrap_or(rest),
    };
    let (fpos, flen) = flash_words
        .iter()
        .map(|w| normalize(w))
        .filter(|w| !w.is_empty())
        .find_map(|w| content.find(&w).map(|i| (i, w.len())))?;
    let enemy = enemies.iter().position(|names| {
        names.iter().map(|n| normalize(n)).any(|n| !n.is_empty() && content.contains(&n))
    })?;
    let remaining = remaining_after(&content[fpos + flen..])?;
    if !(1.0..=FLASH_BASE).contains(&remaining) {
        return None;
    }
    Some(FlashPing { said_at, enemy, back_at: said_at + remaining })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(name: &str, time: f64, detail: &str) -> LiveEvent {
        LiveEvent { name: name.into(), time, team: String::new(), detail: detail.into() }
    }

    #[test]
    fn building_names() {
        assert_eq!(parse_inhib("Barracks_T1_L1"), Some((true, Lane::Top)));
        assert_eq!(parse_inhib("Barracks_T2_C1"), Some((false, Lane::Mid)));
        assert_eq!(parse_inhib("Barracks_T2_R1"), Some((false, Lane::Bot)));
        assert_eq!(parse_inhib("Turret_T1_L_03_A"), None);
        assert_eq!(parse_inhib(""), None);
        assert_eq!(parse_nexus_turret("Turret_T1_C_01_A"), Some((true, 1)));
        assert_eq!(parse_nexus_turret("Turret_T2_C_02_A"), Some((false, 2)));
        // Tourelles d'inhibiteur et de voie : pas de réapparition.
        assert_eq!(parse_nexus_turret("Turret_T2_C_03_A"), None);
        assert_eq!(parse_nexus_turret("Turret_T1_L_01_A"), None);
        assert_eq!(parse_nexus_turret("Barracks_T1_C1"), None);
    }

    #[test]
    fn no_timer_without_buildings() {
        assert!(objective_timers(&[], 100.0).is_empty());
        let evs = [ev("DragonKill", 400.0, "Fire"), ev("TurretKilled", 500.0, "Turret_T2_L_03_A")];
        assert!(objective_timers(&evs, 600.0).is_empty());
    }

    #[test]
    fn inhibs_respawn_after_five_minutes() {
        let evs = [
            ev("InhibKilled", 1500.0, "Barracks_T2_C1"),
            ev("InhibKilled", 1520.0, "Barracks_T2_C1"),
            ev("InhibKilled", 1000.0, "Barracks_T1_L1"),
        ];
        let t = objective_timers(&evs, 1550.0);
        assert_eq!(t, vec![ObjTimer { obj: Obj::Inhib { blue: false, lane: Lane::Mid }, at: vec![1820.0] }]);
    }

    #[test]
    fn nexus_turrets_share_one_spot() {
        let evs = [
            ev("TurretKilled", 2000.0, "Turret_T2_C_02_A"),
            ev("TurretKilled", 1990.0, "Turret_T2_C_01_A"),
            ev("TurretKilled", 1700.0, "Turret_T1_C_01_A"),
        ];
        let t = objective_timers(&evs, 2010.0);
        assert_eq!(t, vec![ObjTimer { obj: Obj::NexusTurret { blue: false }, at: vec![2170.0, 2180.0] }]);
        // La première revient, la seconde reste.
        let t = objective_timers(&evs, 2175.0);
        assert_eq!(t[0].at, vec![2180.0]);
    }

    #[test]
    fn flash_cooldowns() {
        assert_eq!(flash_cooldown(false, false), 300.0);
        assert!((flash_cooldown(true, false) - 272.727).abs() < 0.01);
        assert!((flash_cooldown(false, true) - 254.237).abs() < 0.01);
        assert!((flash_cooldown(true, true) - 234.375).abs() < 0.01);
    }

    #[test]
    fn messages() {
        assert_eq!(fmt_clock(872.2), "14:33");
        assert_eq!(fmt_clock(5.0), "0:05");
        assert_eq!(flash_back_message("Ahri"), "Ahri, Flash disponible");
        assert_eq!(role_short("UTILITY"), Some("supp"));
        assert_eq!(role_short(""), None);
    }

    fn names(v: &[&[&str]]) -> Vec<Vec<String>> {
        v.iter().map(|n| n.iter().map(|s| s.to_string()).collect()).collect()
    }

    #[test]
    fn flash_ping_from_chinese_chat() {
        let enemies = names(&[&["飞斯", "Fizz"], &["伊泽瑞尔", "Ezreal"]]);
        let flash = vec!["闪现".to_string(), "Flash".to_string()];
        // L'OCR ajoute des espaces entre les caractères.
        let p = parse_flash_ping("03:12 Wushuang (伊 泽 瑞 尔): 飞 斯 闪 现 - 298秒", &enemies, &flash).unwrap();
        assert_eq!(p, FlashPing { said_at: 192.0, enemy: 0, back_at: 490.0 });
        // « Flash disponible » : pas de délai, rien à compter.
        assert_eq!(parse_flash_ping("00:39 Wushuang (伊泽瑞尔): 飞斯 闪现", &enemies, &flash), None);
        // Le champion de l'auteur du message ne compte pas.
        assert_eq!(parse_flash_ping("01:42 Wushuang (伊泽瑞尔): 等待闪现 - 298秒", &enemies, &flash), None);
        // Pas d'heure en début de ligne : ligne coupée par l'OCR.
        assert_eq!(parse_flash_ping("Wushuang (伊泽瑞尔): 飞斯 闪现 - 298秒", &enemies, &flash), None);
    }

    #[test]
    fn flash_ping_other_formats() {
        let enemies = names(&[&["Fizz"], &["Miss Fortune"]]);
        let flash = vec!["Flash".to_string()];
        let p = parse_flash_ping("12:05 Moi (Ahri)：Miss Fortune Flash - 4:58", &enemies, &flash).unwrap();
        assert_eq!((p.enemy, p.back_at), (1, 725.0 + 298.0));
        let p = parse_flash_ping("12:05 Moi (Ahri): fizz flash 120s", &enemies, &flash).unwrap();
        assert_eq!(p.back_at, 845.0);
        // Délai impossible : ignoré.
        assert_eq!(parse_flash_ping("12:05 Moi (Ahri): Fizz Flash - 900秒", &enemies, &flash), None);
    }
}
