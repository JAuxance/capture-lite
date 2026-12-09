//! Timer computation (buildings, summoner spells) from the state of the game.
//! Pure logic, no window: it is tested below.
//!
//! The overlay window code (`overlay/mod.rs`) feeds this module with the Live
//! Client snapshot and the chat lines read by OCR, and draws what comes out.
//!
//! The game already shows the dragon and Baron timers: only the buildings
//! that respawn are tracked here (inhibitors, Nexus turrets).

use crate::lol::LiveEvent;

/// Inhibitors respawn 5 min after being destroyed.
pub const INHIB_RESPAWN: f64 = 300.0;
/// Nexus turrets: respawn 3 min after being destroyed (2025 season).
pub const NEXUS_TURRET_RESPAWN: f64 = 180.0;
/// Summoner spell haste granted by Ionian Boots of Lucidity (LoL wiki, V14.15+).
pub const IONIAN_HASTE: f64 = 10.0;
/// Summoner spell haste granted by the Cosmic Insight rune.
pub const COSMIC_HASTE: f64 = 18.0;
/// Teleport becomes "Unleashed" at 10:00.
pub const UNLEASHED_TP_AT: f64 = 600.0;
/// Longest possible cooldown: beyond it, a number read in chat is not a cooldown.
pub const MAX_COOLDOWN: f64 = 360.0;

/// Summoner spell tracked by the overlay (Smite, Clarity, Mark: not tracked).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Spell {
    /// Flash.
    Flash,
    /// Ignite.
    Ignite,
    /// Teleport, including its Unleashed upgrade.
    Teleport,
    /// Ghost.
    Ghost,
    /// Heal.
    Heal,
    /// Barrier.
    Barrier,
    /// Exhaust.
    Exhaust,
    /// Cleanse.
    Cleanse,
}

impl Spell {
    /// Game key (`LiveSpell::key`) → tracked spell. The keys are Riot's
    /// internal names (data): Ignite is "Dot", Ghost "Haste", Cleanse "Boost".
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

    /// English name, always accepted in chat whatever the game language.
    /// Also shown as-is on the overlay and in copied chat messages.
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

    /// Data Dragon image (cache name used by `icons`).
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

    /// Base cooldown in seconds (LoL wiki). Unleashed Teleport (after 10:00)
    /// goes from 330 s at level 1 down to 240 s at level 18, linearly.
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

/// A lane of the map.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Lane {
    /// Top lane.
    Top,
    /// Mid lane.
    Mid,
    /// Bot lane.
    Bot,
}

/// A building slot with a respawn timer. `blue`: building of the blue team (ORDER).
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Obj {
    /// An inhibitor.
    Inhib { blue: bool, lane: Lane },
    /// The two turrets of a Nexus share a single slot.
    NexusTurret { blue: bool },
}

impl Obj {
    /// Position on the minimap, from 0 to 1 (x to the right, y downwards;
    /// blue base at the bottom left). Values measured on the in-game minimap.
    pub fn map_pos(self) -> (f32, f32) {
        match self {
            Obj::Inhib { blue: true, lane: Lane::Top } => (0.079, 0.760),
            Obj::Inhib { blue: true, lane: Lane::Mid } => (0.215, 0.784),
            Obj::Inhib { blue: true, lane: Lane::Bot } => (0.232, 0.917),
            Obj::Inhib { blue: false, lane: Lane::Top } => (0.757, 0.080),
            Obj::Inhib { blue: false, lane: Lane::Mid } => (0.780, 0.215),
            Obj::Inhib { blue: false, lane: Lane::Bot } => (0.915, 0.239),
            // Just above the blue Nexus, just below the red one.
            Obj::NexusTurret { blue: true } => (0.120, 0.840),
            Obj::NexusTurret { blue: false } => (0.880, 0.160),
        }
    }
}

/// Timers of one slot: game time of each upcoming respawn, nearest first
/// (two for Nexus turrets).
#[derive(Clone, PartialEq, Debug)]
pub struct ObjTimer {
    /// Which building slot.
    pub obj: Obj,
    /// Game times (seconds) of the upcoming respawns, sorted ascending.
    pub at: Vec<f64>,
}

