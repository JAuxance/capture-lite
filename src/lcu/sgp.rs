//! Riot's Service Gateway Proxy (SGP): match history and summoners served
//! by Riot's servers, authenticated with the client's own session tokens.
//!
//! The League client itself calls these services; calling them directly is
//! faster than going through the client's local API and returns richer data
//! (positions, pings, solo kills, detailed timelines). Two tokens are used,
//! both read from the client and kept current by its event stream (see
//! [`super::state::TRACKED`]):
//!
//! | token | client resource | used for |
//! |---|---|---|
//! | entitlements | `/entitlements/v1/token` → `accessToken` | match history (the `match_history` base URL) |
//! | league session | `/lol-league-session/v1/league-session-token` (a JSON string) | everything else (the `common` base URL) |
//!
//! Servers are identified by an "SGP server id" derived from the client's
//! region and RSO platform ([`server_id`]); [`SERVERS`] maps each id to its
//! base URLs. Tencent (China) servers are listed for completeness but are
//! treated as unsupported: their gateways sit behind the Chinese client's
//! own network stack, so [`Sgp::current`] returns `None` for them and the
//! callers fall back to the client's local API.
//!
//! The spectator / game-server ledge (`/gsm/...`) is deliberately not
//! implemented (see the porting brief).
//!
//! Ported from League Akari (MIT): `main/shards/sgp`, `shared/utils/sgp.ts`,
//! `main/shards/akari-api/builtin.ts`.

// Shared API: parts are only used by the ongoing game page (built separately).
#![allow(dead_code)]

use super::api::{Error, Result};
use crate::i18n::tr;
use super::state::s;
use serde_json::Value;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

/// Base URLs of one SGP server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Server {
    /// Server id (`EUW`, `NA1`, `TENCENT_HN1`...).
    pub id: &'static str,
    /// Base URL of the league-session services (summoners, ranked...).
    pub common: &'static str,
    /// Base URL of the match-history services (entitlements token).
    pub match_history: &'static str,
    /// Value put in URLs where the server wants its "sub id" (`EUW1` for
    /// `EUW`), when it differs from the id itself.
    pub region_path_param: Option<&'static str>,
    /// Tencent (China) server: listed but not supported by Lookout.
    pub tencent: bool,
}

impl Server {
    /// Sub id inserted in URLs (`{sub}_{gameId}`, `regions/{sub}`): the
    /// explicit path parameter, the part after `TENCENT_` for Tencent
    /// servers, otherwise the id itself.
    pub fn sub_id(&self) -> &'static str {
        if let Some(p) = self.region_path_param {
            return p;
        }
        match self.id.strip_prefix("TENCENT_") {
            Some(rest) if self.tencent => rest,
            _ => self.id,
        }
    }
}

/// Riot's Asia-Pacific match-history gateway.
const APSE1: &str = "https://apse1-red.pp.sgp.pvp.net";
/// Riot's Americas match-history gateway.
const USW2: &str = "https://usw2-red.pp.sgp.pvp.net";
/// Riot's Europe match-history gateway.
const EUC1: &str = "https://euc1-red.pp.sgp.pvp.net";
/// Riot's North-East Asia match-history gateway.
const APNE1: &str = "https://apne1-red.pp.sgp.pvp.net";

/// Builds a Riot-published server entry.
const fn riot(id: &'static str, common: &'static str, match_history: &'static str, sub: Option<&'static str>) -> Server {
    Server { id, common, match_history, region_path_param: sub, tencent: false }
}

/// Builds a Tencent server entry (same URL for both services).
const fn tencent(id: &'static str, url: &'static str) -> Server {
    Server { id, common: url, match_history: url, region_path_param: None, tencent: true }
}

