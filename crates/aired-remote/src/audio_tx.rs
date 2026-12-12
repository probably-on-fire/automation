//! The sending half of an audio stream: 48 kHz samples in, Opus frames with their numbers,
//! flags, level and copy out (`remote-link.md` sections 6 and 8).
//!
//! The receiving half (jitter buffer, concealment, drift) is not in this file.

use opus::{Application, Bandwidth, Bitrate, Channels, Encoder};

use crate::wire::{
    AudioFrame, FLAG_40MS, FLAG_MUTED, FLAG_SILENCE, FLAG_STEREO, FLAG_SYSTEM_MUTED, MAX_COPY, MAX_PLAINTEXT,
    AUDIO_HEADER_LEN,
};

/// Samples per channel in 20 ms at 48 kHz.
pub const FRAME_SAMPLES: usize = 960;
/// The rate step every session starts at.
pub const START_STEP: u8 = 3;
/// The highest rate step.
pub const MAX_STEP: u8 = 5;

/// One row of the microphone ladder (section 8.1), or the return feed's settings (8.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rate {
    /// Stereo (only step 5).
    pub stereo: bool,
    /// Fullband (20 kHz) or wideband (8 kHz).
    pub fullband: bool,
    /// Bits per second.
    pub bitrate: i32,
    /// The frame is 40 ms instead of 20 ms.
    pub frame_40ms: bool,
    /// Opus in-band FEC.
    pub fec: bool,
    /// The expected-loss setting, in percent.
    pub expected_loss: i32,
    /// Which earlier frame each packet carries a whole copy of (0: none).
    pub copy_back: u8,
}

/// The microphone ladder. Steps above 5 are read as 5.
#[must_use]
pub fn ladder(step: u8) -> Rate {
    let row = |stereo, fullband, bitrate, frame_40ms, fec, expected_loss, copy_back| Rate {
        stereo,
        fullband,
        bitrate,
        frame_40ms,
        fec,
        expected_loss,
        copy_back,
    };
    match step {
        0 => row(false, false, 12_000, true, false, 0, 2),
        1 => row(false, false, 16_000, false, true, 20, 2),
        2 => row(false, true, 32_000, false, true, 15, 2),
        3 => row(false, true, 64_000, false, true, 10, 0),
        4 => row(false, true, 96_000, false, true, 5, 0),
        _ => row(true, true, 128_000, false, true, 5, 0),
    }
}

/// The return feed: mono, fullband, 20 ms, FEC on, no copy; 48 kbps, or 32 kbps while the
/// phone reports trouble.
#[must_use]
pub fn return_rate(reduced: bool) -> Rate {
    Rate {
        stereo: false,
        fullband: true,
        bitrate: if reduced { 32_000 } else { 48_000 },
        frame_40ms: false,
        fec: true,
        expected_loss: 10,
        copy_back: 0,
    }
}

/// What the sender does with the samples it is given.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Sending {
    /// The audio as it is.
    Audio,
    /// Silence, flagged "muted by the talent".
    Muted,
    /// Silence, flagged "muted by the phone's system".
    SystemMuted,
    /// Silence flagged as silence, with no Opus packet at all: the phone has taken itself
    /// off air (section 9.4).
    Withheld,
}

/// The peak of some samples as the level byte: −dBFS, 0 = full scale, 126 = −126 or quieter.
pub(crate) fn peak_byte(samples: &[f32]) -> u8 {
    let peak = samples.iter().fold(0.0f32, |m, s| if s.is_finite() { m.max(s.abs()) } else { m });
    if peak <= 0.0 {
        return 126;
    }
    let db = -20.0 * peak.log10();
    db.round().clamp(0.0, 126.0) as u8
}

/// The level byte as dBFS (`None` when the sender did not know).
pub(crate) fn peak_db(byte: u8) -> Option<f32> {
    if byte == 255 { None } else { Some(-f32::from(byte.min(126))) }
}

/// The most samples one frame takes in: 40 ms, stereo.
const MAX_FRAME_INPUT: usize = 2 * FRAME_SAMPLES * 2;
/// How many earlier packets are kept for the copy.
const HISTORY: usize = 4;

struct Sent {
    frame: u32,
    len: usize,
    packet: [u8; MAX_COPY],
}

