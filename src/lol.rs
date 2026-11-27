//! Événements de partie League of Legends via la Live Client Data API locale
//! (https://127.0.0.1:2999, disponible uniquement pendant une partie).
//! Chaque événement est horodaté en temps absolu pour pouvoir être placé sur
//! la timeline de n'importe quelle vidéo (replay, enregistrement, clip).

use crate::db::{Db, GameEvent};
use crate::{paths, titles};
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;

const URL: &str = "https://127.0.0.1:2999/liveclientdata/allgamedata";

fn agent() -> Option<ureq::Agent> {
    let tls = native_tls::TlsConnector::builder()
        .danger_accept_invalid_certs(true) // certificat auto-signé de Riot, uniquement en local
        .build()
        .ok()?;
    Some(ureq::AgentBuilder::new().tls_connector(Arc::new(tls)).timeout(Duration::from_millis(900)).build())
}

fn base_name(s: &str) -> String {
    s.split('#').next().unwrap_or("").trim().to_lowercase()
}

fn str_of<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or("")
}

/// Nom du champion en anglais. `championName` suit la langue du client (en
/// chinois, il s'affichait en carrés) ; `rawChampionName` contient l'identifiant
/// interne, ex. « game_character_displayname_MissFortune ».
fn champion_name(p: &Value) -> String {
    let id = str_of(p, "rawChampionName").strip_prefix("game_character_displayname_").unwrap_or("");
    if id.is_empty() {
        return str_of(p, "championName").to_string();
    }
    pretty_champion(id)
}

