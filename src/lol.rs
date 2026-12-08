//! Événements de partie League of Legends via la Live Client Data API locale
//! (https://127.0.0.1:2999, disponible uniquement pendant une partie).
//! Chaque événement est horodaté en temps absolu pour pouvoir être placé sur
//! la timeline de n'importe quelle vidéo (replay, enregistrement, clip).

use crate::db::{Db, GameEvent};
use crate::{paths, titles};
use serde_json::Value;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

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

/// Un joueur de la partie, tel que l'overlay en a besoin.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LivePlayer {
    pub champion: String,
    /// « ORDER » (bleu) ou « CHAOS » (rouge).
    pub team: String,
    /// « TOP », « JUNGLE », « MIDDLE », « BOTTOM », « UTILITY », ou vide (partie sans rôles).
    pub position: String,
    /// Sorts d'invocateur, dans l'ordre du jeu (D puis F).
    pub spells: Vec<LiveSpell>,
    /// Bottes ioniennes de lucidité : réduisent le délai des sorts d'invocateur.
    pub ionian: bool,
    /// Arbre de runes Inspiration (primaire ou secondaire) : la Perspicacité
    /// cosmique est probable (la rune elle-même n'est pas dans l'API).
    pub inspiration: bool,
    pub level: u32,
    /// Identifiant interne (« MonkeyKing ») : nom des images Data Dragon.
    pub champ_id: String,
    /// Nom dans la langue du jeu (« 飞斯 ») : celui des messages du chat.
    pub local_name: String,
}

/// Sort d'invocateur d'un joueur.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LiveSpell {
    /// Clé du jeu : « SummonerFlash », « SummonerDot »…
    pub key: String,
    /// Nom dans la langue du jeu (« 闪现 ») : celui des messages du chat.
    pub name: String,
}

/// Événement d'objectif (dragon, Baron, inhibiteur) en temps de partie.
#[derive(Clone, Debug, PartialEq)]
pub struct LiveEvent {
    pub name: String,
    pub time: f64,
    /// Équipe du tueur, vide si inconnue (sbire, monstre…).
    pub team: String,
    /// Bâtiment détruit : « InhibKilled » ou « TurretKilled » selon l'événement.
    pub detail: String,
}

/// Dernier état connu de la partie en cours.
#[derive(Clone, Debug)]
pub struct LiveSnapshot {
    pub game_time: f64,
    pub at: Instant,
    pub my_team: String,
    pub players: Vec<LivePlayer>,
    pub events: Vec<LiveEvent>,
}

impl LiveSnapshot {
    /// Temps de partie extrapolé depuis la dernière lecture de l'API.
    pub fn now(&self) -> f64 {
        self.game_time + self.at.elapsed().as_secs_f64()
    }

    pub fn enemies(&self) -> impl Iterator<Item = &LivePlayer> {
        let mine = self.my_team.clone();
        self.players.iter().filter(move |p| !mine.is_empty() && p.team != mine)
    }
}

static LIVE: Mutex<Option<LiveSnapshot>> = Mutex::new(None);

/// État de la partie en cours, `None` hors partie ou si l'API ne répond plus.
pub fn live() -> Option<LiveSnapshot> {
    LIVE.lock().ok()?.clone().filter(|s| s.at.elapsed() < Duration::from_secs(5))
}

fn set_live(s: Option<LiveSnapshot>) {
    if let Ok(mut g) = LIVE.lock() {
        *g = s;
    }
}

const IONIAN_BOOTS: i64 = 3158;
/// Arbre de runes Inspiration (Perspicacité cosmique).
const INSPIRATION: i64 = 8300;

fn names_of(p: &Value) -> Vec<String> {
    ["riotIdGameName", "summonerName", "riotId"].iter().map(|k| base_name(str_of(p, k))).filter(|s| !s.is_empty()).collect()
}

/// Extrait de `allgamedata` ce dont l'overlay a besoin.
pub fn parse_snapshot(data: &Value) -> Option<LiveSnapshot> {
    let game_time = data.pointer("/gameData/gameTime").and_then(Value::as_f64)?;
    let me = data.get("activePlayer").map(names_of).unwrap_or_default();
    let mut my_team = String::new();
    let mut names: Vec<(Vec<String>, String)> = Vec::new();
    let mut players = Vec::new();
    for p in data.get("allPlayers").and_then(Value::as_array).into_iter().flatten() {
        let team = str_of(p, "team").to_string();
        let n = names_of(p);
        if my_team.is_empty() && n.iter().any(|x| me.contains(x)) {
            my_team = team.clone();
        }
        let spells = ["summonerSpellOne", "summonerSpellTwo"]
            .iter()
            .filter_map(|k| {
                let s = p.pointer(&format!("/summonerSpells/{k}"))?;
                let key = spell_key(str_of(s, "rawDisplayName"))?;
                Some(LiveSpell { key, name: str_of(s, "displayName").to_string() })
            })
            .collect();
        let inspiration = ["primaryRuneTree", "secondaryRuneTree"]
            .iter()
            .any(|t| p.pointer(&format!("/runes/{t}/id")).and_then(Value::as_i64) == Some(INSPIRATION));
        let level = p.get("level").and_then(Value::as_u64).unwrap_or(1) as u32;
        let ionian = p
            .get("items")
            .and_then(Value::as_array)
            .is_some_and(|a| a.iter().any(|i| i.get("itemID").and_then(Value::as_i64) == Some(IONIAN_BOOTS)));
        let position = match str_of(p, "position") {
            "NONE" => "",
            x => x,
        }
        .to_string();
        let champ_id = str_of(p, "rawChampionName").strip_prefix("game_character_displayname_").unwrap_or("").to_string();
        let local_name = str_of(p, "championName").to_string();
        players.push(LivePlayer {
            champion: champion_name(p),
            team: team.clone(),
            position,
            spells,
            ionian,
            inspiration,
            level,
            champ_id,
            local_name,
        });
        names.push((n, team));
    }
    let team_of = |n: &str| {
        let b = base_name(n);
        names.iter().find(|(ns, _)| ns.contains(&b)).map(|(_, t)| t.clone()).unwrap_or_default()
    };
    let mut events = Vec::new();
    for e in data.pointer("/events/Events").and_then(Value::as_array).into_iter().flatten() {
        let name = str_of(e, "EventName");
        let detail = match name {
            "InhibKilled" => str_of(e, "InhibKilled"),
            "TurretKilled" => str_of(e, "TurretKilled"),
            _ => continue,
        };
        events.push(LiveEvent {
            name: name.to_string(),
            time: e.get("EventTime").and_then(Value::as_f64).unwrap_or(0.0),
            team: team_of(str_of(e, "KillerName")),
            detail: detail.to_string(),
        });
    }
    Some(LiveSnapshot { game_time, at: Instant::now(), my_team, players, events })
}

