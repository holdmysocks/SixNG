//! Siren and per-vehicle horn sounds for the model viewer.
//!
//! - **Sirens:** The game's sound definitions (schema 166 in `audio.rpf`) hold
//!   the resident siren waves listed in [`SOUNDS`]; each plays one wave of a
//!   bank. Per-vehicle chassis siren packs (`cls=174 -> cls=112` in
//!   `GameObjects`, schema 581: 7 packs total covering `ambulance`,
//!   `ambulance2`, `firetruk2`, `riot`, and siren mods) synthesize their
//!   primary tones in real time via `ModularSynthSound` (`cls=30`), so the
//!   viewer loops a user-chosen resident wave from [`SOUNDS`].
//! - **Horns:** [`HornSound`] resolves the loaded vehicle's own horn sound(s)
//!   from `GameObjects` (`schema 581`: vehicle -> `cls=168['horn']` ->
//!   `cls=113`) through the sound graph (`schema 166` wrappers -> `cls=12`
//!   leaf waves, 235+ vehicles) and decodes their Opus streams on demand.

use sixng_core::{audio, audiometa, meta7a, scan};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

/// Label and the game's sound name.
pub const SOUNDS: [(&str, &str); 10] = [
    ("wail 1", "RESIDENT_VEHICLES_SIREN_WAIL_01"),
    ("wail 2", "RESIDENT_VEHICLES_SIREN_WAIL_02"),
    ("wail 3", "RESIDENT_VEHICLES_SIREN_WAIL_03"),
    ("wail 4", "RESIDENT_VEHICLES_SIREN_WAIL_04"),
    ("yelp 1", "RESIDENT_VEHICLES_SIREN_QUICK_01"),
    ("yelp 2", "RESIDENT_VEHICLES_SIREN_QUICK_02"),
    ("yelp 3", "RESIDENT_VEHICLES_SIREN_QUICK_03"),
    ("yelp 4", "RESIDENT_VEHICLES_SIREN_QUICK_04"),
    ("fire truck wail", "RESIDENT_VEHICLES_SIREN_FIRETRUCK_WAIL_01"),
    ("fire truck yelp", "RESIDENT_VEHICLES_SIREN_FIRETRUCK_QUICK_01"),
];

type Pcm = (u8, Arc<Vec<i16>>);

#[derive(Default)]
pub struct SirenSound {
    /// 0 off, n the nth of `SOUNDS`.
    pub want: usize,
    playing: usize,
    loading: Option<usize>,
    slot: Arc<Mutex<Option<(usize, Result<Pcm, String>)>>>,
    cache: HashMap<usize, Pcm>,
    player: Option<(rodio::OutputStream, rodio::Sink)>,
    pub error: Option<String>,
}

fn decode(game: &str, work: &str, name: &str) -> anyhow::Result<Pcm> {
    let archive = Path::new(game).join("audio.rpf");
    let work = Path::new(work);
    let ix = scan::load_index(&scan::index_path(&work.join("index"), "audio.rpf")).map_err(|e| anyhow::anyhow!("audio.rpf is not indexed ({e})"))?;
    let sel: Vec<&scan::Entry> = ix.entries.iter().filter(|e| e.kind == sixng_core::classify::Kind::Bin).collect();
    let h = meta7a::joaat(name);
    // reading the sound definitions takes seconds: all ten names at once, kept
    static WAVES: Mutex<Option<HashMap<u32, (u32, u32)>>> = Mutex::new(None);
    let stream = {
        let mut w = WAVES.lock().unwrap();
        let all: Vec<u32> = SOUNDS.iter().map(|s| meta7a::joaat(s.1)).collect();
        w.get_or_insert_with(|| audiometa::sound_waves(&archive, &sel, &all)).get(&h).map(|x| x.1)
    };
    let stream = &stream.ok_or_else(|| anyhow::anyhow!("no sound named {name} in the sound definitions"))?;
    let aix = audio::load_index(work, "audio.rpf").map_err(|e| anyhow::anyhow!("audio.rpf's banks are not scanned yet: open the Audio page once ({e})"))?;
    let (bank, s) = aix.banks.iter().find_map(|b| b.streams.iter().find(|s| s.id == *stream).map(|s| (b, s))).ok_or_else(|| anyhow::anyhow!("stream {stream:08x} is in no scanned bank"))?;
    let bytes = audio::read_bank(&archive, bank)?;
    let pk = audio::packets(&bytes, s);
    if pk.is_empty() {
        anyhow::bail!("no Opus packets in stream {stream:08x}");
    }
    let (ch, pcm) = audio::decode(&pk, s.frames())?;
    Ok((ch, Arc::new(pcm)))
}