/// Encodes one audio stream. Everything it needs is made in [`AudioSender::new`]: after
/// that, pushing samples allocates nothing and takes no lock, so it may be called from the
/// thread that captures or mixes audio.
pub(crate) struct AudioSender {
    stream: u8,
    rate: Rate,
    mono: Option<(Encoder, Rate)>,
    stereo: Option<(Encoder, Rate)>,
    /// Samples not yet sent, interleaved in `channels` channels. Never more than one frame.
    pending: Vec<f32>,
    channels: usize,
    frame: u32,
    capture: u32,
    /// The last packets sent, for the copy. `history_next` is the entry written next.
    history: Box<[Sent; HISTORY]>,
    history_next: usize,
    scratch: Vec<f32>,
    plain: Box<[u8; MAX_PLAINTEXT]>,
}

/// A rate no real one equals, so a fresh encoder gets its settings applied.
const UNSET: Rate =
    Rate { stereo: false, fullband: false, bitrate: 0, frame_40ms: false, fec: false, expected_loss: 0, copy_back: 0 };

impl AudioSender {
    /// `stereo_too`: also make the stereo encoder (the microphone's step 5).
    pub(crate) fn new(stream: u8, rate: Rate, stereo_too: bool) -> AudioSender {
        let encoder = |channels| Encoder::new(48_000, channels, Application::Audio).ok().map(|e| (e, UNSET));
        AudioSender {
            stream,
            rate,
            mono: encoder(Channels::Mono),
            stereo: if stereo_too { encoder(Channels::Stereo) } else { None },
            pending: Vec::with_capacity(MAX_FRAME_INPUT),
            channels: 1,
            frame: 0,
            capture: 0,
            history: Box::new(std::array::from_fn(|_| Sent { frame: 0, len: 0, packet: [0u8; MAX_COPY] })),
            history_next: 0,
            scratch: Vec::with_capacity(MAX_FRAME_INPUT),
            plain: Box::new([0u8; MAX_PLAINTEXT]),
        }
    }

    /// Changes the rate; used from the next frame.
    pub(crate) fn set_rate(&mut self, rate: Rate) {
        self.rate = rate;
    }

    /// Starts the stream again from frame 0 (a new session at the other end of it).
    pub(crate) fn restart(&mut self) {
        self.pending.clear();
        self.frame = 0;
        self.capture = 0;
        for sent in self.history.iter_mut() {
            sent.len = 0;
        }
        for (encoder, _) in self.mono.iter_mut().chain(self.stereo.iter_mut()) {
            let _ = encoder.reset_state();
        }
    }

    /// Takes samples (interleaved in `channels` channels, 1 or 2) and calls `emit` with the
    /// plaintext of every frame that became complete.
    pub(crate) fn push(&mut self, pcm: &[f32], channels: usize, sending: Sending, emit: &mut dyn FnMut(&[u8])) {
        let channels = channels.clamp(1, 2);
        if channels != self.channels {
            self.pending.clear();
            self.channels = channels;
        }
        let mut rest = pcm;
        loop {
            let rate = self.rate;
            let per_channel = if rate.frame_40ms { 2 * FRAME_SAMPLES } else { FRAME_SAMPLES };
            let need = per_channel * self.channels;
            if self.pending.len() < need {
                let take = (need - self.pending.len()).min(rest.len());
                self.pending.extend_from_slice(&rest[..take]);
                rest = &rest[take..];
            }
            if self.pending.len() < need {
                break;
            }
            // The buffer is lent to `send_frame` and put back: nothing is allocated.
            let pending = std::mem::take(&mut self.pending);
            self.send_frame(&pending[..need], rate, sending, emit);
            self.pending = pending;
            self.pending.drain(..need);
        }
    }