/// "Barracks_T1_L1" → blue top inhibitor. T1 = ORDER, T2 = CHAOS;
/// L = top, C = mid, R = bot. (Internal building names from the API: data.)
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

/// "Turret_T2_C_01_A" → (red, turret 1). Only Nexus turrets (centre, 01 and
/// 02) are recognised: the others do not respawn.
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

/// "T1" → blue team, "T2" → red team.
fn team_blue(t: &str) -> Option<bool> {
    match t {
        "T1" => Some(true),
        "T2" => Some(false),
        _ => None,
    }
}

/// Timers running at game time `now` (respawns still to come).
pub fn objective_timers(events: &[LiveEvent], now: f64) -> Vec<ObjTimer> {
    // Last destruction of each building (its full name is the key): a
    // building can be destroyed again after respawning.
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
    // Group by slot: both Nexus turrets end up in the same `ObjTimer`.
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

/// Actual cooldown of a spell given summoner spell haste. Haste stacks
/// additively and reduces the cooldown to `100 / (100 + haste)` of its base.
pub fn spell_cooldown(base: f64, ionian: bool, cosmic: bool) -> f64 {
    let haste = if ionian { IONIAN_HASTE } else { 0.0 } + if cosmic { COSMIC_HASTE } else { 0.0 };
    base * 100.0 / (100.0 + haste)
}

/// Short role name for the chat message, `None` if the game mode has no roles.
/// These are the usual in-game abbreviations, typed in every language.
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

/// "14:32" (game time), rounded up to the next second.
pub fn fmt_clock(secs: f64) -> String {
    let s = secs.max(0.0).ceil() as u64;
    format!("{}:{:02}", s / 60, s % 60)
}

/// The word "ready" in the game's own messages
/// (`game_ping_[summoner]_allyready`) in every client language, already
/// normalised (see `normalize`). DATA: matched against chat text read by OCR,
/// never shown to the user. Do not translate or "fix" these entries.
const READY_WORDS: &[&str] = &[
    "ready", "prêt", "pret", "bereit", "listo", "lista", "pronto", "připraveno", "έτοιμος", "kész", "siap", "gotowe",
    "pregătită", "готово", "готовo", "hazır", "sẵnsàng", "พร้อม", "جاهز", "準備完了", "준비됨", "准备就绪", "準備就緒",
];

/// Words that designate an enemy and their spells in the chat.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EnemyWords {
    /// Champion name in the game's language, and in English.
    pub names: Vec<String>,
    /// For each tracked spell: (slot 0 or 1, possible names).
    pub spells: Vec<(usize, Vec<String>)>,
}

/// What a chat message says about an enemy spell.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PingKind {
    /// "Vi used Flash", "Vi a utilisé Flash", "蔚使用了闪现", or a plain ping
    /// "Vi Flash": used at the time of the message. (The quoted phrases are
    /// examples of in-game chat text in several languages: data.)
    Used,
    /// "Vi Flash - 298s": remaining cooldown given by the game.
    Remaining(f64),
    /// "vi flash 14:32" typed by a player: the time it comes back up.
    BackAt(f64),
    /// "Vi Flash - Ready".
    Ready,
}

/// A chat message about an enemy spell.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpellPing {
    /// Game time of the message (chat timestamp), `None` if the chat does not
    /// show timestamps.
    pub said_at: Option<f64>,
    /// Index of the enemy in the list passed to `parse_spell_ping`.
    pub enemy: usize,
    /// Spell slot (0 or 1).
    pub slot: usize,
    /// What the message says about the spell.
    pub kind: PingKind,
}

/// Comparable text: no whitespace (OCR inserts some between Chinese
/// characters), lowercase, full-width punctuation folded to ASCII.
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

/// Reads "mm:ss" at the start of `s`: (seconds, rest of the text).
fn leading_clock(s: &str) -> Option<(f64, &str)> {
    let (m, rest) = s.split_once(':')?;
    // Up to 3 digits of minutes, exactly 2 of seconds.
    if m.is_empty() || m.len() > 3 || !m.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let sec: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if sec.len() != 2 {
        return None;
    }
    Some((m.parse::<f64>().ok()? * 60.0 + sec.parse::<f64>().ok()?, &rest[2..]))
}

