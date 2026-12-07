//! Remote and hardware control: MIDI controllers and OSC. Both run on
//! their own threads and hand events to the event loop.

use std::collections::HashMap;

use blotter_core::{ControlAction, MidiBinding, MidiInput};

pub mod midi;
pub mod osc;
pub mod remote;

pub enum ControlEvent {
    Midi(midi::MidiEvent),
    Osc(osc::OscCommand),
}

/// Turns MIDI events into actions, following the project's bindings.
#[derive(Default)]
pub struct MidiMapper {
    /// The last value of each CC, to fire buttons on the press only.
    last: HashMap<MidiInput, u8>,
}

impl MidiMapper {
    /// The actions an event triggers, each with a level (0..1) for faders
    /// and knobs. Keys and pads fire when pressed; CC buttons when they go
    /// from below half to above.
    pub fn map(
        &mut self,
        bindings: &[MidiBinding],
        event: midi::MidiEvent,
    ) -> Vec<(ControlAction, f32)> {
        let previous = match event.input {
            MidiInput::Cc { .. } => self.last.insert(event.input, event.value),
            MidiInput::Note { .. } => None,
        };
        let level = f32::from(event.value) / 127.0;
        let pressed = match event.input {
            MidiInput::Note { .. } => event.value > 0,
            MidiInput::Cc { .. } => event.value >= 64 && previous.is_none_or(|p| p < 64),
        };
        bindings
            .iter()
            .filter(|b| b.input == event.input)
            .filter(|b| b.action.is_continuous() || pressed)
            .map(|b| (b.action.clone(), level))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use blotter_core::SceneId;

    #[test]
    fn buttons_fire_once_and_faders_follow() {
        let cc = MidiInput::Cc {
            channel: 1,
            controller: 20,
        };
        let fader = MidiInput::Cc {
            channel: 1,
            controller: 7,
        };
        let bindings = [
            MidiBinding {
                input: cc,
                action: ControlAction::RecallScene(SceneId(1)),
            },
            MidiBinding {
                input: fader,
                action: ControlAction::Master,
            },
        ];
        let mut m = MidiMapper::default();
        let ev = |input, value| midi::MidiEvent { input, value };
        assert_eq!(m.map(&bindings, ev(cc, 127)).len(), 1);
        assert_eq!(m.map(&bindings, ev(cc, 127)).len(), 0);
        assert_eq!(m.map(&bindings, ev(cc, 0)).len(), 0);
        assert_eq!(m.map(&bindings, ev(cc, 100)).len(), 1);
        let got = m.map(&bindings, ev(fader, 0));
        assert_eq!(got, [(ControlAction::Master, 0.0)]);
    }
}