/// Every known server (Akari's built-in table).
pub const SERVERS: &[Server] = &[
    tencent("TENCENT_HN1", "https://hn1-k8s-sgp.lol.qq.com:21019"),
    tencent("TENCENT_HN10", "https://hn10-k8s-sgp.lol.qq.com:21019"),
    tencent("TENCENT_TJ100", "https://tj100-sgp.lol.qq.com:21019"),
    tencent("TENCENT_TJ101", "https://tj101-sgp.lol.qq.com:21019"),
    tencent("TENCENT_NJ100", "https://nj100-sgp.lol.qq.com:21019"),
    tencent("TENCENT_GZ100", "https://gz100-sgp.lol.qq.com:21019"),
    tencent("TENCENT_CQ100", "https://cq100-sgp.lol.qq.com:21019"),
    tencent("TENCENT_BGP2", "https://bgp2-k8s-sgp.lol.qq.com:21019"),
    tencent("TENCENT_PBE", "https://pbe-sgp.lol.qq.com:21019"),
    tencent("TENCENT_PREPBE", "https://prepbe-sgp.lol.qq.com:21019"),
    riot("TW2", "https://tw2-red.lol.sgp.pvp.net", APSE1, None),
    riot("SG2", "https://sg2-red.lol.sgp.pvp.net", APSE1, None),
    riot("PH2", "https://ph2-red.lol.sgp.pvp.net", APSE1, None),
    riot("VN2", "https://vn2-red.lol.sgp.pvp.net", APSE1, None),
    riot("TH2", "https://th2-red.lol.sgp.pvp.net", APSE1, None),
    riot("OC1", "https://oce-red.lol.sgp.pvp.net", APSE1, None),
    riot("PBE", "https://pbe-red.lol.sgp.pvp.net", USW2, Some("PBE1")),
    riot("EUW", "https://euw-red.lol.sgp.pvp.net", EUC1, Some("EUW1")),
    riot("JP", "https://jp-red.lol.sgp.pvp.net", APNE1, Some("JP1")),
    riot("KR", "https://kr-red.lol.sgp.pvp.net", APNE1, None),
    riot("RU", "https://ru-red.lol.sgp.pvp.net", EUC1, None),
    riot("TR1", "https://tr-red.lol.sgp.pvp.net", EUC1, None),
    riot("BR1", "https://br-red.lol.sgp.pvp.net", USW2, None),
    riot("LA1", "https://lan-red.lol.sgp.pvp.net", USW2, None),
    riot("LA2", "https://las-red.lol.sgp.pvp.net", USW2, None),
    riot("NA1", "https://na-red.lol.sgp.pvp.net", USW2, None),
];

/// Queues whose match history SGP can filter by tag (`q_{id}`), in the
/// order Akari offers them.
pub const SUPPORTED_QUEUES: &[i64] = &[420, 440, 430, 450, 480, 1700, 1750, 490, 1900, 900, 2300, 2400, 4210, 4220, 4240, 4250, 4260];

/// SGP server id of a client from its `--region` and `--rso_platform_id`.
///
/// Both are upper-cased; an empty region gives `""`; Tencent clients give
/// `TENCENT_<PLATFORM>`; a few region codes the client emits are mapped to
/// the ids of [`SERVERS`] (`NA` → `NA1`, `EUW1` → `EUW`...).
pub fn server_id(region: &str, rso_platform: &str) -> String {
    let r = region.trim().to_ascii_uppercase();
    let p = rso_platform.trim().to_ascii_uppercase();
    if r.is_empty() {
        return String::new();
    }
    if r == "TENCENT" {
        return format!("TENCENT_{p}");
    }
    let alias = match r.as_str() {
        "NA" => "NA1",
        "BR" => "BR1",
        "TR" => "TR1",
        "LAN" => "LA1",
        "LAS" => "LA2",
        "OCE" => "OC1",
        "EUW1" => "EUW",
        "JP1" => "JP",
        other => other,
    };
    alias.to_string()
}

/// Server of an id (case-insensitive), `None` when unknown.
pub fn server(id: &str) -> Option<&'static Server> {
    SERVERS.iter().find(|s| s.id.eq_ignore_ascii_case(id))
}

/// Which token a request needs (also selects the base URL).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Token {
    /// Entitlements access token → `match_history` base URL.
    Entitlements,
    /// League session token → `common` base URL.
    LeagueSession,
}

/// HTTPS agent for Riot's servers (real certificates, verified).
fn agent() -> &'static ureq::Agent {
    static A: OnceLock<ureq::Agent> = OnceLock::new();
    A.get_or_init(|| {
        let mut b = ureq::AgentBuilder::new().timeout_connect(Duration::from_secs(5)).timeout(Duration::from_secs(20));
        // ureq is built with the native-tls feature only: it needs a connector.
        if let Ok(tls) = native_tls::TlsConnector::new() {
            b = b.tls_connector(Arc::new(tls));
        }
        b.build()
    })
}