impl SirenSound {
    /// Follows `want`: stops, starts decoding or starts the loop. Call once
    /// a frame. True while a sound is being decoded.
    pub fn update(&mut self, game: &str, work: &str) -> bool {
        if let Some((i, r)) = self.slot.lock().unwrap().take() {
            self.loading = None;
            match r {
                Ok(p) => {
                    self.cache.insert(i, p);
                }
                Err(e) => {
                    self.error = Some(e);
                    if self.want == i {
                        self.want = 0;
                    }
                }
            }
        }
        if self.want != self.playing {
            self.player = None;
            self.playing = 0;
            if self.want == 0 {
                return false;
            }
            if let Some((ch, pcm)) = self.cache.get(&self.want) {
                use rodio::Source;
                let r = rodio::OutputStream::try_default().map_err(|e| format!("no audio output: {e}")).and_then(|(stream, handle)| {
                    let sink = rodio::Sink::try_new(&handle).map_err(|e| e.to_string())?;
                    sink.set_volume(0.5);
                    sink.append(rodio::buffer::SamplesBuffer::new(*ch as u16, 48000, pcm.as_ref().clone()).repeat_infinite());
                    Ok((stream, sink))
                });
                match r {
                    Ok(p) => {
                        self.player = Some(p);
                        self.playing = self.want;
                        self.error = None;
                    }
                    Err(e) => {
                        self.error = Some(e);
                        self.want = 0;
                    }
                }
            } else if self.loading.is_none() {
                let (i, slot) = (self.want, self.slot.clone());
                let (game, work, name) = (game.to_string(), work.to_string(), SOUNDS[i - 1].1);
                self.loading = Some(i);
                std::thread::spawn(move || {
                    let r = decode(&game, &work, name).map_err(|e| e.to_string());
                    *slot.lock().unwrap() = Some((i, r));
                });
            }
        }
        self.loading.is_some()
    }
}

/// Decode the Opus horn wave(s) assigned to `model` in `audio.rpf`
/// (`GameObjects` schema 581 `cls=168['horn']` -> `cls=113` -> `Sounds`
/// schema 166 leaf waves).
pub fn decode_vehicle_horns(game: &str, work: &str, model: &str) -> anyhow::Result<Vec<Pcm>> {
    let archive = Path::new(game).join("audio.rpf");
    let work = Path::new(work);
    let ix = scan::load_index(&scan::index_path(&work.join("index"), "audio.rpf")).map_err(|e| anyhow::anyhow!("audio.rpf is not indexed ({e})"))?;
    let sel: Vec<&scan::Entry> = ix.entries.iter().filter(|e| e.kind == sixng_core::classify::Kind::Bin).collect();
    let mh = meta7a::joaat(&model.to_ascii_lowercase());
    let va_map = audiometa::vehicle_audio(&archive, &sel, &[mh]);
    let Some(va) = va_map.get(&mh).filter(|v| !v.horn_sounds.is_empty()) else {
        anyhow::bail!("no horn sound defined for {model}");
    };
    let tree = audiometa::sound_tree_waves(&archive, &sel, &va.horn_sounds);
    let mut streams: Vec<u32> = Vec::new();
    for sh in &va.horn_sounds {
        if let Some(ws) = tree.get(sh) {
            if let Some(&(_, st)) = ws.first() {
                if !streams.contains(&st) {
                    streams.push(st);
                }
            }
        }
        if streams.len() >= 8 {
            break;
        }
    }
    if streams.is_empty() {
        anyhow::bail!("no playable horn wave found for {model}");
    }
    let aix = audio::load_index(work, "audio.rpf").map_err(|e| anyhow::anyhow!("audio.rpf's banks are not scanned yet: open the Audio page once ({e})"))?;
    let mut out = Vec::new();
    for stream in streams {
        let Some((bank, s)) = aix.banks.iter().find_map(|b| b.streams.iter().find(|s| s.id == stream).map(|s| (b, s))) else { continue };
        let Ok(bytes) = audio::read_bank(&archive, bank) else { continue };
        let pk = audio::packets(&bytes, s);
        if pk.is_empty() {
            continue;
        }
        if let Ok((ch, pcm)) = audio::decode(&pk, s.frames()) {
            out.push((ch, Arc::new(pcm)));
        }
    }
    if out.is_empty() {
        anyhow::bail!("horn stream(s) for {model} are in no scanned bank");
    }
    Ok(out)
}

/// On-demand per-vehicle horn playback for the model viewer.
#[derive(Default)]
pub struct HornSound {
    model: String,
    pub variant: usize,
    pub playing: bool,
    loading: Option<String>,
    slot: Arc<Mutex<Option<(String, Result<Vec<Pcm>, String>)>>>,
    cache: HashMap<String, Vec<Pcm>>,
    player: Option<(rodio::OutputStream, rodio::Sink)>,
    pub error: Option<String>,
}

