//! Decoding any supported file to the program format: interleaved stereo `f32` at 48 kHz.
//!
//! Output frame *n* is the same whatever read sizes were asked for and wherever reading
//! started: decoding always runs from the file's first frame (no container seeking), and
//! resampling works in fixed chunks counted from that frame.

use std::fmt;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::{self, CODEC_TYPE_MP1, CODEC_TYPE_MP2, CODEC_TYPE_MP3, CODEC_TYPE_NULL, DecoderOptions};
use symphonia::core::errors::Error as SymError;
use symphonia::core::formats::{FormatOptions, FormatReader};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::{MetadataOptions, MetadataRevision, StandardTagKey};
use symphonia::core::probe::{Hint, ProbeResult};

use crate::mp4_edit::edit_window;
use crate::resample::ChunkResampler;

/// The program sample rate, in Hz.
pub const PROGRAM_RATE: u32 = 48_000;

/// The source sample rates Aired plays.
pub(crate) const SOURCE_RATES: std::ops::RangeInclusive<u32> = 8_000..=384_000;

/// Frames handed over per internal step when a whole file is read or skipped.
const STEP_FRAMES: usize = 4096;

#[derive(Debug)]
pub enum MediaError {
    Io(io::Error),
    /// A format or codec Aired does not play.
    Unsupported(String),
    /// The file could not be decoded.
    Decode(String),
    /// The file decodes but is not fit to play.
    Rejected(String),
}

impl fmt::Display for MediaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MediaError::Io(e) => write!(f, "i/o error: {e}"),
            MediaError::Unsupported(s) => write!(f, "unsupported: {s}"),
            MediaError::Decode(s) => write!(f, "decode error: {s}"),
            MediaError::Rejected(s) => write!(f, "rejected: {s}"),
        }
    }
}

impl std::error::Error for MediaError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            MediaError::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<io::Error> for MediaError {
    fn from(e: io::Error) -> MediaError {
        MediaError::Io(e)
    }
}

fn from_symphonia(e: SymError) -> MediaError {
    match e {
        SymError::IoError(e) => MediaError::Io(e),
        SymError::Unsupported(s) => MediaError::Unsupported(s.to_string()),
        other => MediaError::Decode(other.to_string()),
    }
}

/// Title and artist as tagged in the file.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Tags {
    pub title: Option<String>,
    pub artist: Option<String>,
}

fn probe(path: &Path) -> Result<ProbeResult, MediaError> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    if ext.eq_ignore_ascii_case("opus") {
        return Err(MediaError::Unsupported("Ogg/Opus is not supported".into()));
    }
    crate::preflight::check(path)?;
    let file = File::open(path)?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    hint.with_extension(ext);
    let options = FormatOptions { enable_gapless: true, ..Default::default() };
    symphonia::default::get_probe()
        .format(&hint, mss, &options, &MetadataOptions::default())
        .map_err(from_symphonia)
}

/// The demuxer and codec for the file's audio track, positioned at its first packet.
struct Source {
    format: Box<dyn FormatReader>,
    codec: Box<dyn codecs::Decoder>,
    track_id: u32,
    rate: u32,
    channels: u16,
    /// Source frames the container says the stream holds, when that count is exact.
    declared_frames: Option<u64>,
}