/// Why SGP cannot be used right now (`None` when it can). Shown in the UI
/// next to the source, and used to decide the LCU fallback.
pub fn unavailable_reason() -> Option<&'static str> {
    match Sgp::current() {
        Some(_) => None,
        None => {
            let creds = super::shared().creds.clone();
            let Some(c) = creds else { return Some(tr("not connected to the League client")) };
            match server(&server_id(&c.region, &c.platform)) {
                None => Some(tr("this server is not supported by Riot's match history service")),
                Some(s) if s.tencent => Some(tr("Tencent servers are not supported")),
                Some(_) => Some(tr("the client has not provided its session tokens yet")),
            }
        }
    }
}

/// Client for one SGP server, holding the tokens of the connected account.
/// Cheap to build; build a fresh one per batch of requests so tokens stay
/// current.
#[derive(Clone, Debug)]
pub struct Sgp {
    server: &'static Server,
    entitlements: String,
    league_session: String,
}

impl Sgp {
    /// Client for the connected account's own server. `None` when not
    /// connected, when the server is unknown or Tencent, or when either
    /// token is missing (the client publishes them shortly after login).
    pub fn current() -> Option<Sgp> {
        let creds = super::shared().creds.clone()?;
        let id = server_id(&creds.region, &creds.platform);
        let st = super::snapshot();
        Sgp::build(&id, st.get("/entitlements/v1/token"), st.get("/lol-league-session/v1/league-session-token"))
    }

    /// Builds a client from the two raw token resources (testable core of
    /// [`Sgp::current`]).
    fn build(server_id: &str, entitlements: Option<&Value>, league_session: Option<&Value>) -> Option<Sgp> {
        let server = server(server_id).filter(|s| !s.tencent)?;
        let entitlements = entitlements.map(|v| s(v, "accessToken").to_string()).filter(|t| !t.is_empty())?;
        let league_session = league_session.and_then(Value::as_str).map(str::to_string).filter(|t| !t.is_empty())?;
        Some(Sgp { server, entitlements, league_session })
    }

    /// Same tokens, another server (cross-region lookups). `None` when that
    /// server is unknown or Tencent.
    pub fn with_server(&self, id: &str) -> Option<Sgp> {
        let server = server(id).filter(|s| !s.tencent)?;
        Some(Sgp { server, ..self.clone() })
    }

