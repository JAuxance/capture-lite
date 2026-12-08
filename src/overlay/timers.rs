//! Calcul des timers (bâtiments, Flash) à partir de l'état de la partie.
//! Logique pure, sans fenêtre : testée ci-dessous.
//!
//! Le jeu affiche déjà les timers du drake et du Nashor : on ne garde que les
//! bâtiments qui réapparaissent (inhibiteurs, tourelles du Nexus).

use crate::lol::LiveEvent;

pub const INHIB_RESPAWN: f64 = 300.0;
/// Tourelles du Nexus : réapparition 3 min après destruction (saison 2025).
pub const NEXUS_TURRET_RESPAWN: f64 = 180.0;
/// Accélération des sorts d'invocateur (wiki LoL, V14.15+).
pub const IONIAN_HASTE: f64 = 10.0;
pub const COSMIC_HASTE: f64 = 18.0;
/// La Téléportation devient « déchaînée » à 10:00.
pub const UNLEASHED_TP_AT: f64 = 600.0;
/// Plus long délai possible : au-delà, un nombre lu n'est pas un délai.
pub const MAX_COOLDOWN: f64 = 360.0;

/// Sort d'invocateur suivi par l'overlay (Châtiment, Clarté, Marque : non).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Spell {
    Flash,
    Ignite,
    Teleport,
    Ghost,
    Heal,
    Barrier,
    Exhaust,
    Cleanse,
}

impl Spell {
    /// Clé du jeu (`LiveSpell::key`) → sort suivi.
    pub fn from_key(key: &str) -> Option<Self> {
        Some(match key {
            "SummonerFlash" => Spell::Flash,
            "SummonerDot" => Spell::Ignite,
            "SummonerTeleport" | "S12_SummonerTeleportUpgrade" => Spell::Teleport,
            "SummonerHaste" => Spell::Ghost,
            "SummonerHeal" => Spell::Heal,
            "SummonerBarrier" => Spell::Barrier,
            "SummonerExhaust" => Spell::Exhaust,
            "SummonerBoost" => Spell::Cleanse,
            _ => return None,
        })
    }

    /// Nom anglais, toujours accepté dans le chat quelle que soit la langue.
    pub fn english_name(self) -> &'static str {
        match self {
            Spell::Flash => "Flash",
            Spell::Ignite => "Ignite",
            Spell::Teleport => "Teleport",
            Spell::Ghost => "Ghost",
            Spell::Heal => "Heal",
            Spell::Barrier => "Barrier",
            Spell::Exhaust => "Exhaust",
            Spell::Cleanse => "Cleanse",
        }
    }

    /// Image Data Dragon (nom de cache de `icons`).
    pub fn icon(self) -> &'static str {
        match self {
            Spell::Flash => "spell-SummonerFlash",
            Spell::Ignite => "spell-SummonerDot",
            Spell::Teleport => "spell-SummonerTeleport",
            Spell::Ghost => "spell-SummonerHaste",
            Spell::Heal => "spell-SummonerHeal",
            Spell::Barrier => "spell-SummonerBarrier",
            Spell::Exhaust => "spell-SummonerExhaust",
            Spell::Cleanse => "spell-SummonerBoost",
        }
    }

    /// Délai de base en secondes (wiki LoL). La Téléportation déchaînée
    /// (après 10:00) va de 330 s au niveau 1 à 240 s au niveau 18.
    pub fn base_cooldown(self, game_time: f64, level: u32) -> f64 {
        match self {
            Spell::Flash => 300.0,
            Spell::Ignite | Spell::Barrier => 180.0,
            Spell::Teleport if game_time >= UNLEASHED_TP_AT => {
                let l = level.clamp(1, 18) as f64;
                330.0 - 90.0 * (l - 1.0) / 17.0
            }
            Spell::Teleport => 300.0,
            Spell::Ghost | Spell::Heal | Spell::Exhaust | Spell::Cleanse => 240.0,
        }
    }
}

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