impl Source {
    fn open(path: &Path) -> Result<Source, MediaError> {
        let format = probe(path)?.format;
        let track = format
            .tracks()
            .iter()
            .find(|t| t.codec_params.codec != CODEC_TYPE_NULL)
            .ok_or_else(|| MediaError::Unsupported("no audio track".into()))?;
        let params = &track.codec_params;
        let rate = params.sample_rate.ok_or_else(|| MediaError::Unsupported("unknown sample rate".into()))?;
        // A rate far outside real audio would make the resampler allocate and compute absurdly
        // (1 Hz is a ratio of 48 000: about a gigabyte per voice).
        if !SOURCE_RATES.contains(&rate) {
            return Err(MediaError::Unsupported(format!("sample rate {rate} Hz is outside 8000..=384000 Hz")));
        }
        let codec = symphonia::default::get_codecs().make(params, &DecoderOptions::default()).map_err(from_symphonia)?;
        // MP4 leaves the channel count to the codec's own configuration (AAC), which the
        // codec reports through the spec of its (still empty) output buffer.
        let channels = params
            .channels
            .map(|c| c.count())
            .or_else(|| params.channel_layout.map(|l| l.into_channels().count()))
            .unwrap_or_else(|| codec.last_decoded().spec().channels.count());
        let channels = u16::try_from(channels)
            .ok()
            .filter(|&c| c > 0)
            .ok_or_else(|| MediaError::Unsupported("unknown channel layout".into()))?;
        let track_id = track.id;
        // An MPEG audio stream without a LAME tag may carry a length Symphonia estimated from
        // the bitrate; only the LAME tag's count (which comes with the encoder delay) is exact.
        let mpeg_audio = matches!(params.codec, CODEC_TYPE_MP1 | CODEC_TYPE_MP2 | CODEC_TYPE_MP3);
        let in_frames = params.time_base.is_none_or(|tb| tb.numer == 1 && tb.denom == rate);
        let declared_frames = params.n_frames.filter(|_| in_frames && (!mpeg_audio || params.delay.is_some()));
        Ok(Source { format, codec, track_id, rate, channels, declared_frames })
    }
}

/// Reads one file as 48 kHz stereo frames.
pub struct Decoder {
    path: PathBuf,
    source: Source,
    /// `None` for 48 kHz sources, which bypass the resampler.
    resampler: Option<ChunkResampler>,
    /// Encoder delay still to drop, in source frames (MP4 edit list; Symphonia trims MP3 and
    /// Vorbis itself).
    skip_source: u64,
    /// Source frames still to keep before the encoder padding, when the file says.
    keep_source: Option<u64>,
    sample_buf: Option<SampleBuffer<f32>>,
    /// Scratch: the current packet as stereo.
    stereo: Vec<f32>,
    /// Program-rate frames decoded but not yet handed out, from `ready_pos` on.
    ready: Vec<f32>,
    ready_pos: usize,
    ended: bool,
    /// A decode error not yet handed to the caller: frames decoded before it are handed out
    /// first. Once handed out, its text, repeated for every later read.
    error: Option<MediaError>,
    failed: Option<String>,
    /// Packets decoded, and packets dropped as damaged.
    good_packets: u64,
    damaged_packets: u64,
    /// Source frames kept so far (after the encoder delay and padding are dropped), and how
    /// many the container says there are, when it says exactly.
    source_frames: u64,
    declared_source_frames: Option<u64>,
}

impl Decoder {
    pub fn open(path: &Path) -> Result<Decoder, MediaError> {
        let source = Source::open(path)?;
        let resampler = if source.rate == PROGRAM_RATE {
            None
        } else {
            Some(ChunkResampler::new(source.rate).map_err(MediaError::Unsupported)?)
        };
        let window = edit_window(path, source.rate, source.track_id as usize);
        let declared_source_frames = match window {
            Some(w) => w.frames.or(source.declared_frames.map(|n| n.saturating_sub(w.skip))),
            None => source.declared_frames,
        };
        Ok(Decoder {
            path: path.to_path_buf(),
            source,
            resampler,
            skip_source: window.map_or(0, |w| w.skip),
            keep_source: window.and_then(|w| w.frames),
            sample_buf: None,
            stereo: Vec::new(),
            ready: Vec::new(),
            ready_pos: 0,
            ended: false,
            error: None,
            failed: None,
            good_packets: 0,
            damaged_packets: 0,
            source_frames: 0,
            declared_source_frames,
        })
    }