/// Chat timestamp at the start of a line: "03:12", "[03:12]".
fn find_clock(text: &str) -> Option<(f64, &str)> {
    // Only look in the first few characters (a bracket or OCR noise may come
    // first), and only start at the first digit of a run so that "103:12" is
    // not read as "03:12".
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

/// Text of the message, without "[Team] Name (Champion):": the author's own
/// champion must not count as a mention.
fn message_body(rest: &str) -> &str {
    // Fall back progressively: OCR sometimes drops the colon or the parenthesis.
    if let Some(i) = rest.find("):") {
        return &rest[i + 2..];
    }
    if let Some(i) = rest.find(')') {
        return &rest[i + 1..];
    }
    rest.split_once(':').map(|(_, c)| c).unwrap_or(rest)
}

/// Longest word of `words` found in `hay`: (byte position, byte length).
fn find_any(hay: &str, words: &[String]) -> Option<(usize, usize)> {
    words
        .iter()
        .map(|w| normalize(w))
        .filter(|w| !w.is_empty())
        .filter_map(|w| hay.find(&w).map(|p| (p, w.len())))
        .max_by_key(|(_, len)| *len)
}

/// A number found after the spell name.
enum Number {
    /// "m:ss", converted to seconds.
    Clock(f64),
    /// A plain count of seconds.
    Seconds(f64),
}

/// First number in `s`: "4:58" or "298" (from "298s", "298秒"…).
fn first_number(s: &str) -> Option<Number> {
    let start = s.find(|c: char| c.is_ascii_digit())?;
    let tail = &s[start..];
    if let Some((v, _)) = leading_clock(tail) {
        return Some(Number::Clock(v));
    }
    let digits: String = tail.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok().map(Number::Seconds)
}

/// Recognises a message about an enemy spell in a chat line, whatever the
/// language: it is enough that the enemy's name and the name of one of their
/// spells appear in it (the verb, "used", "a utilisé", "使用了", does not
/// matter). What follows the spell says whether it is ready, its remaining
/// cooldown, or nothing (it has just been used).
pub fn parse_spell_ping(line: &str, enemies: &[EnemyWords]) -> Option<SpellPing> {
    let text = normalize(line);
    let (said_at, rest) = match find_clock(&text) {
        Some((t, rest)) => (Some(t), rest),
        None => (None, text.as_str()),
    };
    let body = message_body(rest);
    // An enemy named together with one of their spells; on a tie, the longest
    // name wins ("蔚" must not beat a name that contains it).
    let mut best: Option<(usize, usize, usize, usize)> = None; // (name length, enemy, slot, end of spell name)
    for (e, w) in enemies.iter().enumerate() {
        let Some((_, name_len)) = find_any(body, &w.names) else { continue };
        // If both of the enemy's spells are named, keep the one mentioned first.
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
            // A clock later than the message itself: a typed come-back time.
            // Without chat timestamps, anything too long to be a cooldown counts.
            Some(Number::Clock(v)) if said_at.map_or(v > MAX_COOLDOWN, |s| v > s) => PingKind::BackAt(v),
            Some(Number::Clock(v) | Number::Seconds(v)) if (1.0..=MAX_COOLDOWN).contains(&v) => PingKind::Remaining(v),
            Some(_) => return None,
        }
    };
    Some(SpellPing { said_at, enemy, slot, kind })
}