/// Délai réel d'un sort selon l'accélération des sorts d'invocateur.
pub fn spell_cooldown(base: f64, ionian: bool, cosmic: bool) -> f64 {
    let haste = if ionian { IONIAN_HASTE } else { 0.0 } + if cosmic { COSMIC_HASTE } else { 0.0 };
    base * 100.0 / (100.0 + haste)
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

/// Mot « prêt » des messages du jeu (`game_ping_[summoner]_allyready`) dans
/// toutes les langues du client, déjà normalisé (voir `normalize`).
const READY_WORDS: &[&str] = &[
    "ready", "prêt", "pret", "bereit", "listo", "lista", "pronto", "připraveno", "έτοιμος", "kész", "siap", "gotowe",
    "pregătită", "готово", "готовo", "hazır", "sẵnsàng", "พร้อม", "جاهز", "準備完了", "준비됨", "准备就绪", "準備就緒",
];

/// Mots qui désignent un ennemi et ses sorts dans le chat.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EnemyWords {
    /// Nom du champion dans la langue du jeu, et en anglais.
    pub names: Vec<String>,
    /// Pour chaque sort suivi : (emplacement 0 ou 1, noms possibles).
    pub spells: Vec<(usize, Vec<String>)>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PingKind {
    /// « Vi used Flash », « Vi a utilisé Flash », « 蔚使用了闪现 », ou ping
    /// simple « Vi Flash » : utilisé à l'heure du message.
    Used,
    /// « Vi Flash - 298s » : délai restant donné par le jeu.
    Remaining(f64),
    /// « vi flash 14:32 » tapé par un joueur : heure de retour.
    BackAt(f64),
    /// « Vi Flash - Ready ».
    Ready,
}

/// Message du chat sur un sort ennemi.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpellPing {
    /// Temps de partie du message (heure du chat), `None` si le chat n'affiche
    /// pas l'heure.
    pub said_at: Option<f64>,
    /// Indice de l'ennemi dans la liste passée à `parse_spell_ping`.
    pub enemy: usize,
    /// Emplacement du sort (0 ou 1).
    pub slot: usize,
    pub kind: PingKind,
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
            '［' | '【' => '[',
            '］' | '】' => ']',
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

/// Heure du chat en tête de ligne : « 03:12 », « [03:12] ».
fn find_clock(text: &str) -> Option<(f64, &str)> {
    let mut prev_digit = false;
    for (n, (i, c)) in text.char_indices().enumerate() {
        if n > 6 {
            break;
        }
        if c.is_ascii_digit() && !prev_digit {
            if let Some((t, rest)) = leading_clock(&text[i..]) {
                return Some((t, rest.strip_prefix(']').unwrap_or(rest)));
            }
        }
        prev_digit = c.is_ascii_digit();
    }
    None
}

/// Texte du message, sans « [Équipe] Pseudo (Champion): » : le champion de
/// l'auteur ne doit pas compter.
fn message_body(rest: &str) -> &str {
    if let Some(i) = rest.find("):") {
        return &rest[i + 2..];
    }
    if let Some(i) = rest.find(')') {
        return &rest[i + 1..];
    }
    rest.split_once(':').map(|(_, c)| c).unwrap_or(rest)
}

/// Mot le plus long de `words` présent dans `hay` : (position, longueur).
fn find_any(hay: &str, words: &[String]) -> Option<(usize, usize)> {
    words
        .iter()
        .map(|w| normalize(w))
        .filter(|w| !w.is_empty())
        .filter_map(|w| hay.find(&w).map(|p| (p, w.len())))
        .max_by_key(|(_, len)| *len)
}

enum Number {
    Clock(f64),
    Seconds(f64),
}

/// Premier nombre de `s` : « 4:58 » ou « 298 » (de « 298s », « 298秒 »…).
fn first_number(s: &str) -> Option<Number> {
    let start = s.find(|c: char| c.is_ascii_digit())?;
    let tail = &s[start..];
    if let Some((v, _)) = leading_clock(tail) {
        return Some(Number::Clock(v));
    }
    let digits: String = tail.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok().map(Number::Seconds)
}

/// Reconnaît un message sur un sort ennemi dans une ligne du chat, quelle
/// que soit la langue : il suffit que le nom de l'ennemi et le nom d'un de ses
/// sorts y figurent (le verbe « used », « a utilisé », « 使用了 » n'importe
/// pas). Ce qui suit le sort dit s'il est prêt, son délai restant, ou rien
/// (il vient d'être utilisé).
pub fn parse_spell_ping(line: &str, enemies: &[EnemyWords]) -> Option<SpellPing> {
    let text = normalize(line);
    let (said_at, rest) = match find_clock(&text) {
        Some((t, rest)) => (Some(t), rest),
        None => (None, text.as_str()),
    };
    let body = message_body(rest);
    // Ennemi nommé avec un de ses sorts ; à égalité, le nom le plus long
    // (« 蔚 » ne doit pas l'emporter sur un nom qui le contient).
    let mut best: Option<(usize, usize, usize, usize)> = None; // (longueur du nom, ennemi, emplacement, fin du sort)
    for (e, w) in enemies.iter().enumerate() {
        let Some((_, name_len)) = find_any(body, &w.names) else { continue };
        let spell = w
            .spells
            .iter()
            .filter_map(|(slot, words)| find_any(body, words).map(|(p, l)| (*slot, p + l)))
            .min_by_key(|(_, end)| *end);
        let Some((slot, end)) = spell else { continue };
        if best.is_none_or(|b| name_len > b.0) {
            best = Some((name_len, e, slot, end));
        }
    }
    let (_, enemy, slot, end) = best?;
    let tail = &body[end..];
    let kind = if READY_WORDS.iter().any(|w| tail.contains(w)) {
        PingKind::Ready
    } else {
        match first_number(tail) {
            None => PingKind::Used,
            // Heure plus tardive que le message : heure de retour tapée.
            Some(Number::Clock(v)) if said_at.map_or(v > MAX_COOLDOWN, |s| v > s) => PingKind::BackAt(v),
            Some(Number::Clock(v) | Number::Seconds(v)) if (1.0..=MAX_COOLDOWN).contains(&v) => PingKind::Remaining(v),
            Some(_) => return None,
        }
    };
    Some(SpellPing { said_at, enemy, slot, kind })
}

/// Recolle les messages coupés en plusieurs lignes par l'OCR : une ligne sans
/// heure ni « Pseudo (Champion): » continue la précédente.
pub fn join_wrapped(lines: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for l in lines {
        let l = l.trim();
        if l.is_empty() {
            continue;
        }
        let n = normalize(l);
        let starts = find_clock(&n).is_some() || n.contains(')');
        match out.last_mut() {
            Some(prev) if !starts => {
                prev.push(' ');
                prev.push_str(l);
            }
            _ => out.push(l.to_string()),
        }
    }
    out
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
    fn spell_cooldowns() {
        let flash = Spell::Flash.base_cooldown(100.0, 1);
        assert_eq!(spell_cooldown(flash, false, false), 300.0);
        assert!((spell_cooldown(flash, true, false) - 272.727).abs() < 0.01);
        assert!((spell_cooldown(flash, false, true) - 254.237).abs() < 0.01);
        assert!((spell_cooldown(flash, true, true) - 234.375).abs() < 0.01);
        assert_eq!(Spell::Ignite.base_cooldown(100.0, 1), 180.0);
        assert_eq!(Spell::Ghost.base_cooldown(100.0, 1), 240.0);
        // Téléportation : 300 s, puis déchaînée à 10:00 (330 → 240 s selon le niveau).
        assert_eq!(Spell::Teleport.base_cooldown(599.0, 9), 300.0);
        assert_eq!(Spell::Teleport.base_cooldown(600.0, 1), 330.0);
        assert_eq!(Spell::Teleport.base_cooldown(900.0, 18), 240.0);
        assert_eq!(Spell::from_key("S12_SummonerTeleportUpgrade"), Some(Spell::Teleport));
        assert_eq!(Spell::from_key("SummonerBoost"), Some(Spell::Cleanse));
        assert_eq!(Spell::from_key("SummonerSmite"), None);
    }

    #[test]
    fn messages() {
        assert_eq!(fmt_clock(872.2), "14:33");
        assert_eq!(fmt_clock(5.0), "0:05");
        assert_eq!(role_short("UTILITY"), Some("supp"));
        assert_eq!(role_short(""), None);
    }

    fn w(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    /// Vi (Flash, Châtiment) et Ezreal (Soins, Flash), noms en chinois,
    /// français et anglais comme les donne l'API selon la langue du jeu.
    fn enemies() -> Vec<EnemyWords> {
        vec![
            EnemyWords { names: w(&["蔚", "Vi"]), spells: vec![(0, w(&["闪现", "Saut éclair", "Flash"]))] },
            EnemyWords {
                names: w(&["伊泽瑞尔", "Ezreal"]),
                spells: vec![(0, w(&["治疗术", "Soins", "Heal"])), (1, w(&["闪现", "Saut éclair", "Flash"]))],
            },
        ]
    }

    fn ping(line: &str) -> Option<SpellPing> {
        parse_spell_ping(line, &enemies())
    }

    #[test]
    fn game_messages_in_three_languages() {
        let used = |said_at, enemy, slot| Some(SpellPing { said_at, enemy, slot, kind: PingKind::Used });
        // Message du jeu quand un allié clique sur le sort d'un ennemi.
        assert_eq!(ping("12:05 Moi (Ahri): Vi used Flash"), used(Some(725.0), 0, 0));
        assert_eq!(ping("[12:05] [Équipe] Moi (Ahri) : Vi a utilisé Saut éclair"), used(Some(725.0), 0, 0));
        assert_eq!(ping("00:39 Wushuang (伊 泽 瑞 尔): 蔚 使 用 了 闪 现"), used(Some(39.0), 0, 0));
        assert_eq!(ping("00:41 Wushuang (阿狸)：伊泽瑞尔使用了治疗术"), used(Some(41.0), 1, 0));
        // Ping simple, sans verbe.
        assert_eq!(ping("03:10 Moi (Ahri): Ezreal Flash"), used(Some(190.0), 1, 1));
        // Chat sans heure.
        assert_eq!(ping("Moi (Ahri): Ezreal used Heal"), used(None, 1, 0));
        // Délai restant donné par le jeu.
        let rem = |l| ping(l).map(|p| p.kind);
        assert_eq!(rem("03:12 Moi (Ahri): Vi Flash - 298s"), Some(PingKind::Remaining(298.0)));
        assert_eq!(rem("03:12 Moi (Ahri): Vi Saut éclair - 298 sec"), Some(PingKind::Remaining(298.0)));
        assert_eq!(rem("03:12 Wushuang (阿狸): 蔚 闪现 - 298秒"), Some(PingKind::Remaining(298.0)));
        // Prêt.
        assert_eq!(rem("15:00 Moi (Ahri): Vi Flash - Ready"), Some(PingKind::Ready));
        assert_eq!(rem("15:00 Moi (Ahri): Vi Saut éclair - Prêt"), Some(PingKind::Ready));
        assert_eq!(rem("15:00 Wushuang (阿狸): 蔚 闪现 - 准备就绪"), Some(PingKind::Ready));
        // Heure de retour tapée à la main.
        assert_eq!(rem("09:40 Moi (Ahri): vi flash 14:32"), Some(PingKind::BackAt(872.0)));
    }

    #[test]
    fn unrelated_lines_are_ignored() {
        // Sort que l'ennemi n'a pas.
        assert_eq!(ping("12:05 Moi (Ahri): Vi used Heal"), None);
        // Le champion de l'auteur ne compte pas.
        assert_eq!(ping("01:42 Wushuang (蔚): 闪现 - 120秒"), None);
        // Sort d'un allié.
        assert_eq!(ping("01:42 Moi (Ahri): Wait For Ahri Flash - 120s"), None);
        assert_eq!(ping("01:42 Moi (Ahri): gg"), None);
        // Délai impossible.
        assert_eq!(ping("12:05 Moi (Ahri): Vi Flash - 900s"), None);
    }

    #[test]
    fn wrapped_lines_are_joined() {
        let lines = w(&["12:05 Moi (Ahri): Vi a", "utilisé Saut éclair", "12:06 Toi (Jinx): ok", "  "]);
        let j = join_wrapped(&lines);
        assert_eq!(j, w(&["12:05 Moi (Ahri): Vi a utilisé Saut éclair", "12:06 Toi (Jinx): ok"]));
        assert_eq!(ping(&j[0]).map(|p| (p.enemy, p.kind)), Some((0, PingKind::Used)));
    }
}