    fn send_frame(&mut self, input: &[f32], rate: Rate, sending: Sending, emit: &mut dyn FnMut(&[u8])) {
        let in_channels = self.channels;
        let stereo = rate.stereo && in_channels == 2 && self.stereo.is_some();
        let out_channels = if stereo { 2 } else { 1 };
        let per_channel = input.len() / in_channels;
        let steps: u32 = if rate.frame_40ms { 2 } else { 1 };
        let peak = peak_byte(input);

        let mut flags = 0u8;
        if stereo {
            flags |= FLAG_STEREO;
        }
        if rate.frame_40ms {
            flags |= FLAG_40MS;
        }
        match sending {
            Sending::Audio => {}
            Sending::Muted => flags |= FLAG_MUTED,
            Sending::SystemMuted => flags |= FLAG_SYSTEM_MUTED,
            Sending::Withheld => flags |= FLAG_SILENCE,
        }

        // What the encoder is given: the audio, mixed to mono unless this step is stereo, or
        // zeros while muted (so the decoder at the other end stays in step).
        self.scratch.clear();
        if sending == Sending::Audio {
            if in_channels == out_channels {
                self.scratch.extend_from_slice(input);
            } else if in_channels == 2 {
                self.scratch.extend(input.chunks_exact(2).map(|lr| 0.5 * (lr[0] + lr[1])));
            } else {
                self.scratch.extend(input.iter().flat_map(|s| [*s, *s]));
            }
            for s in &mut self.scratch {
                *s = if s.is_finite() { s.clamp(-1.0, 1.0) } else { 0.0 };
            }
        } else {
            self.scratch.resize(per_channel * out_channels, 0.0);
        }

        let mut packet = [0u8; MAX_COPY];
        let packet_len = if sending == Sending::Withheld {
            0
        } else {
            match self.encode(rate, stereo, &mut packet) {
                Some(n) => n,
                None => {
                    // The encoder refused (it never should): the frame is sent as plain
                    // silence so the stream's numbering and timing stay whole.
                    flags |= FLAG_SILENCE;
                    0
                }
            }
        };
        let packet = &packet[..packet_len];

        let wanted = self.frame.wrapping_sub(u32::from(rate.copy_back));
        let copy: &[u8] = if rate.copy_back == 0 || u32::from(rate.copy_back) > self.frame {
            &[]
        } else {
            self.history
                .iter()
                .find(|s| s.len > 0 && s.frame == wanted && AUDIO_HEADER_LEN + s.len + packet_len <= MAX_PLAINTEXT)
                .map_or(&[], |s| &s.packet[..s.len])
        };
        let frame = AudioFrame {
            stream: self.stream,
            frame: self.frame,
            capture: self.capture,
            flags,
            peak,
            back: if copy.is_empty() { 0 } else { rate.copy_back },
            copy,
            opus: packet,
        };
        if let Ok(n) = frame.write(&mut self.plain[..]) {
            emit(&self.plain[..n]);
        }

        if !packet.is_empty() {
            let sent = &mut self.history[self.history_next];
            sent.frame = self.frame;
            sent.len = packet.len();
            sent.packet[..packet.len()].copy_from_slice(packet);
            self.history_next = (self.history_next + 1) % HISTORY;
        }
        self.frame = self.frame.wrapping_add(steps);
        self.capture = self.capture.wrapping_add(per_channel as u32);
    }

