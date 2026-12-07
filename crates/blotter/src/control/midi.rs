//! MIDI controllers: every MIDI input is listened to, and controllers
//! plugged in later are picked up within a couple of seconds.

use blotter_core::MidiInput;

/// A MIDI message that a control can be bound to. Channels count from 1.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MidiEvent {
    pub input: MidiInput,
    /// 0..=127: velocity for notes (0 = released), value for CCs.
    pub value: u8,
}

/// Decodes the messages controls send: note on/off and control change.
#[cfg_attr(not(feature = "midi"), allow(dead_code))]
pub fn parse(bytes: &[u8]) -> Option<MidiEvent> {
    let (&status, data) = bytes.split_first()?;
    let channel = (status & 0x0f) + 1;
    let (a, b) = (*data.first()? & 0x7f, *data.get(1)? & 0x7f);
    let (input, value) = match status & 0xf0 {
        0x80 => (MidiInput::Note { channel, note: a }, 0),
        0x90 => (MidiInput::Note { channel, note: a }, b),
        0xb0 => (
            MidiInput::Cc {
                channel,
                controller: a,
            },
            b,
        ),
        _ => return None,
    };
    Some(MidiEvent { input, value })
}

#[cfg(feature = "midi")]
pub use imp::Midi;

#[cfg(not(feature = "midi"))]
pub struct Midi;

#[cfg(not(feature = "midi"))]
impl Midi {
    pub fn start(_on_event: impl Fn(MidiEvent) + Send + Sync + 'static) -> Self {
        Self
    }

    pub fn ports(&self) -> Vec<String> {
        Vec::new()
    }
}

#[cfg(feature = "midi")]
mod imp {
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use midir::{MidiInput, MidiInputConnection};

    use super::{MidiEvent, parse};

    /// How often to look for controllers plugged in or out.
    const SCAN: Duration = Duration::from_secs(2);

    pub struct Midi {
        ports: Arc<Mutex<Vec<String>>>,
    }

    impl Midi {
        pub fn start(on_event: impl Fn(MidiEvent) + Send + Sync + 'static) -> Self {
            let ports = Arc::new(Mutex::new(Vec::new()));
            let shared = ports.clone();
            let on_event: Handler = Arc::new(on_event);
            let spawned = std::thread::Builder::new()
                .name("blotter-midi".into())
                .spawn(move || scan(&shared, &on_event));
            if let Err(e) = spawned {
                log::error!("could not start the MIDI thread: {e}");
            }
            Self { ports }
        }

        /// Names of the MIDI inputs being listened to.
        pub fn ports(&self) -> Vec<String> {
            self.ports.lock().map(|p| p.clone()).unwrap_or_default()
        }
    }

    type Handler = Arc<dyn Fn(MidiEvent) + Send + Sync>;

    fn scan(shared: &Mutex<Vec<String>>, on_event: &Handler) {
        let mut connections: BTreeMap<String, MidiInputConnection<()>> = BTreeMap::new();
        let mut warned = false;
        loop {
            match MidiInput::new("Blotter") {
                Ok(probe) => {
                    let available: Vec<(String, midir::MidiInputPort)> = probe
                        .ports()
                        .into_iter()
                        .filter_map(|p| Some((probe.port_name(&p).ok()?, p)))
                        // Our own ports, and ALSA's loopback, aren't controllers.
                        .filter(|(name, _)| {
                            !name.starts_with("Blotter") && !name.contains("Midi Through")
                        })
                        .collect();
                    connections.retain(|name, _| available.iter().any(|(n, _)| n == name));
                    for (name, port) in available {
                        if connections.contains_key(&name) {
                            continue;
                        }
                        let Ok(input) = MidiInput::new("Blotter") else {
                            break;
                        };
                        let handler = on_event.clone();
                        let callback = move |_: u64, bytes: &[u8], _: &mut ()| {
                            if let Some(event) = parse(bytes) {
                                handler(event);
                            }
                        };
                        match input.connect(&port, "Blotter input", callback, ()) {
                            Ok(c) => {
                                log::info!("MIDI input: {name}");
                                connections.insert(name, c);
                            }
                            Err(e) => log::warn!("could not open MIDI input {name}: {e}"),
                        }
                    }
                    if let Ok(mut ports) = shared.lock() {
                        *ports = connections.keys().cloned().collect();
                    }
                }
                Err(e) if !warned => {
                    log::warn!("MIDI is not available: {e}");
                    warned = true;
                }
                Err(_) => {}
            }
            std::thread::sleep(SCAN);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_notes_and_ccs() {
        assert_eq!(
            parse(&[0x91, 60, 100]),
            Some(MidiEvent {
                input: MidiInput::Note {
                    channel: 2,
                    note: 60
                },
                value: 100
            })
        );
        assert_eq!(parse(&[0x80, 60, 64]).unwrap().value, 0);
        assert_eq!(
            parse(&[0xb0, 7, 127]),
            Some(MidiEvent {
                input: MidiInput::Cc {
                    channel: 1,
                    controller: 7
                },
                value: 127
            })
        );
        assert_eq!(parse(&[0xf8]), None); // clock
        assert_eq!(parse(&[0xc0, 5]), None); // program change
    }
}
