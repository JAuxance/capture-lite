//! Recommended runes and summoner spells from OP.GG's public champion API,
//! used by the preset editor's "Import from OP.GG" button.
//!
//! Ported from League Akari (MIT): `shared/http-api-axios-helper/opgg` (the
//! endpoints) and `shared/data-adapter/opgg/projection.ts` (the mapping of a
//! rune build to a client page). Akari queries
//! `https://lol-api-champion.op.gg/api/{region}/champions/{mode}/{id}/{position}`
//! without any key; we do the same with the default region `global` and the
//! server's default tier.
//!
//! The response contract is the one Akari documents (verified by Akari on
//! 2026-11-15); it was not checked against the live service from Lookout, so
//! every field is read defensively and a missing one gives a clear error.

use super::{RunePage, Spells};
use crate::i18n::{tr, trf};
use serde_json::Value;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

/// Base URL of OP.GG's champion statistics API.
const BASE: &str = "https://lol-api-champion.op.gg";

/// Region of the statistics (`global` = every server, Akari's default).
const REGION: &str = "global";

/// What OP.GG recommends for a champion in a mode.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Build {
    /// Most played rune page, when the mode has runes.
    pub runes: Option<RunePage>,
    /// Most played pair of spells.
    pub spells: Option<Spells>,
}

/// OP.GG mode and position path segments for a preset key, or `None` when
/// OP.GG has no statistics for it (Ultimate Spellbook). Normal games use the
/// ranked statistics (OP.GG has none for normals). `None` position on a
/// ranked key means "ask OP.GG for the champion's main position".
pub fn route(preset_key: &str) -> Option<(&'static str, Option<&'static str>)> {
    Some(match preset_key {
        "ranked-top" => ("ranked", Some("top")),
        "ranked-jungle" => ("ranked", Some("jungle")),
        "ranked-middle" => ("ranked", Some("mid")),
        "ranked-bottom" => ("ranked", Some("adc")),
        "ranked-utility" => ("ranked", Some("support")),
        "ranked-default" | "normal" => ("ranked", None),
        "aram" => ("aram", Some("none")),
        "urf" => ("urf", Some("none")),
        "nexusblitz" => ("nexus_blitz", Some("none")),
        _ => return None,
    })
}

/// HTTPS agent for the public internet (Windows TLS stack).
fn agent() -> Option<&'static ureq::Agent> {
    static A: OnceLock<Option<ureq::Agent>> = OnceLock::new();
    A.get_or_init(|| {
        let tls = native_tls::TlsConnector::new().ok()?;
        Some(ureq::AgentBuilder::new().tls_connector(Arc::new(tls)).timeout(Duration::from_secs(10)).build())
    })
    .as_ref()
}

/// GET of an OP.GG API path, parsed as JSON.
fn get(path: &str) -> Result<Value, String> {
    let agent = agent().ok_or(tr("TLS is not available"))?;
    let resp = agent.get(&format!("{BASE}{path}")).set("Accept", "application/json").call().map_err(|e| match e {
        ureq::Error::Status(code, _) => trf("OP.GG answered HTTP {code}", &[("code", &code)]),
        e => trf("OP.GG is unreachable: {e}", &[("e", &e)]),
    })?;
    resp.into_json::<Value>().map_err(|e| trf("Unexpected OP.GG answer: {e}", &[("e", &e)]))
}

/// Fetches the recommended build of `champion` for a preset key. Blocking:
/// call from a background thread.
pub fn fetch(champion: i64, preset_key: &str) -> Result<Build, String> {
    let (mode, pos) = route(preset_key).ok_or(tr("OP.GG has no statistics for this mode"))?;
    let pos = match pos {
        Some(p) => p.to_string(),
        None => main_position(champion)?,
    };
    let v = get(&format!("/api/{REGION}/champions/{mode}/{champion}/{pos}"))?;
    let build = parse_build(&v);
    if build.runes.is_none() && build.spells.is_none() {
        return Err(tr("OP.GG has no recommendation for this champion here").into());
    }
    Ok(build)
}

/// Most played position of a champion in ranked (OP.GG position code).
fn main_position(champion: i64) -> Result<String, String> {
    let v = get(&format!("/api/{REGION}/champions/ranked"))?;
    parse_main_position(&v, champion).ok_or_else(|| tr("OP.GG does not list this champion in ranked").into())
}