fn pretty_champion(id: &str) -> String {
    let special = match id {
        "MonkeyKing" => "Wukong",
        "KogMaw" => "Kog'Maw",
        "Kaisa" => "Kai'Sa",
        "Khazix" => "Kha'Zix",
        "Chogath" => "Cho'Gath",
        "Velkoz" => "Vel'Koz",
        "RekSai" => "Rek'Sai",
        "KSante" => "K'Sante",
        "Belveth" => "Bel'Veth",
        "Nunu" => "Nunu & Willump",
        "Renata" => "Renata Glasc",
        "DrMundo" => "Dr. Mundo",
        "JarvanIV" => "Jarvan IV",
        "FiddleSticks" => "Fiddlesticks",
        "Leblanc" => "LeBlanc",
        _ => "",
    };
    if !special.is_empty() {
        return special.into();
    }
    // « MissFortune » → « Miss Fortune »
    let mut out = String::new();
    let mut prev_lower = false;
    for ch in id.chars() {
        if ch.is_uppercase() && prev_lower {
            out.push(' ');
        }
        prev_lower = ch.is_lowercase();
        out.push(ch);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn champion_names_are_readable() {
        let p = |raw: &str, name: &str| serde_json::json!({ "rawChampionName": raw, "championName": name });
        assert_eq!(champion_name(&p("game_character_displayname_MissFortune", "好运姐")), "Miss Fortune");
        assert_eq!(champion_name(&p("game_character_displayname_Kalista", "克黎思妲")), "Kalista");
        assert_eq!(champion_name(&p("game_character_displayname_KogMaw", "")), "Kog'Maw");
        assert_eq!(champion_name(&p("game_character_displayname_MasterYi", "")), "Master Yi");
        assert_eq!(champion_name(&p("", "Ezreal")), "Ezreal");
    }
}

struct Poller {
    agent: ureq::Agent,
    last_id: i64,
    last_game_time: f64,
    champion_saved: bool,
}

impl Poller {
    fn tick(&mut self) -> Option<Vec<GameEvent>> {
        let data: Value = self.agent.get(URL).call().ok()?.into_json().ok()?;
        let game_time = data.pointer("/gameData/gameTime").and_then(Value::as_f64)?;
        if game_time + 5.0 < self.last_game_time {
            self.last_id = -1; // nouvelle partie
            self.champion_saved = false;
        }
        self.last_game_time = game_time;
        let anchor = crate::util::now_ms() - game_time * 1000.0;

        let active = data.get("activePlayer")?;
        let me_names: Vec<String> = ["riotIdGameName", "summonerName", "riotId"]
            .iter()
            .map(|k| base_name(str_of(active, k)))
            .filter(|s| !s.is_empty())
            .collect();
        let is_me = |n: &str| {
            let n = base_name(n);
            !n.is_empty() && me_names.contains(&n)
        };
        // nom → champion
        let players: Vec<(Vec<String>, String)> = data
            .get("allPlayers")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .map(|p| {
                        let names = ["riotIdGameName", "summonerName", "riotId"]
                            .iter()
                            .map(|k| base_name(str_of(p, k)))
                            .filter(|s| !s.is_empty())
                            .collect();
                        (names, champion_name(p))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let champ = |n: &str| {
            let b = base_name(n);
            players.iter().find(|(names, _)| names.contains(&b)).map(|(_, c)| c.clone()).unwrap_or_else(|| n.to_string())
        };

        let events = data.pointer("/events/Events").and_then(Value::as_array).cloned().unwrap_or_default();
        let mut out = Vec::new();
        if !self.champion_saved {
            let mine = players.iter().find(|(names, c)| !c.is_empty() && names.iter().any(|n| me_names.contains(n)));
            if let Some((_, c)) = mine {
                out.push(GameEvent { ts: crate::util::now_ms(), kind: titles::KIND_CHAMPION.into(), label: c.clone() });
                self.champion_saved = true;
            }
        }
        for e in &events {
            let id = e.get("EventID").and_then(Value::as_i64).unwrap_or(-1);
            if id <= self.last_id {
                continue;
            }
            self.last_id = id;
            let t = e.get("EventTime").and_then(Value::as_f64).unwrap_or(0.0);
            let ts = anchor + t * 1000.0;
            let killer = str_of(e, "KillerName");
            let ev = |kind: &str, label: String| GameEvent { ts, kind: kind.into(), label };
            match str_of(e, "EventName") {
                "ChampionKill" => {
                    let victim = str_of(e, "VictimName");
                    let assisted = e
                        .get("Assisters")
                        .and_then(Value::as_array)
                        .map(|a| a.iter().any(|x| x.as_str().is_some_and(&is_me)))
                        .unwrap_or(false);
                    if is_me(killer) {
                        out.push(ev("kill", format!("Kill · {}", champ(victim))));
                    } else if is_me(victim) {
                        out.push(ev("death", format!("Mort · {}", champ(killer))));
                    } else if assisted {
                        out.push(ev("assist", format!("Assist · {}", champ(victim))));
                    }
                }
                "Multikill" if is_me(killer) => {
                    let label = match e.get("KillStreak").and_then(Value::as_i64).unwrap_or(2) {
                        2 => "Double kill",
                        3 => "Triple kill",
                        4 => "Quadra kill",
                        _ => "Penta kill",
                    };
                    out.push(ev("multikill", label.into()));
                }
                "FirstBlood" if is_me(str_of(e, "Recipient")) => out.push(ev("multikill", "First blood".into())),
                "Ace" if is_me(str_of(e, "Acer")) => out.push(ev("multikill", "Ace".into())),
                "DragonKill" => {
                    let kind = str_of(e, "DragonType");
                    let label = match kind {
                        "" => "Dragon".to_string(),
                        "Elder" => "Dragon ancestral".to_string(),
                        k => format!("Dragon {}", k.to_lowercase()),
                    };
                    out.push(ev("objective", label));
                }
                "BaronKill" => out.push(ev("objective", "Baron Nashor".into())),
                "HeraldKill" => out.push(ev("objective", "Héraut".into())),
                "HordeKill" => out.push(ev("objective", "Larves du Néant".into())),
                "AtakhanKill" => out.push(ev("objective", "Atakhan".into())),
                "TurretKilled" if is_me(killer) => out.push(ev("objective", "Tourelle".into())),
                "InhibKilled" if is_me(killer) => out.push(ev("objective", "Inhibiteur".into())),
                "GameEnd" => match str_of(e, "Result") {
                    "Win" => out.push(ev(titles::KIND_RESULT, "Victoire".into())),
                    "Lose" => out.push(ev(titles::KIND_RESULT, "Défaite".into())),
                    _ => {}
                },
                _ => {}
            }
        }
        Some(out)
    }
}

/// Thread de fond : interroge l'API chaque seconde quand une partie est en cours.
pub fn spawn() {
    std::thread::spawn(|| {
        let Some(agent) = agent() else { return };
        let mut poller = Poller { agent, last_id: -1, last_game_time: 0.0, champion_saved: false };
        loop {
            let in_game = crate::games::running_exes().contains("league of legends.exe");
            if !in_game {
                poller.last_id = -1;
                poller.last_game_time = 0.0;
                poller.champion_saved = false;
                std::thread::sleep(Duration::from_secs(3));
                continue;
            }
            if let Some(evs) = poller.tick() {
                if !evs.is_empty() {
                    if let Ok(db) = Db::open(&paths::get().db) {
                        let _ = db.insert_events(&evs);
                    }
                }
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    });
}
