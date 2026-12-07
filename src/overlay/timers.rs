//! Calcul des timers (objectifs, Flash) à partir de l'état de la partie.
//! Logique pure, sans fenêtre : testée ci-dessous.

use crate::lol::LiveEvent;

pub const DRAGON_FIRST: f64 = 300.0;
pub const DRAGON_RESPAWN: f64 = 300.0;
pub const ELDER_RESPAWN: f64 = 360.0;
pub const BARON_RESPAWN: f64 = 360.0;
pub const INHIB_RESPAWN: f64 = 300.0;
pub const FLASH_BASE: f64 = 300.0;
/// Accélération des sorts d'invocateur.
pub const IONIAN_HASTE: f64 = 10.0;
pub const COSMIC_HASTE: f64 = 18.0;
/// Dragons nécessaires à une équipe pour l'âme (le suivant est l'Ancien).
const SOUL_DRAGONS: usize = 4;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Lane {
    Top,
    Mid,
    Bot,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Obj {
    Baron,
    Dragon,
    Elder,
    /// `blue` : inhibiteur de l'équipe bleue (ORDER).
    Inhib { blue: bool, lane: Lane },
}

impl Obj {
    pub fn short(self) -> &'static str {
        match self {
            Obj::Baron => "Nashor",
            Obj::Dragon => "Drake",
            Obj::Elder => "Ancien",
            Obj::Inhib { .. } => "",
        }
    }

    /// Position sur la minimap, de 0 à 1 (x vers la droite, y vers le bas ;
    /// base bleue en bas à gauche).
    pub fn map_pos(self) -> (f32, f32) {
        match self {
            // Juste sous l'icône de la fosse (relevé sur une vraie minimap).
            Obj::Baron => (0.29, 0.40),
            Obj::Dragon | Obj::Elder => (0.70, 0.71),
            Obj::Inhib { blue: true, lane: Lane::Top } => (0.079, 0.760),
            Obj::Inhib { blue: true, lane: Lane::Mid } => (0.215, 0.784),
            Obj::Inhib { blue: true, lane: Lane::Bot } => (0.232, 0.917),
            Obj::Inhib { blue: false, lane: Lane::Top } => (0.757, 0.080),
            Obj::Inhib { blue: false, lane: Lane::Mid } => (0.780, 0.215),
            Obj::Inhib { blue: false, lane: Lane::Bot } => (0.915, 0.239),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct ObjTimer {
    pub obj: Obj,
    /// Temps de partie de l'apparition.
    pub at: f64,
}

/// « Barracks_T1_L1 » → inhibiteur bleu du haut. T1 = ORDER, T2 = CHAOS ;
/// L = top, C = mid, R = bot.
pub fn parse_inhib(name: &str) -> Option<(bool, Lane)> {
    let mut parts = name.split('_');
    if parts.next()? != "Barracks" {
        return None;
    }
    let blue = match parts.next()? {
        "T1" => true,
        "T2" => false,
        _ => return None,
    };
    let lane = match parts.next()?.chars().next()? {
        'L' => Lane::Top,
        'C' => Lane::Mid,
        'R' => Lane::Bot,
        _ => return None,
    };
    Some((blue, lane))
}

/// Timers en cours au temps `now` (apparitions encore à venir).
pub fn objective_timers(events: &[LiveEvent], now: f64) -> Vec<ObjTimer> {
    let mut out = Vec::new();

    // Dragons : le prochain est l'Ancien dès qu'une équipe a l'âme.
    let mut order = 0;
    let mut chaos = 0;
    let mut last_dragon: Option<f64> = None;
    for e in events.iter().filter(|e| e.name == "DragonKill") {
        if e.detail != "Elder" {
            match e.team.as_str() {
                "ORDER" => order += 1,
                "CHAOS" => chaos += 1,
                _ => {}
            }
        }
        last_dragon = Some(last_dragon.map_or(e.time, |t: f64| t.max(e.time)));
    }
    let elder_next = order >= SOUL_DRAGONS || chaos >= SOUL_DRAGONS;
    let dragon = match last_dragon {
        Some(t) if elder_next => Some(ObjTimer { obj: Obj::Elder, at: t + ELDER_RESPAWN }),
        Some(t) => Some(ObjTimer { obj: Obj::Dragon, at: t + DRAGON_RESPAWN }),
        None => Some(ObjTimer { obj: Obj::Dragon, at: DRAGON_FIRST }),
    };
    out.extend(dragon);

    if let Some(t) = events.iter().filter(|e| e.name == "BaronKill").map(|e| e.time).reduce(f64::max) {
        out.push(ObjTimer { obj: Obj::Baron, at: t + BARON_RESPAWN });
    }

    // Inhibiteurs : le dernier tué de chaque emplacement.
    let mut inhibs: Vec<ObjTimer> = Vec::new();
    for e in events.iter().filter(|e| e.name == "InhibKilled") {
        let Some((blue, lane)) = parse_inhib(&e.detail) else { continue };
        let obj = Obj::Inhib { blue, lane };
        let at = e.time + INHIB_RESPAWN;
        match inhibs.iter_mut().find(|t| t.obj == obj) {
            Some(t) => t.at = t.at.max(at),
            None => inhibs.push(ObjTimer { obj, at }),
        }
    }
    out.extend(inhibs);

    out.retain(|t| t.at > now);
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

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(name: &str, time: f64, team: &str, detail: &str) -> LiveEvent {
        LiveEvent { name: name.into(), time, team: team.into(), detail: detail.into() }
    }

    #[test]
    fn inhib_names() {
        assert_eq!(parse_inhib("Barracks_T1_L1"), Some((true, Lane::Top)));
        assert_eq!(parse_inhib("Barracks_T2_C1"), Some((false, Lane::Mid)));
        assert_eq!(parse_inhib("Barracks_T2_R1"), Some((false, Lane::Bot)));
        assert_eq!(parse_inhib("Turret_T1_L_03_A"), None);
        assert_eq!(parse_inhib(""), None);
    }

    #[test]
    fn first_dragon_then_respawn() {
        assert_eq!(objective_timers(&[], 100.0), vec![ObjTimer { obj: Obj::Dragon, at: 300.0 }]);
        assert!(objective_timers(&[], 301.0).is_empty());
        let t = objective_timers(&[ev("DragonKill", 400.0, "ORDER", "Fire")], 500.0);
        assert_eq!(t, vec![ObjTimer { obj: Obj::Dragon, at: 700.0 }]);
    }

    #[test]
    fn soul_makes_next_dragon_elder() {
        let evs: Vec<_> = (0..4).map(|i| ev("DragonKill", 400.0 + i as f64 * 310.0, "CHAOS", "Water")).collect();
        let t = objective_timers(&evs, 1400.0);
        assert_eq!(t, vec![ObjTimer { obj: Obj::Elder, at: 1330.0 + ELDER_RESPAWN }]);
        // 3 dragons chacun : pas d'âme.
        let mixed: Vec<_> = (0..6).map(|i| ev("DragonKill", i as f64 * 310.0, if i % 2 == 0 { "ORDER" } else { "CHAOS" }, "Air")).collect();
        assert_eq!(objective_timers(&mixed, 1600.0)[0].obj, Obj::Dragon);
    }

    #[test]
    fn baron_and_inhibs() {
        let evs = [
            ev("BaronKill", 1300.0, "ORDER", ""),
            ev("InhibKilled", 1500.0, "ORDER", "Barracks_T2_C1"),
            ev("InhibKilled", 1520.0, "ORDER", "Barracks_T2_C1"),
            ev("InhibKilled", 1000.0, "CHAOS", "Barracks_T1_L1"),
            ev("DragonKill", 1400.0, "ORDER", "Earth"),
        ];
        let t = objective_timers(&evs, 1550.0);
        assert!(t.contains(&ObjTimer { obj: Obj::Baron, at: 1660.0 }));
        assert!(t.contains(&ObjTimer { obj: Obj::Inhib { blue: false, lane: Lane::Mid }, at: 1820.0 }));
        assert!(t.contains(&ObjTimer { obj: Obj::Dragon, at: 1700.0 }));
        // L'inhibiteur bleu du haut est déjà revenu (1300 s).
        assert!(!t.iter().any(|x| x.obj == Obj::Inhib { blue: true, lane: Lane::Top }));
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
}