    fn encode(&mut self, rate: Rate, stereo: bool, out: &mut [u8]) -> Option<usize> {
        let (encoder, configured) = if stereo { self.stereo.as_mut()? } else { self.mono.as_mut()? };
        if *configured != (Rate { stereo, ..rate }) {
            encoder.set_bitrate(Bitrate::Bits(rate.bitrate)).ok()?;
            encoder.set_vbr(true).ok()?;
            encoder.set_vbr_constraint(true).ok()?;
            encoder.set_bandwidth(if rate.fullband { Bandwidth::Fullband } else { Bandwidth::Wideband }).ok()?;
            encoder.set_inband_fec(rate.fec).ok()?;
            encoder.set_packet_loss_perc(rate.expected_loss).ok()?;
            encoder.set_dtx(false).ok()?;
            *configured = Rate { stereo, ..rate };
        }
        let n = encoder.encode_float(&self.scratch, out).ok()?;
        (n > 0).then_some(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::STREAM_MIC;

    fn tone(samples: usize, channels: usize) -> Vec<f32> {
        (0..samples)
            .flat_map(|i| {
                let s = 0.25 * (i as f32 * 2.0 * std::f32::consts::PI * 440.0 / 48_000.0).sin();
                std::iter::repeat_n(s, channels)
            })
            .collect()
    }

    #[test]
    fn the_level_byte() {
        assert_eq!(peak_byte(&[0.0; 16]), 126);
        assert_eq!(peak_byte(&[1.0]), 0);
        assert_eq!(peak_byte(&[2.0]), 0);
        assert_eq!(peak_byte(&[0.0, -0.25, 0.1]), 12);
        assert_eq!(peak_byte(&[f32::NAN, 0.5]), 6);
        assert_eq!(peak_db(12), Some(-12.0));
        assert_eq!(peak_db(255), None);
    }

    /// Every step of the ladder gives packets a decoder turns into the right number of
    /// samples, mono or stereo, 20 or 40 ms, and the flags agree with the packet.
    #[test]
    fn every_step_encodes_what_the_ladder_says() {
        for step in 0..=5u8 {
            let rate = ladder(step);
            let mut sender = AudioSender::new(STREAM_MIC, rate, true);
            let mut frames: Vec<Vec<u8>> = Vec::new();
            // 200 ms of stereo input in uneven pieces.
            let pcm = tone(9600, 2);
            for piece in pcm.chunks(2 * 333) {
                sender.push(piece, 2, Sending::Audio, &mut |p| frames.push(p.to_vec()));
            }
            let expected = if rate.frame_40ms { 5 } else { 10 };
            assert_eq!(frames.len(), expected, "step {step}");
            let mut decoder = opus::Decoder::new(48_000, if rate.stereo { Channels::Stereo } else { Channels::Mono }).unwrap();
            for (i, plain) in frames.iter().enumerate() {
                let frame = AudioFrame::parse(plain).unwrap();
                let steps = if rate.frame_40ms { 2 } else { 1 };
                assert_eq!(frame.frame, (i * steps) as u32, "step {step}");
                assert_eq!(frame.capture, (i * steps * 960) as u32, "step {step}");
                assert_eq!(frame.flags & FLAG_STEREO != 0, rate.stereo, "step {step}");
                assert_eq!(frame.flags & FLAG_40MS != 0, rate.frame_40ms, "step {step}");
                assert_eq!(frame.peak, 12, "step {step}");
                let channels = opus::packet::get_nb_channels(frame.opus).unwrap();
                assert_eq!(channels == Channels::Stereo, rate.stereo, "step {step}");
                let samples = opus::packet::get_nb_samples(frame.opus, 48_000).unwrap();
                assert_eq!(samples, if rate.frame_40ms { 1920 } else { 960 }, "step {step}");
                let mut pcm = vec![0f32; 1920 * 2];
                assert_eq!(decoder.decode_float(frame.opus, &mut pcm, false).unwrap(), samples, "step {step}");
                // The copy: at steps 0 to 2, from the third frame on, the packet two frame
                // numbers back.
                if rate.copy_back > 0 && frame.frame >= 2 {
                    assert_eq!(frame.back, 2, "step {step}");
                    let earlier = frames
                        .iter()
                        .map(|p| AudioFrame::parse(p).unwrap())
                        .find(|f| f.frame == frame.frame - 2)
                        .unwrap();
                    assert_eq!(frame.copy, earlier.opus, "step {step}");
                } else {
                    assert_eq!(frame.back, 0, "step {step}");
                    assert!(frame.copy.is_empty());
                }
            }
        }
    }

    #[test]
    fn muted_frames_are_still_sent_and_say_why() {
        let mut sender = AudioSender::new(STREAM_MIC, ladder(3), true);
        let mut frames: Vec<Vec<u8>> = Vec::new();
        let pcm = tone(960, 1);
        sender.push(&pcm, 1, Sending::Audio, &mut |p| frames.push(p.to_vec()));
        sender.push(&pcm, 1, Sending::Muted, &mut |p| frames.push(p.to_vec()));
        sender.push(&pcm, 1, Sending::SystemMuted, &mut |p| frames.push(p.to_vec()));
        sender.push(&pcm, 1, Sending::Withheld, &mut |p| frames.push(p.to_vec()));
        let parsed: Vec<AudioFrame> = frames.iter().map(|p| AudioFrame::parse(p).unwrap()).collect();
        assert_eq!(parsed.len(), 4);
        assert_eq!(parsed.iter().map(|f| f.frame).collect::<Vec<_>>(), vec![0, 1, 2, 3]);
        assert_eq!(parsed[0].flags, 0);
        assert_eq!(parsed[1].flags, FLAG_MUTED);
        assert_eq!(parsed[2].flags, FLAG_SYSTEM_MUTED);
        assert_eq!(parsed[3].flags, FLAG_SILENCE);
        assert!(!parsed[1].opus.is_empty() && !parsed[2].opus.is_empty());
        assert!(parsed[3].opus.is_empty(), "withheld: no audio leaves the phone");
        // The level is measured before the mute.
        assert!(parsed.iter().all(|f| f.peak == 12));
    }
}
