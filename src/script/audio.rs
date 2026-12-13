use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

pub(super) const PAUSED: usize = 0x1c;
pub(super) const VOLUME: usize = 0x1d;
pub(super) const REPEAT: usize = 0x1e;
pub(super) const AUTOSCRAP: usize = 0x48;
pub(super) const PLAYING: usize = 0x8b;

pub(super) fn volume_percent(value: i32) -> u16 {
    ((value.clamp(0, 1000) + 5) / 10) as u16
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioTrack {
    pub channel: String,
    pub source: String,
    pub repeat: bool,
    pub volume: u16,
    pub id: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum AudioEvent {
    Play {
        sequence: u64,
        #[serde(flatten)]
        track: AudioTrack,
    },
    Stop {
        sequence: u64,
        channel: String,
        fade_ms: u32,
    },
    Volume {
        sequence: u64,
        channel: String,
        volume: u16,
    },
    Repeat {
        sequence: u64,
        channel: String,
        repeat: bool,
    },
}

#[derive(Default)]
pub(super) struct Audio {
    active: BTreeMap<String, AudioTrack>,
    pub events: Vec<AudioEvent>,
    pub sequence: u64,
}

impl Audio {
    pub fn play(&mut self, channel: &str, source: &str, repeat: bool, volume: u16) {
        self.sequence += 1;
        let track = AudioTrack {
            channel: channel.to_owned(),
            source: source.to_owned(),
            repeat,
            volume,
            id: self.sequence,
        };
        self.active.insert(channel.to_owned(), track.clone());
        self.events.push(AudioEvent::Play {
            sequence: self.sequence,
            track,
        });
    }

    pub fn stop(&mut self, channel: &str, fade_ms: u32) -> bool {
        if self.active.remove(channel).is_none() {
            return false;
        }
        self.sequence += 1;
        self.events.push(AudioEvent::Stop {
            sequence: self.sequence,
            channel: channel.to_owned(),
            fade_ms,
        });
        true
    }

    pub fn set_volume(&mut self, channel: &str, volume: u16) {
        if let Some(track) = self.active.get_mut(channel).filter(|t| t.volume != volume) {
            track.volume = volume;
            self.sequence += 1;
            self.events.push(AudioEvent::Volume {
                sequence: self.sequence,
                channel: channel.to_owned(),
                volume,
            });
        }
    }

    pub fn set_repeat(&mut self, channel: &str, repeat: bool) {
        if let Some(track) = self.active.get_mut(channel).filter(|t| t.repeat != repeat) {
            track.repeat = repeat;
            self.sequence += 1;
            self.events.push(AudioEvent::Repeat {
                sequence: self.sequence,
                channel: channel.to_owned(),
                repeat,
            });
        }
    }

    pub fn is_playing(&self, channel: &str) -> bool {
        self.active.contains_key(channel)
    }

    pub fn one_shot_id(&self, channel: &str) -> Option<u64> {
        self.active
            .get(channel)
            .filter(|track| !track.repeat)
            .map(|track| track.id)
    }

    pub fn complete(&mut self, channel: &str) {
        self.active.remove(channel);
    }

    pub fn loops(&self) -> Vec<AudioTrack> {
        self.active
            .values()
            .filter(|track| track.repeat)
            .cloned()
            .collect()
    }

    pub fn stop_all(&mut self) {
        for channel in self.active.keys().cloned().collect::<Vec<_>>() {
            self.stop(&channel, 0);
        }
    }

    pub fn snapshot(&self) -> AudioSnapshot {
        AudioSnapshot {
            active: self.active.clone(),
            sequence: self.sequence,
        }
    }

    pub fn restore(snapshot: AudioSnapshot) -> Self {
        Self {
            active: snapshot.active,
            events: Vec::new(),
            sequence: snapshot.sequence,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct AudioSnapshot {
    #[serde(default)]
    pub active: BTreeMap<String, AudioTrack>,
    #[serde(default)]
    pub sequence: u64,
}
