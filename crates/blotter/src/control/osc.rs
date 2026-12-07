//! OSC over UDP, for show control apps (TouchOSC, QLab, Chataigne, ...).
//!
//! Addresses (numbers count from 1; names match case-insensitively):
//!
//! | Address | Arguments | |
//! |---|---|---|
//! | `/blotter/scene` | number or name, optional fade seconds | change scene |
//! | `/blotter/scene/next`, `/blotter/scene/previous` | | step through the scenes |
//! | `/blotter/master` | 0..1 | master level |
//! | `/blotter/blackout` | 1 / 0, none to toggle | blackout |
//! | `/blotter/fade` | seconds | fade time for scene changes |
//! | `/blotter/cycle` | 1 / 0, none to toggle | automatic scene changes |
//! | `/blotter/surface/<number or name>/opacity` | 0..1 | |
//! | `/blotter/surface/<number or name>/visible` | 1 / 0 | |
//! | `/blotter/video/restart` | | restart every video together |

use std::net::UdpSocket;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use rosc::{OscMessage, OscPacket, OscType};

/// A scene or surface: by number in its list (from 1) or by name.
#[derive(Clone, Debug, PartialEq)]
pub enum Ref {
    Number(usize),
    Name(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum OscCommand {
    Scene(Ref, Option<f32>),
    Step(isize),
    Master(f32),
    /// `None` toggles.
    Blackout(Option<bool>),
    Fade(f32),
    /// Automatic scene changes on or off; `None` toggles.
    Cycle(Option<bool>),
    Opacity(Ref, f32),
    Visible(Ref, bool),
    RestartVideos,
}

/// A running OSC listener. Dropping it stops it.
pub struct OscServer {
    pub port: u16,
    stop: Arc<AtomicBool>,
}

impl OscServer {
    /// Listens on `port` on every network interface, calling `on_command`
    /// from its own thread.
    pub fn start(
        port: u16,
        on_command: impl Fn(OscCommand) + Send + 'static,
    ) -> Result<Self, String> {
        let socket = UdpSocket::bind(("0.0.0.0", port))
            .map_err(|e| format!("can't listen on UDP port {port}: {e}"))?;
        // Wake up now and then to notice being stopped.
        socket
            .set_read_timeout(Some(Duration::from_millis(250)))
            .map_err(|e| e.to_string())?;
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        std::thread::Builder::new()
            .name("blotter-osc".into())
            .spawn(move || {
                let mut buf = [0u8; rosc::decoder::MTU];
                while !stopped.load(Ordering::Relaxed) {
                    let Ok((n, from)) = socket.recv_from(&mut buf) else {
                        continue;
                    };
                    match rosc::decoder::decode_udp(&buf[..n]) {
                        Ok((_, packet)) => {
                            for msg in messages(packet) {
                                match parse(&msg) {
                                    Some(cmd) => on_command(cmd),
                                    None => log::debug!("OSC from {from}: ignored {msg:?}"),
                                }
                            }
                        }
                        Err(e) => log::debug!("OSC from {from}: unreadable packet: {e:?}"),
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        log::info!("listening for OSC on UDP port {port}");
        Ok(Self { port, stop })
    }
}

impl Drop for OscServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// The messages in a packet, bundles unpacked.
fn messages(packet: OscPacket) -> Vec<OscMessage> {
    match packet {
        OscPacket::Message(m) => vec![m],
        OscPacket::Bundle(b) => b.content.into_iter().flat_map(messages).collect(),
    }
}

fn number(arg: &OscType) -> Option<f32> {
    match *arg {
        OscType::Int(i) => Some(i as f32),
        OscType::Long(i) => Some(i as f32),
        OscType::Float(f) => Some(f),
        OscType::Double(f) => Some(f as f32),
        OscType::Bool(b) => Some(f32::from(u8::from(b))),
        _ => None,
    }
    .filter(|v| v.is_finite())
}

fn reference(text: &str) -> Ref {
    match text.parse::<usize>() {
        Ok(n) => Ref::Number(n),
        Err(_) => Ref::Name(text.to_owned()),
    }
}

/// Decodes `/blotter/...` messages. Anything else is `None`.
pub fn parse(msg: &OscMessage) -> Option<OscCommand> {
    let path: Vec<&str> = msg.addr.trim_matches('/').split('/').collect();
    let first = msg.args.first();
    let value = first.and_then(number);
    // Buttons send 1 when pressed and 0 when released: act on the press.
    let pressed = value.is_none_or(|v| v >= 0.5);
    Some(match path.as_slice() {
        ["blotter", "scene"] => {
            let scene = match first? {
                OscType::String(s) => reference(s),
                other => Ref::Number(number(other)? as usize),
            };
            OscCommand::Scene(scene, msg.args.get(1).and_then(number))
        }
        ["blotter", "scene", "next"] if pressed => OscCommand::Step(1),
        ["blotter", "scene", "previous"] if pressed => OscCommand::Step(-1),
        ["blotter", "master"] => OscCommand::Master(value?.clamp(0.0, 1.0)),
        ["blotter", "blackout"] => OscCommand::Blackout(value.map(|v| v >= 0.5)),
        ["blotter", "fade"] => OscCommand::Fade(value?.max(0.0)),
        ["blotter", "cycle"] => OscCommand::Cycle(value.map(|v| v >= 0.5)),
        ["blotter", "surface", surface, "opacity"] => {
            OscCommand::Opacity(reference(surface), value?.clamp(0.0, 1.0))
        }
        ["blotter", "surface", surface, "visible"] => {
            OscCommand::Visible(reference(surface), value? >= 0.5)
        }
        ["blotter", "video", "restart"] if pressed => OscCommand::RestartVideos,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(addr: &str, args: Vec<OscType>) -> OscMessage {
        OscMessage {
            addr: addr.into(),
            args,
        }
    }

    #[test]
    fn parses_addresses() {
        assert_eq!(
            parse(&msg("/blotter/scene", vec![OscType::Int(2)])),
            Some(OscCommand::Scene(Ref::Number(2), None))
        );
        assert_eq!(
            parse(&msg(
                "/blotter/scene",
                vec![OscType::String("Intro".into()), OscType::Float(4.0)]
            )),
            Some(OscCommand::Scene(Ref::Name("Intro".into()), Some(4.0)))
        );
        assert_eq!(
            parse(&msg("/blotter/scene/next", vec![])),
            Some(OscCommand::Step(1))
        );
        // A button's release does nothing.
        assert_eq!(
            parse(&msg("/blotter/scene/next", vec![OscType::Float(0.0)])),
            None
        );
        assert_eq!(
            parse(&msg("/blotter/master", vec![OscType::Float(1.5)])),
            Some(OscCommand::Master(1.0))
        );
        assert_eq!(
            parse(&msg("/blotter/blackout", vec![])),
            Some(OscCommand::Blackout(None))
        );
        assert_eq!(
            parse(&msg(
                "/blotter/surface/Wall/opacity",
                vec![OscType::Double(0.25)]
            )),
            Some(OscCommand::Opacity(Ref::Name("Wall".into()), 0.25))
        );
        assert_eq!(
            parse(&msg("/blotter/surface/2/visible", vec![OscType::Int(0)])),
            Some(OscCommand::Visible(Ref::Number(2), false))
        );
        assert_eq!(
            parse(&msg("/blotter/video/restart", vec![])),
            Some(OscCommand::RestartVideos)
        );
        assert_eq!(parse(&msg("/other/thing", vec![])), None);
        assert_eq!(parse(&msg("/blotter/master", vec![])), None);
    }

    #[test]
    fn receives_over_udp() {
        let (tx, rx) = std::sync::mpsc::channel();
        // Port 0 can't be used: pick a free one first.
        let port = UdpSocket::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let server = OscServer::start(port, move |c| {
            let _ = tx.send(c);
        })
        .unwrap();
        let packet = rosc::encoder::encode(&OscPacket::Message(msg(
            "/blotter/scene",
            vec![OscType::Int(3)],
        )))
        .unwrap();
        let sender = UdpSocket::bind("127.0.0.1:0").unwrap();
        sender.send_to(&packet, ("127.0.0.1", port)).unwrap();
        let got = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(got, OscCommand::Scene(Ref::Number(3), None));
        drop(server);
    }
}