    pub fn source_rate(&self) -> u32 {
        self.source.rate
    }

    pub fn source_channels(&self) -> u16 {
        self.source.channels
    }

    /// Appends up to `max_frames` stereo frames at 48 kHz to `out`. Ok(0) = end of file
    /// (so `max_frames` should be at least 1).
    ///
    /// When decoding fails part-way, every frame decoded before the failure is handed out
    /// first (in as many calls as it takes); the call after the last of them returns the
    /// error, and so does every later call. So the frames a file gives before its error are
    /// the same whatever read sizes are used.
    pub fn read(&mut self, out: &mut Vec<f32>, max_frames: usize) -> Result<usize, MediaError> {
        let n = self.fill(max_frames)?;
        out.extend_from_slice(&self.ready[self.ready_pos..self.ready_pos + n * 2]);
        self.consume(n);
        Ok(n)
    }

    /// Discards frames so the next `read` starts at `frame` (48 kHz, counted from file start).
    /// Always decodes from the start of the file: never uses container seeking.
    pub fn skip_to(&mut self, frame: u64) -> Result<(), MediaError> {
        *self = Decoder::open(&self.path)?;
        let mut left = frame;
        while left > 0 {
            let n = self.fill(usize::try_from(left).unwrap_or(usize::MAX).min(STEP_FRAMES))?;
            if n == 0 {
                break;
            }
            self.consume(n);
            left -= n as u64;
        }
        Ok(())
    }

    /// Decodes until `want` frames are ready or the file ends; returns how many are ready, at
    /// most `want`. A decode error ends decoding; it is returned once no frame is left ready.
    fn fill(&mut self, want: usize) -> Result<usize, MediaError> {
        while (self.ready.len() - self.ready_pos) / 2 < want && !self.ended {
            if let Err(e) = self.decode_packet() {
                self.ended = true;
                self.error = Some(e);
            }
        }
        let n = ((self.ready.len() - self.ready_pos) / 2).min(want);
        if n == 0 {
            if let Some(e) = self.error.take() {
                self.failed = Some(e.to_string());
                return Err(e);
            }
            if let Some(msg) = &self.failed {
                return Err(MediaError::Decode(msg.clone()));
            }
        }
        Ok(n)
    }

    fn consume(&mut self, frames: usize) {
        self.ready_pos += frames * 2;
        if self.ready_pos == self.ready.len() {
            self.ready.clear();
            self.ready_pos = 0;
        } else if self.ready_pos >= STEP_FRAMES * 16 {
            self.ready.drain(..self.ready_pos);
            self.ready_pos = 0;
        }
    }