    /// The server this client talks to.
    pub fn server(&self) -> &'static Server {
        self.server
    }

    /// Full URL of `path` for the base URL that goes with `token`.
    fn url(&self, token: Token, path: &str) -> String {
        let base = match token {
            Token::Entitlements => self.server.match_history,
            Token::LeagueSession => self.server.common,
        };
        format!("{base}{path}")
    }

    /// Sends a request and parses the JSON answer (`Null` when empty).
    fn request(&self, method: &str, token: Token, path: &str, body: Option<&Value>) -> Result<Value> {
        let bearer = match token {
            Token::Entitlements => &self.entitlements,
            Token::LeagueSession => &self.league_session,
        };
        let req = agent()
            .request(method, &self.url(token, path))
            .set("Authorization", &format!("Bearer {bearer}"))
            .set("Accept", "application/json");
        // `send_json` serialises the whole body first and sends it with a
        // Content-Length, which the summoner ledge requires (it rejects
        // chunked bodies; Akari's "force stream collect").
        let res = match body {
            Some(b) => req.send_json(b),
            None => req.call(),
        };
        match res {
            Ok(r) => {
                let text = r.into_string().map_err(|e| Error::Net(e.to_string()))?;
                if text.trim().is_empty() {
                    Ok(Value::Null)
                } else {
                    serde_json::from_str(&text).map_err(|e| Error::Net(format!("invalid SGP answer: {e}")))
                }
            }
            Err(ureq::Error::Status(code, r)) => Err(Error::Status(code, r.into_string().unwrap_or_default())),
            Err(e) => Err(Error::Net(e.to_string())),
        }
    }

    /// Match list of a player (`SgpMatchHistoryLol`: `{games: [{metadata,
    /// json}]}`), newest first. `tag` filters by queue: `q_420`, `ranked`,
    /// `normal`; several tags are combined with `AND`.
    pub fn match_history(&self, puuid: &str, start: usize, count: usize, tag: Option<&str>) -> Result<Value> {
        let mut path = format!("/match-history-query/v1/products/lol/player/{}/SUMMARY?startIndex={start}&count={count}", super::api::enc(puuid));
        if let Some(t) = tag.filter(|t| !t.is_empty()) {
            path.push_str(&format!("&tag={}&tagsQueryType=AND", super::api::enc(t)));
        }
        self.request("GET", Token::Entitlements, &path, None)
    }

    /// One game's summary (`SgpGameSummaryLol`: `{metadata, json}`).
    pub fn game_summary(&self, game_id: i64) -> Result<Value> {
        let path = format!("/match-history-query/v1/products/lol/{}_{game_id}/SUMMARY", self.server.sub_id());
        self.request("GET", Token::Entitlements, &path, None)
    }

    /// One game's timeline (`SgpGameDetailsLol`: `{metadata, json: {frames,
    /// participants}}`).
    pub fn game_details(&self, game_id: i64) -> Result<Value> {
        let path = format!("/match-history-query/v1/products/lol/{}_{game_id}/DETAILS", self.server.sub_id());
        self.request("GET", Token::Entitlements, &path, None)
    }

    /// Summoners of several players (`SgpSummonerLol[]`: `puuid`, `name`,
    /// `level`, `profileIconId`, `privacy`...). No Riot ID in the answer.
    pub fn summoners(&self, puuids: &[String]) -> Result<Value> {
        let path = format!("/summoner-ledge/v1/regions/{}/summoners/puuids", self.server.sub_id());
        let body = Value::Array(puuids.iter().map(|p| Value::String(p.clone())).collect());
        self.request("POST", Token::LeagueSession, &path, Some(&body))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn resolves_server_ids() {
        assert_eq!(server_id("", "EUW1"), "");
        assert_eq!(server_id("euw", "EUW1"), "EUW");
        assert_eq!(server_id("EUW1", ""), "EUW");
        assert_eq!(server_id("NA", "NA1"), "NA1");
        assert_eq!(server_id("LAN", "LA1"), "LA1");
        assert_eq!(server_id("LAS", "LA2"), "LA2");
        assert_eq!(server_id("OCE", "OC1"), "OC1");
        assert_eq!(server_id("JP1", ""), "JP");
        assert_eq!(server_id("KR", "KR"), "KR");
        assert_eq!(server_id("tencent", "hn1"), "TENCENT_HN1");
    }

    #[test]
    fn sub_ids() {
        assert_eq!(server("EUW").unwrap().sub_id(), "EUW1");
        assert_eq!(server("na1").unwrap().sub_id(), "NA1");
        assert_eq!(server("TENCENT_HN1").unwrap().sub_id(), "HN1");
        assert_eq!(server("PBE").unwrap().sub_id(), "PBE1");
        assert!(server("XX9").is_none());
    }

    #[test]
    fn every_server_table_entry_is_well_formed() {
        for s in SERVERS {
            assert!(s.common.starts_with("https://"), "{}", s.id);
            assert!(s.match_history.starts_with("https://"), "{}", s.id);
            assert_eq!(s.tencent, s.id.starts_with("TENCENT_"));
        }
    }

    #[test]
    fn builds_only_with_both_tokens_and_a_supported_server() {
        let ent = json!({"accessToken": "abc", "token": "x"});
        let ls = json!("sess");
        let c = Sgp::build("EUW", Some(&ent), Some(&ls)).unwrap();
        assert_eq!(c.url(Token::Entitlements, "/p"), "https://euc1-red.pp.sgp.pvp.net/p");
        assert_eq!(c.url(Token::LeagueSession, "/p"), "https://euw-red.lol.sgp.pvp.net/p");
        assert!(Sgp::build("EUW", Some(&ent), None).is_none());
        assert!(Sgp::build("EUW", None, Some(&ls)).is_none());
        assert!(Sgp::build("EUW", Some(&json!({"accessToken": ""})), Some(&ls)).is_none());
        assert!(Sgp::build("TENCENT_HN1", Some(&ent), Some(&ls)).is_none());
        assert!(Sgp::build("NOPE", Some(&ent), Some(&ls)).is_none());
        let kr = c.with_server("KR").unwrap();
        assert_eq!(kr.server().id, "KR");
        assert!(c.with_server("TENCENT_HN1").is_none());
    }
}