impl HornSound {
    /// Switch to `model`; stops any active horn if the model changed.
    pub fn set_model(&mut self, model: &str) {
        if self.model != model {
            self.model = model.to_string();
            self.variant = 0;
            self.stop();
            self.error = None;
        }
    }

    pub fn stop(&mut self) {
        self.playing = false;
        self.player = None;
    }

    pub fn variant_count(&self) -> usize {
        self.cache.get(&self.model).map_or(0, Vec::len)
    }

    /// Start playing the current vehicle's horn (triggering a background decode
    /// on first use).
    pub fn trigger(&mut self, game: &str, work: &str) {
        if self.model.is_empty() {
            return;
        }
        self.error = None;
        self.playing = true;
        self.player = None;
        if let Some(list) = self.cache.get(&self.model) {
            self.start_cached(list.clone());
        } else if self.loading.as_deref() != Some(self.model.as_str()) {
            let (game, work, model, slot) = (game.to_string(), work.to_string(), self.model.clone(), self.slot.clone());
            self.loading = Some(model.clone());
            std::thread::spawn(move || {
                let r = decode_vehicle_horns(&game, &work, &model).map_err(|e| e.to_string());
                *slot.lock().unwrap() = Some((model, r));
            });
        }
    }

    fn start_cached(&mut self, list: Vec<Pcm>) {
        let Some((ch, pcm)) = list.get(self.variant % list.len().max(1)) else {
            self.playing = false;
            return;
        };
        let r = rodio::OutputStream::try_default().map_err(|e| format!("no audio output: {e}")).and_then(|(stream, handle)| {
            let sink = rodio::Sink::try_new(&handle).map_err(|e| e.to_string())?;
            sink.set_volume(0.5);
            sink.append(rodio::buffer::SamplesBuffer::new(*ch as u16, 48000, pcm.as_ref().clone()));
            Ok((stream, sink))
        });
        match r {
            Ok(p) => {
                self.player = Some(p);
                self.error = None;
            }
            Err(e) => {
                self.error = Some(e);
                self.playing = false;
            }
        }
    }

    /// Poll background decode and playback completion. Returns true while
    /// decoding or actively playing.
    pub fn update(&mut self) -> bool {
        let done = self.slot.lock().unwrap().take();
        if let Some((m, r)) = done {
            if self.loading.as_deref() == Some(m.as_str()) {
                self.loading = None;
            }
            match r {
                Ok(list) => {
                    self.cache.insert(m.clone(), list.clone());
                    if self.model == m && self.playing {
                        self.start_cached(list);
                    }
                }
                Err(e) => {
                    if self.model == m {
                        self.error = Some(e);
                        self.playing = false;
                    }
                }
            }
        }
        if let Some((_, sink)) = &self.player {
            if sink.empty() {
                self.stop();
            }
        }
        self.loading.is_some() || self.playing
    }
}

#[cfg(test)]
mod tests {
    /// Needs the game: SIXNG_GAME and SIXNG_WORK, with audio.rpf indexed and
    /// its banks scanned.
    #[test]
    #[ignore]
    fn every_siren_sound_decodes() {
        let (game, work) = (std::env::var("SIXNG_GAME").unwrap(), std::env::var("SIXNG_WORK").unwrap());
        for (label, name) in super::SOUNDS {
            let (ch, pcm) = super::decode(&game, &work, name).unwrap_or_else(|e| panic!("{label}: {e}"));
            let secs = pcm.len() as f64 / ch.max(1) as f64 / 48000.0;
            let peak = pcm.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0);
            println!("{label}: {ch} ch, {secs:.2} s, peak {peak}");
            assert!(secs > 0.1 && peak > 1000, "{label}: silent or empty");
        }
    }

    #[test]
    #[ignore]
    fn retail_vehicle_horns_decode() {
        let (game, work) = (std::env::var("SIXNG_GAME").unwrap(), std::env::var("SIXNG_WORK").unwrap());
        for model in ["ambulance", "riot", "stanier"] {
            let list = super::decode_vehicle_horns(&game, &work, model).unwrap_or_else(|e| panic!("{model}: {e}"));
            assert!(!list.is_empty(), "{model}: expected at least 1 horn wave");
            let (ch, pcm) = &list[0];
            let secs = pcm.len() as f64 / (*ch).max(1) as f64 / 48000.0;
            println!("{model}: {} horn(s), first {ch} ch {secs:.2} s", list.len());
            assert!(secs > 0.05, "{model}: empty horn wave");
        }
    }
}