    fn decode_packet(&mut self) -> Result<(), MediaError> {
        let packet = match self.source.format.next_packet() {
            Ok(p) => p,
            Err(SymError::IoError(e)) if e.kind() == io::ErrorKind::UnexpectedEof => return self.finish(),
            Err(SymError::ResetRequired) => {
                return Err(MediaError::Decode("the stream changes format mid-file".into()));
            }
            Err(e) => return Err(from_symphonia(e)),
        };
        if packet.track_id() != self.source.track_id {
            return Ok(());
        }
        let decoded = match self.source.codec.decode(&packet) {
            Ok(d) => d,
            // A damaged packet is dropped; which packets are damaged never changes, so the
            // output stays the same on every decode.
            Err(SymError::DecodeError(_)) => {
                self.damaged_packets += 1;
                return Ok(());
            }
            // Any other codec failure is the file's content (a codec reading past the end of a
            // corrupt packet reports an I/O error, but nothing was read from disk): a decode
            // error, never a transient I/O one.
            Err(SymError::Unsupported(s)) => return Err(MediaError::Unsupported(s.to_string())),
            Err(e) => return Err(MediaError::Decode(e.to_string())),
        };
        self.good_packets += 1;
        let spec = *decoded.spec();
        if spec.rate != self.source.rate {
            return Err(MediaError::Decode("the sample rate changes mid-file".into()));
        }
        let channels = spec.channels.count();
        if channels == 0 {
            return Err(MediaError::Decode("a packet has no channels".into()));
        }
        let capacity = decoded.capacity();
        if self.sample_buf.as_ref().is_none_or(|b| b.capacity() < capacity * channels) {
            self.sample_buf = Some(SampleBuffer::new(capacity as u64, spec));
        }
        let buf = self.sample_buf.as_mut().expect("sample buffer was just made");
        buf.copy_interleaved_ref(decoded);

        let frames = buf.samples().chunks_exact(channels);
        let skip = usize::try_from(self.skip_source).unwrap_or(usize::MAX).min(frames.len());
        self.skip_source -= skip as u64;
        let keep = self.keep_source.map_or(usize::MAX, |k| usize::try_from(k).unwrap_or(usize::MAX));
        self.stereo.clear();
        for frame in frames.skip(skip).take(keep) {
            let right = if channels == 1 { frame[0] } else { frame[1] };
            self.stereo.extend_from_slice(&[frame[0], right]);
        }
        self.source_frames += (self.stereo.len() / 2) as u64;
        if let Some(k) = &mut self.keep_source {
            *k -= (self.stereo.len() / 2) as u64;
        }
        match &mut self.resampler {
            Some(r) => r.push(&self.stereo, &mut self.ready).map_err(MediaError::Decode),
            None => {
                self.ready.extend_from_slice(&self.stereo);
                Ok(())
            }
        }
    }

    /// Once `read` has returned 0: why the frames read are not the whole file, if they are
    /// not — damaged packets were dropped, or the stream stopped short of the length the
    /// container declares (a truncated file). Reading does not fail for either.
    pub(crate) fn incomplete(&self) -> Option<String> {
        if self.damaged_packets > 0 {
            return Some(format!("{} damaged packets", self.damaged_packets));
        }
        match self.declared_source_frames {
            Some(declared) if self.source_frames < declared => Some(format!(
                "the file ends early (truncated): {} of {declared} frames",
                self.source_frames
            )),
            _ => None,
        }
    }

    fn finish(&mut self) -> Result<(), MediaError> {
        self.ended = true;
        if self.good_packets == 0 && self.damaged_packets > 0 {
            return Err(MediaError::Decode(format!("all {} packets are damaged", self.damaged_packets)));
        }
        match &mut self.resampler {
            Some(r) => r.finish(&mut self.ready).map_err(MediaError::Decode),
            None => Ok(()),
        }
    }
}

/// The whole file as interleaved stereo at 48 kHz.
pub fn decode_all(path: &Path) -> Result<Vec<f32>, MediaError> {
    let mut d = Decoder::open(path)?;
    let mut out = Vec::new();
    while d.read(&mut out, STEP_FRAMES)? > 0 {}
    Ok(out)
}

/// Title and artist from the file's tags; empty when there are none or the file cannot be read.
pub fn read_tags(path: &Path) -> Tags {
    let Ok(mut probed) = probe(path) else {
        return Tags::default();
    };
    let mut tags = Tags::default();
    // Container tags first; tags found ahead of the container (ID3v2) fill any gaps.
    if let Some(rev) = probed.format.metadata().current() {
        take_tags(rev, &mut tags);
    }
    if let Some(meta) = probed.metadata.get() {
        if let Some(rev) = meta.current() {
            take_tags(rev, &mut tags);
        }
    }
    tags
}

fn take_tags(rev: &MetadataRevision, tags: &mut Tags) {
    for tag in rev.tags() {
        let slot = match tag.std_key {
            Some(StandardTagKey::TrackTitle) => &mut tags.title,
            Some(StandardTagKey::Artist) => &mut tags.artist,
            _ => continue,
        };
        if slot.is_none() {
            *slot = Some(tag.value.to_string());
        }
    }
}