/// Position code (`top`, `jungle`, `mid`, `adc`, `support`) with the most
/// games for `champion` in the ranked champion list.
pub fn parse_main_position(v: &Value, champion: i64) -> Option<String> {
    let c = v.get("data")?.as_array()?.iter().find(|c| c.get("id").and_then(Value::as_i64) == Some(champion))?;
    let best = c
        .get("positions")?
        .as_array()?
        .iter()
        .max_by_key(|p| p.pointer("/stats/play").and_then(Value::as_i64).unwrap_or(0))?;
    Some(best.get("name")?.as_str()?.to_ascii_lowercase())
}

/// Number of games of a recommendation (to pick the most played).
fn plays(v: &Value) -> i64 {
    v.get("play").and_then(Value::as_i64).unwrap_or(0)
}

/// Integer list of a field.
fn ids(v: &Value, k: &str) -> Vec<i64> {
    v.get(k).and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_i64).collect()).unwrap_or_default()
}

/// Maps a champion details answer (`{data: {runes: [...], summoner_spells:
/// [...]}}`) to a build: the most played rune build and spell pair.
pub fn parse_build(v: &Value) -> Build {
    let data = v.get("data").unwrap_or(v);
    let list = |k: &str| data.get(k).and_then(Value::as_array).cloned().unwrap_or_default();
    let runes = list("runes").iter().max_by_key(|r| plays(r)).and_then(|r| {
        let mut perks = ids(r, "primary_rune_ids");
        perks.extend(ids(r, "secondary_rune_ids"));
        perks.extend(ids(r, "stat_mod_ids"));
        let page = RunePage {
            primary_style_id: r.get("primary_page_id").and_then(Value::as_i64).unwrap_or(0),
            sub_style_id: r.get("secondary_page_id").and_then(Value::as_i64).unwrap_or(0),
            selected_perk_ids: perks,
        };
        page.is_complete().then_some(page)
    });
    let spells = list("summoner_spells").iter().max_by_key(|r| plays(r)).and_then(|r| {
        let ids = ids(r, "ids");
        let sp = Spells { spell1_id: *ids.first()?, spell2_id: *ids.get(1)? };
        sp.is_complete().then_some(sp)
    });
    Build { runes, spells }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn maps_the_most_played_build() {
        let v = json!({"data": {
            "summoner_spells": [{"ids": [4, 12], "play": 10, "win": 5, "pick_rate": 0.1}, {"ids": [4, 14], "play": 90, "win": 50, "pick_rate": 0.9}],
            "runes": [
                {"id": 1, "primary_page_id": 8100, "primary_rune_ids": [8112, 8139, 8138, 8135], "secondary_page_id": 8200,
                 "secondary_rune_ids": [8226, 8210], "stat_mod_ids": [5008, 5008, 5001], "play": 70, "win": 40, "pick_rate": 0.7},
                {"id": 2, "primary_page_id": 8000, "primary_rune_ids": [8005], "secondary_page_id": 8200,
                 "secondary_rune_ids": [], "stat_mod_ids": [], "play": 5, "win": 1, "pick_rate": 0.05}
            ]
        }, "meta": {"version": "16.24"}});
        let b = parse_build(&v);
        let r = b.runes.unwrap();
        assert_eq!((r.primary_style_id, r.sub_style_id), (8100, 8200));
        assert_eq!(r.selected_perk_ids, vec![8112, 8139, 8138, 8135, 8226, 8210, 5008, 5008, 5001]);
        assert_eq!(b.spells, Some(Spells { spell1_id: 4, spell2_id: 14 }));
        assert_eq!(parse_build(&json!({"data": {}})), Build::default());
    }

    #[test]
    fn routes_and_positions() {
        assert_eq!(route("ranked-utility"), Some(("ranked", Some("support"))));
        assert_eq!(route("normal"), Some(("ranked", None)));
        assert_eq!(route("aram"), Some(("aram", Some("none"))));
        assert_eq!(route("ultbook"), None);
        let list = json!({"data": [{"id": 103, "positions": [
            {"name": "TOP", "stats": {"play": 10}}, {"name": "MID", "stats": {"play": 900}}
        ]}]});
        assert_eq!(parse_main_position(&list, 103).as_deref(), Some("mid"));
        assert_eq!(parse_main_position(&list, 1), None);
    }
}
