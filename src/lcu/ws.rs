//! Event stream of the League client (WAMP 1.0 over a local WebSocket).
//!
//! After connecting we subscribe to `OnJsonApiEvent`, which delivers every
//! change of every API resource as `[8, "OnJsonApiEvent", {uri, eventType, data}]`.

use super::api::{local_tls, Lcu};
use serde_json::Value;
use std::net::TcpStream;
use std::sync::mpsc::Sender;
use tungstenite::client::IntoClientRequest;
use tungstenite::{Connector, Message};

/// Kind of change reported by the client.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Create,
    Update,
    Delete,
}

/// One change of an API resource.
#[derive(Clone, Debug)]
pub struct Event {
    /// Resource path, e.g. `/lol-gameflow/v1/gameflow-phase`.
    pub uri: String,
    pub kind: Kind,
    /// New value (`Null` on delete).
    pub data: Value,
}

/// Parses one WAMP frame; `None` for anything that is not a JSON API event.
pub fn parse(text: &str) -> Option<Event> {
    let v: Value = serde_json::from_str(text).ok()?;
    let arr = v.as_array()?;
    if arr.first()?.as_i64()? != 8 {
        return None;
    }
    let ev = arr.get(2)?;
    let kind = match ev.get("eventType")?.as_str()? {
        "Create" => Kind::Create,
        "Delete" => Kind::Delete,
        _ => Kind::Update,
    };
    Some(Event { uri: ev.get("uri")?.as_str()?.to_string(), kind, data: ev.get("data").cloned().unwrap_or(Value::Null) })
}

/// Handle that closes the socket from another thread.
pub struct Closer(TcpStream);

impl Closer {
    pub fn close(&self) {
        let _ = self.0.shutdown(std::net::Shutdown::Both);
    }
}

/// Connects, subscribes and starts a reader thread that forwards events to
/// `tx`. The thread ends (dropping `tx`) when the socket closes.
pub fn connect(port: u16, api: &Lcu, tx: Sender<Event>) -> Result<Closer, String> {
    let tcp = TcpStream::connect(("127.0.0.1", port)).map_err(|e| e.to_string())?;
    let closer = Closer(tcp.try_clone().map_err(|e| e.to_string())?);
    let mut req = format!("wss://127.0.0.1:{port}/").into_client_request().map_err(|e| e.to_string())?;
    req.headers_mut().insert("Authorization", api.auth_header().parse().map_err(|_| crate::i18n::tr("Bad authorization header").to_string())?);
    let tls = local_tls().ok_or(crate::i18n::tr("TLS is not available"))?;
    let (mut sock, _) =
        tungstenite::client_tls_with_config(req, tcp, None, Some(Connector::NativeTls(tls))).map_err(|e| e.to_string())?;
    sock.send(Message::Text(r#"[5,"OnJsonApiEvent"]"#.into())).map_err(|e| e.to_string())?;
    std::thread::Builder::new()
        .name("lcu-ws".into())
        .spawn(move || loop {
            match sock.read() {
                Ok(Message::Text(t)) => {
                    if let Some(ev) = parse(&t) {
                        if tx.send(ev).is_err() {
                            break;
                        }
                    }
                }
                Ok(Message::Close(_)) | Err(_) => break,
                Ok(_) => {}
            }
        })
        .map_err(|e| e.to_string())?;
    Ok(closer)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_json_api_event() {
        let ev = parse(r#"[8,"OnJsonApiEvent",{"data":"ChampSelect","eventType":"Update","uri":"/lol-gameflow/v1/gameflow-phase"}]"#).unwrap();
        assert_eq!(ev.uri, "/lol-gameflow/v1/gameflow-phase");
        assert_eq!(ev.kind, Kind::Update);
        assert_eq!(ev.data, "ChampSelect");
        assert!(parse(r#"[0,"abc",1,"server"]"#).is_none());
    }
}