/// « GeneratedTip_SummonerSpell_SummonerFlash_DisplayName » → « SummonerFlash ».
fn spell_key(raw: &str) -> Option<String> {
    let k = raw.strip_prefix("GeneratedTip_SummonerSpell_")?;
    let k = k.strip_suffix("_DisplayName").unwrap_or(k);
    (!k.is_empty()).then(|| k.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_reads_players_and_objectives() {
        let data = serde_json::json!({
            "gameData": { "gameTime": 812.5 },
            "activePlayer": { "riotIdGameName": "Moi" },
            "allPlayers": [
                { "riotIdGameName": "Moi", "team": "ORDER", "position": "MIDDLE",
                  "rawChampionName": "game_character_displayname_Ahri",
                  "summonerSpells": { "summonerSpellOne": { "rawDisplayName": "GeneratedTip_SummonerSpell_SummonerFlash_DisplayName" },
                                      "summonerSpellTwo": { "rawDisplayName": "GeneratedTip_SummonerSpell_SummonerDot_DisplayName" } },
                  "items": [] },
                { "riotIdGameName": "Eux", "team": "CHAOS", "position": "NONE",
                  "rawChampionName": "game_character_displayname_KogMaw", "championName": "大嘴",
                  "summonerSpells": { "summonerSpellOne": { "rawDisplayName": "GeneratedTip_SummonerSpell_SummonerHeal_DisplayName" },
                                      "summonerSpellTwo": { "rawDisplayName": "GeneratedTip_SummonerSpell_SummonerFlash_DisplayName", "displayName": "闪现" } },
                  "runes": { "keystone": { "id": 8005 }, "primaryRuneTree": { "id": 8000 }, "secondaryRuneTree": { "id": 8300 } },
                  "level": 7,
                  "items": [ { "itemID": 3158 } ] }
            ],
            "events": { "Events": [
                { "EventID": 0, "EventName": "GameStart", "EventTime": 0.0 },
                { "EventID": 1, "EventName": "TurretKilled", "EventTime": 400.0, "TurretKilled": "Turret_T1_C_01_A", "KillerName": "Eux" },
                { "EventID": 2, "EventName": "InhibKilled", "EventTime": 800.0, "InhibKilled": "Barracks_T2_C1", "KillerName": "Moi" }
            ] }
        });
        let s = parse_snapshot(&data).unwrap();
        assert_eq!(s.game_time, 812.5);
        assert_eq!(s.my_team, "ORDER");
        let e: Vec<_> = s.enemies().collect();
        assert_eq!(e.len(), 1);
        assert_eq!(e[0].champion, "Kog'Maw");
        assert_eq!((e[0].champ_id.as_str(), e[0].local_name.as_str()), ("KogMaw", "大嘴"));
        assert!(e[0].ionian && e[0].inspiration);
        assert_eq!(e[0].level, 7);
        let keys: Vec<_> = e[0].spells.iter().map(|s| (s.key.as_str(), s.name.as_str())).collect();
        assert_eq!(keys, [("SummonerHeal", ""), ("SummonerFlash", "闪现")]);
        let me = s.players.iter().find(|p| p.team == "ORDER").unwrap();
        assert!(!me.inspiration && me.level == 1);
        assert_eq!(spell_key("GeneratedTip_SummonerSpell_S12_SummonerTeleportUpgrade_DisplayName").as_deref(), Some("S12_SummonerTeleportUpgrade"));
        assert_eq!(spell_key(""), None);
        assert_eq!(e[0].position, "");
        assert_eq!(s.events.len(), 2);
        assert_eq!(s.events[0].team, "CHAOS");
        assert_eq!(s.events[0].detail, "Turret_T1_C_01_A");
        assert_eq!(s.events[1].detail, "Barracks_T2_C1");
    }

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
        set_live(parse_snapshot(&data));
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
                set_live(None);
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