/// Glues back together messages that OCR split over several lines: a line
/// with neither a timestamp nor "Name (Champion):" continues the previous one.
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

    /// Builds a structure event.
    fn ev(name: &str, time: f64, detail: &str) -> LiveEvent {
        LiveEvent { name: name.into(), time, team: String::new(), detail: detail.into() }
    }

    /// Internal building names are parsed into team, lane and turret number.
    #[test]
    fn building_names() {
        assert_eq!(parse_inhib("Barracks_T1_L1"), Some((true, Lane::Top)));
        assert_eq!(parse_inhib("Barracks_T2_C1"), Some((false, Lane::Mid)));
        assert_eq!(parse_inhib("Barracks_T2_R1"), Some((false, Lane::Bot)));
        assert_eq!(parse_inhib("Turret_T1_L_03_A"), None);
        assert_eq!(parse_inhib(""), None);
        assert_eq!(parse_nexus_turret("Turret_T1_C_01_A"), Some((true, 1)));
        assert_eq!(parse_nexus_turret("Turret_T2_C_02_A"), Some((false, 2)));
        // Inhibitor and lane turrets: no respawn.
        assert_eq!(parse_nexus_turret("Turret_T2_C_03_A"), None);
        assert_eq!(parse_nexus_turret("Turret_T1_L_01_A"), None);
        assert_eq!(parse_nexus_turret("Barracks_T1_C1"), None);
    }

    /// Events that are not respawning buildings produce no timer.
    #[test]
    fn no_timer_without_buildings() {
        assert!(objective_timers(&[], 100.0).is_empty());
        let evs = [ev("DragonKill", 400.0, "Fire"), ev("TurretKilled", 500.0, "Turret_T2_L_03_A")];
        assert!(objective_timers(&evs, 600.0).is_empty());
    }

    /// A building destroyed twice only counts from its last destruction, and
    /// elapsed respawns are dropped.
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

    /// Both Nexus turrets of a team are reported in a single slot.
    #[test]
    fn nexus_turrets_share_one_spot() {
        let evs = [
            ev("TurretKilled", 2000.0, "Turret_T2_C_02_A"),
            ev("TurretKilled", 1990.0, "Turret_T2_C_01_A"),
            ev("TurretKilled", 1700.0, "Turret_T1_C_01_A"),
        ];
        let t = objective_timers(&evs, 2010.0);
        assert_eq!(t, vec![ObjTimer { obj: Obj::NexusTurret { blue: false }, at: vec![2170.0, 2180.0] }]);
        // The first one is back, the second remains.
        let t = objective_timers(&evs, 2175.0);
        assert_eq!(t[0].at, vec![2180.0]);
    }

    /// Base cooldowns, haste formula and the Teleport upgrade.
    #[test]
    fn spell_cooldowns() {
        let flash = Spell::Flash.base_cooldown(100.0, 1);
        assert_eq!(spell_cooldown(flash, false, false), 300.0);
        assert!((spell_cooldown(flash, true, false) - 272.727).abs() < 0.01);
        assert!((spell_cooldown(flash, false, true) - 254.237).abs() < 0.01);
        assert!((spell_cooldown(flash, true, true) - 234.375).abs() < 0.01);
        assert_eq!(Spell::Ignite.base_cooldown(100.0, 1), 180.0);
        assert_eq!(Spell::Ghost.base_cooldown(100.0, 1), 240.0);
        // Teleport: 300 s, then Unleashed at 10:00 (330 → 240 s depending on level).
        assert_eq!(Spell::Teleport.base_cooldown(599.0, 9), 300.0);
        assert_eq!(Spell::Teleport.base_cooldown(600.0, 1), 330.0);
        assert_eq!(Spell::Teleport.base_cooldown(900.0, 18), 240.0);
        assert_eq!(Spell::from_key("S12_SummonerTeleportUpgrade"), Some(Spell::Teleport));
        assert_eq!(Spell::from_key("SummonerBoost"), Some(Spell::Cleanse));
        assert_eq!(Spell::from_key("SummonerSmite"), None);
    }

    /// Clock formatting and role abbreviations.
    #[test]
    fn messages() {
        assert_eq!(fmt_clock(872.2), "14:33");
        assert_eq!(fmt_clock(5.0), "0:05");
        assert_eq!(role_short("UTILITY"), Some("supp"));
        assert_eq!(role_short(""), None);
    }

    /// Builds an owned list of words.
    fn w(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    /// Vi (Flash, Smite) and Ezreal (Heal, Flash), with names in Chinese,
    /// French and English as the API gives them depending on the game
    /// language. FIXTURE DATA: these are in-game names, do not translate.
    fn enemies() -> Vec<EnemyWords> {
        vec![
            EnemyWords { names: w(&["蔚", "Vi"]), spells: vec![(0, w(&["闪现", "Saut éclair", "Flash"]))] },
            EnemyWords {
                names: w(&["伊泽瑞尔", "Ezreal"]),
                spells: vec![(0, w(&["治疗术", "Soins", "Heal"])), (1, w(&["闪现", "Saut éclair", "Flash"]))],
            },
        ]
    }

    /// Parses a chat line against the fixture enemies.
    fn ping(line: &str) -> Option<SpellPing> {
        parse_spell_ping(line, &enemies())
    }

    /// The chat lines below reproduce what the game prints in English, French
    /// and Chinese. FIXTURE DATA: they must stay exactly as the game writes
    /// them ("Moi"/"Toi" are just player names).
    #[test]
    fn game_messages_in_three_languages() {
        let used = |said_at, enemy, slot| Some(SpellPing { said_at, enemy, slot, kind: PingKind::Used });
        // Message printed by the game when an ally clicks an enemy's spell.
        assert_eq!(ping("12:05 Moi (Ahri): Vi used Flash"), used(Some(725.0), 0, 0));
        assert_eq!(ping("[12:05] [Équipe] Moi (Ahri) : Vi a utilisé Saut éclair"), used(Some(725.0), 0, 0));
        assert_eq!(ping("00:39 Wushuang (伊 泽 瑞 尔): 蔚 使 用 了 闪 现"), used(Some(39.0), 0, 0));
        assert_eq!(ping("00:41 Wushuang (阿狸)：伊泽瑞尔使用了治疗术"), used(Some(41.0), 1, 0));
        // Plain ping, no verb.
        assert_eq!(ping("03:10 Moi (Ahri): Ezreal Flash"), used(Some(190.0), 1, 1));
        // Chat without timestamps.
        assert_eq!(ping("Moi (Ahri): Ezreal used Heal"), used(None, 1, 0));
        // Remaining cooldown given by the game.
        let rem = |l| ping(l).map(|p| p.kind);
        assert_eq!(rem("03:12 Moi (Ahri): Vi Flash - 298s"), Some(PingKind::Remaining(298.0)));
        assert_eq!(rem("03:12 Moi (Ahri): Vi Saut éclair - 298 sec"), Some(PingKind::Remaining(298.0)));
        assert_eq!(rem("03:12 Wushuang (阿狸): 蔚 闪现 - 298秒"), Some(PingKind::Remaining(298.0)));
        // Ready.
        assert_eq!(rem("15:00 Moi (Ahri): Vi Flash - Ready"), Some(PingKind::Ready));
        assert_eq!(rem("15:00 Moi (Ahri): Vi Saut éclair - Prêt"), Some(PingKind::Ready));
        assert_eq!(rem("15:00 Wushuang (阿狸): 蔚 闪现 - 准备就绪"), Some(PingKind::Ready));
        // Come-back time typed by hand.
        assert_eq!(rem("09:40 Moi (Ahri): vi flash 14:32"), Some(PingKind::BackAt(872.0)));
    }

    /// Lines that mention no enemy spell are not pings (fixture chat lines: data).
    #[test]
    fn unrelated_lines_are_ignored() {
        // A spell the enemy does not have.
        assert_eq!(ping("12:05 Moi (Ahri): Vi used Heal"), None);
        // The author's own champion does not count.
        assert_eq!(ping("01:42 Wushuang (蔚): 闪现 - 120秒"), None);
        // An ally's spell.
        assert_eq!(ping("01:42 Moi (Ahri): Wait For Ahri Flash - 120s"), None);
        assert_eq!(ping("01:42 Moi (Ahri): gg"), None);
        // Impossible cooldown.
        assert_eq!(ping("12:05 Moi (Ahri): Vi Flash - 900s"), None);
    }

    /// A message wrapped over two lines is rebuilt (fixture chat lines in
    /// French, as read by OCR: data).
    #[test]
    fn wrapped_lines_are_joined() {
        let lines = w(&["12:05 Moi (Ahri): Vi a", "utilisé Saut éclair", "12:06 Toi (Jinx): ok", "  "]);
        let j = join_wrapped(&lines);
        assert_eq!(j, w(&["12:05 Moi (Ahri): Vi a utilisé Saut éclair", "12:06 Toi (Jinx): ok"]));
        assert_eq!(ping(&j[0]).map(|p| (p.enemy, p.kind)), Some((0, PingKind::Used)));
    }
}
