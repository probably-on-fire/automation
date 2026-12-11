//! Decoding any supported file to the program format: interleaved stereo `f32` at 48 kHz.
//!
//! Output frame *n* is the same whatever read sizes were asked for and wherever reading
//! started: decoding always runs from the file's first frame (no container seeking), and
//! resampling works in fixed chunks counted from that frame.
//!
//! Symphonia reads every container and decodes every codec but two: Opus packets (from its Ogg
//! reader) go to libopus ([`crate::opus`]), and MPEG audio inside a WAV file is found by
//! [`crate::wav_mpeg`] and read by Symphonia's MPEG audio reader from the `data` chunk's bytes.
//! See `docs/engine/formats.md` for the list of formats and what is trimmed from each.

use std::fmt;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::{
    self, CODEC_TYPE_ADPCM_IMA_WAV, CODEC_TYPE_ADPCM_MS, CODEC_TYPE_ALAC, CODEC_TYPE_MP1, CODEC_TYPE_MP2,
    CODEC_TYPE_MP3, CODEC_TYPE_NULL, CODEC_TYPE_OPUS, CODEC_TYPE_PCM_ALAW, CODEC_TYPE_PCM_MULAW, CodecParameters,
    DecoderOptions,
};
use symphonia::core::errors::Error as SymError;
use symphonia::core::formats::{FormatOptions, FormatReader};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::{MetadataOptions, MetadataRevision, StandardTagKey};
use symphonia::core::probe::{Hint, ProbeResult};
use symphonia::default::formats::MpaReader;

use crate::cart::CartTimers;
use crate::mp4_edit::{EditWindow, window_in};
use crate::opus::{OpusCodec, parse_head};
use crate::resample::ChunkResampler;
use crate::wav_mpeg::{self, WAVE_FORMAT_MPEGLAYER3, WavChunks, Window};

/// The program sample rate, in Hz.
pub const PROGRAM_RATE: u32 = 48_000;

/// The source sample rates Aired plays.
pub(crate) const SOURCE_RATES: std::ops::RangeInclusive<u32> = 8_000..=384_000;

/// Frames handed over per internal step when a whole file is read or skipped.
const STEP_FRAMES: usize = 4096;
/// The delay of the MPEG audio synthesis filterbank, in samples: layer I and II output lags the
/// input by 481 samples (512 − 32 + 1), layer III by 529 (its hybrid filterbank adds 48).
/// Symphonia trims an MP3's delay itself only from its LAME tag; a stream with no such tag (any
/// layer I or II stream, MPEG audio in a WAV file) has this much dropped here.
const MPEG_L12_DECODER_DELAY: u64 = 481;
const MPEG_L3_DECODER_DELAY: u64 = 529;
/// The largest ALAC frame length taken: Apple's encoder writes 4096; Symphonia allocates a
/// buffer of this many samples per channel from the file's own field.
const MAX_ALAC_FRAME_LENGTH: u32 = 1 << 16;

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

impl MediaError {
    /// The same error again (an I/O error keeps its kind and text).
    fn repeat(&self) -> MediaError {
        match self {
            MediaError::Io(e) => MediaError::Io(io::Error::new(e.kind(), e.to_string())),
            MediaError::Unsupported(s) => MediaError::Unsupported(s.clone()),
            MediaError::Decode(s) => MediaError::Decode(s.clone()),
            MediaError::Rejected(s) => MediaError::Rejected(s.clone()),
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

/// Runs a call into Symphonia, turning a panic into a decode error. Symphonia 0.5's readers
/// and codecs index slices with sizes read from the file (ALAC slices its output to a
/// partial frame's sample count, for one), so a hostile file can make them panic; that must
/// reject the file, not take the process down. Whatever panicked is not used again: the
/// caller ends the stream on the error.
///
/// The default panic hook still prints the panic's message to stderr; the error carries it too.
pub(crate) fn guarded<T>(what: &str, call: impl FnOnce() -> Result<T, MediaError>) -> Result<T, MediaError> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(call)) {
        Ok(result) => result,
        Err(payload) => {
            let message = payload
                .downcast_ref::<&str>()
                .map(|s| s.to_string())
                .or_else(|| payload.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "no message".into());
            Err(MediaError::Decode(format!("the {what} panicked on this file: {message}")))
        }
    }
}

/// What one walk of a file's structure found. Every open reads the file's chunk or box list
/// once, here, and hands the same open file on to Symphonia.
struct Layout {
    file: File,
    /// A RIFF/WAVE file's chunks (when its chunk list is readable up to `data`).
    wav: Option<WavChunks>,
    /// An AIFF file's sound chunk size ([`crate::aiff::sound_bytes_in`]).
    sound_bytes: Option<u64>,
    /// A CAF file's packet table.
    caf: Option<crate::caf::PacketTable>,
    /// An MP4 file's `moov` body, already checked by the pre-flight.
    moov: Option<Vec<u8>>,
    /// An Ogg Opus file whose first audio page's granule position is short of its samples
    /// ([`crate::opus::first_page_short`]).
    opus_short: Option<crate::opus::ShortFirstPage>,
}

impl Layout {
    /// Opens the file and runs the pre-flight checks ([`crate::preflight`]) and the format's
    /// own chunk walk on the one handle, which comes back at the start of the file.
    fn read(path: &Path) -> Result<Layout, MediaError> {
        let mut file = File::open(path)?;
        let len = file.metadata()?.len();
        let mut head = [0u8; 12];
        let whole_head = match io::Read::read_exact(&mut file, &mut head) {
            Ok(()) => true,
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => false,
            Err(e) => return Err(e.into()),
        };
        let mut layout = Layout { file, wav: None, sound_bytes: None, caf: None, moov: None, opus_short: None };
        let file = &mut layout.file;
        if whole_head && &head[..4] == b"caff" {
            // The pre-flight check of a CAF file is this same walk.
            layout.caf = crate::caf::walk(file, len)?;
        } else if whole_head && &head[..4] == b"RIFF" && &head[8..] == b"WAVE" {
            layout.wav = wav_mpeg::find_in(file, len)?;
            // MPEG in WAV is read by our own window, not Symphonia's RIFF reader.
            if !layout.wav.is_some_and(|w| wav_mpeg::is_mpeg(w.tag)) {
                crate::preflight::check_stream(file, len)?;
            }
        } else {
            layout.moov = crate::preflight::check_stream(file, len)?;
            if whole_head && &head[..4] == b"FORM" {
                layout.sound_bytes = crate::aiff::sound_bytes_in(file, len);
            } else if whole_head && &head[..4] == b"OggS" {
                layout.opus_short = crate::opus::first_page_short(file, len);
            }
        }
        io::Seek::seek(file, io::SeekFrom::Start(0))?;
        Ok(layout)
    }

    /// The MPEG-in-WAV chunks, when that is what the file is.
    fn wav_mpeg(&self) -> Option<WavChunks> {
        self.wav.filter(|w| wav_mpeg::is_mpeg(w.tag))
    }
}

/// Symphonia's probe of an open file (positioned at its start).
fn probe(path: &Path, file: File) -> Result<ProbeResult, MediaError> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    hint.with_extension(ext);
    let options = FormatOptions { enable_gapless: true, ..Default::default() };
    guarded("format reader", || {
        symphonia::default::get_probe()
            .format(&hint, mss, &options, &MetadataOptions::default())
            .map_err(from_symphonia)
    })
}

/// What decodes the track's packets.
enum Codec {
    Symphonia(Box<dyn codecs::Decoder>),
    Opus(OpusCodec),
}

/// The demuxer and codec for the file's audio track, positioned at its first packet.
struct Source {
    format: Box<dyn FormatReader>,
    codec: Codec,
    track_id: u32,
    rate: u32,
    channels: u16,
    /// Source frames the container says the stream holds, when that count is exact (after
    /// `skip` is dropped).
    declared_frames: Option<u64>,
    /// Source frames to drop from the start, which the container reader does not drop itself:
    /// an Opus stream's pre-skip, an MPEG audio decoder's delay, a CAF file's priming.
    skip: u64,
    /// Source frames to keep after `skip`, when the file says (a WAV `fact` chunk, a CAF
    /// packet table, an AIFF sound chunk's size).
    keep: Option<u64>,
    /// Why the file is known to be cut short, or its end cannot be known (an Ogg stream
    /// without its last page, a WAV data chunk that says more than the file holds).
    cut: Option<String>,
    /// An MP4 track's edit list window (encoder delay and padding), when it has one.
    edit: Option<EditWindow>,
}

impl Source {
    fn open(path: &Path) -> Result<Source, MediaError> {
        let layout = Layout::read(path)?;
        if let Some(wav) = layout.wav_mpeg() {
            return Source::open_wav_mpeg(layout.file, wav);
        }
        let format = probe(path, layout.file)?.format;
        let mut source = Source::from_format(format)?;
        source.edit = layout.moov.as_deref().and_then(|moov| window_in(moov, source.rate, source.track_id as usize));
        let params = source.params().clone();
        let codec = params.codec;
        match codec {
            // A layer I or II file carries no gapless tag: its decoder delay is dropped here.
            CODEC_TYPE_MP1 | CODEC_TYPE_MP2 if params.delay.is_none() && source.edit.is_none() => {
                source.skip = MPEG_L12_DECODER_DELAY;
            }
            // Symphonia counts an ADPCM WAV file in whole blocks; the fact chunk says how many
            // samples are real.
            CODEC_TYPE_ADPCM_MS | CODEC_TYPE_ADPCM_IMA_WAV => {
                if let Some(fact) = layout.wav.and_then(|w| w.fact) {
                    source.keep = Some(u64::from(fact));
                    source.declared_frames = source.keep;
                }
            }
            _ => {}
        }
        if let Some(bytes) = layout.sound_bytes {
            // Symphonia reads the sound chunk's 8-byte header as samples' room (see aiff.rs).
            let bits = params.bits_per_coded_sample.or(params.bits_per_sample);
            let bytes_per_sample = match (codec, bits) {
                (CODEC_TYPE_PCM_ALAW | CODEC_TYPE_PCM_MULAW, _) => Some(1),
                (_, Some(b)) if b > 0 => Some(u64::from(b.div_ceil(8))),
                _ => None,
            };
            if let Some(size) = bytes_per_sample {
                let frames = bytes / (size * u64::from(source.channels));
                source.keep = Some(frames);
                source.declared_frames = Some(frames);
            }
        }
        match (&source.codec, layout.opus_short) {
            // RFC 7845 §4.5: the only audio page, ending the stream, with a granule short of
            // its samples: end trimming, valid. The stream ends at that granule (pre-skip
            // included). Symphonia's Ogg reader takes the shortfall for a start delay instead
            // (and trims nothing), so the length is set here.
            (Codec::Opus(_), Some(page)) if page.ends_stream => {
                let frames = page.granule.saturating_sub(source.skip);
                source.keep = Some(frames);
                source.declared_frames = Some(frames);
            }
            // On a page that does not end the stream it would trim the start, which libopusfile
            // refuses. The audio plays, but is not accepted.
            (Codec::Opus(_), Some(page)) => {
                source.cut.get_or_insert(format!(
                    "the first audio page, which does not end the stream, says its audio starts {} samples \
                     in (a start trim Aired does not apply)",
                    page.short
                ));
            }
            _ => {}
        }
        if let Some(table) = layout.caf {
            // Symphonia counts the packet table's valid frames but plays the priming too.
            source.skip = table.priming;
            source.keep = Some(table.valid_frames);
            // A table with neither priming nor remainder may count whole packets, the last one
            // short (ffmpeg writes ALAC so): its count is a limit, not a promise.
            source.declared_frames = (table.priming > 0 || table.remainder > 0).then_some(table.valid_frames);
        }
        Ok(source)
    }

    /// MPEG audio in a WAV file: the `data` chunk read as an MPEG audio stream, which must be
    /// what the `fmt` chunk says (layer, rate, channels).
    fn open_wav_mpeg(file: File, wav: WavChunks) -> Result<Source, MediaError> {
        let window = Window::new(file, wav.data)?;
        let mss = MediaSourceStream::new(Box::new(window), Default::default());
        let options = FormatOptions { enable_gapless: true, ..Default::default() };
        let reader = guarded("MPEG reader", || {
            MpaReader::try_new(mss, &options).map_err(|e| match e {
                SymError::IoError(e) if e.kind() != io::ErrorKind::UnexpectedEof => MediaError::Io(e),
                other => MediaError::Rejected(format!("the WAV file's data chunk is not MPEG audio: {other}")),
            })
        })?;
        let format: Box<dyn FormatReader> = Box::new(reader);
        let mut source = Source::from_format(format)?;
        let params = source.params();
        let layer3 = params.codec == CODEC_TYPE_MP3;
        if layer3 != (wav.tag == WAVE_FORMAT_MPEGLAYER3) || !matches!(params.codec, CODEC_TYPE_MP1 | CODEC_TYPE_MP2 | CODEC_TYPE_MP3) {
            return Err(MediaError::Rejected("the data chunk holds another MPEG layer than the fmt chunk names".into()));
        }
        if source.rate != wav.rate || source.channels != wav.channels {
            return Err(MediaError::Rejected(format!(
                "the fmt chunk says {} Hz, {} channels; the MPEG stream is {} Hz, {} channels",
                wav.rate, wav.channels, source.rate, source.channels
            )));
        }
        // A LAME tag inside the data (some converters keep one) makes Symphonia trim itself.
        if params.delay.is_none() {
            source.skip = if layer3 { MPEG_L3_DECODER_DELAY } else { MPEG_L12_DECODER_DELAY };
        }
        // The fact chunk is a length, but not an exact promise: an encoder writes the samples it
        // was given, a remuxer or broadcast tool often whole frames (the decoder's delay and
        // the encoder's padding included). So it limits what is kept, and whether the file is
        // whole is judged by its data chunk instead.
        source.keep = wav.fact.map(u64::from);
        source.declared_frames = None;
        if let Some((says, holds)) = wav.data_cut {
            source.cut = Some(format!("the data chunk says {says} bytes, the file holds {holds} (truncated)"));
        }
        Ok(source)
    }

    fn from_format(format: Box<dyn FormatReader>) -> Result<Source, MediaError> {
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
        let track_id = track.id;
        let in_frames = params.time_base.is_none_or(|tb| tb.numer == 1 && tb.denom == rate);
        if params.codec == CODEC_TYPE_OPUS {
            let head = parse_head(params.extra_data.as_deref().unwrap_or_default())?;
            let codec = OpusCodec::new(&head)?;
            let skip = u64::from(head.pre_skip);
            // The last page's granule position counts the pre-skip too (RFC 7845 §4).
            let declared_frames = params.n_frames.filter(|_| in_frames).map(|n| n.saturating_sub(skip));
            return Ok(Source {
                format,
                codec: Codec::Opus(codec),
                track_id,
                rate,
                channels: head.channels,
                cut: declared_frames
                    .is_none()
                    .then(|| "the stream has no last page, so its end is unknown (truncated)".to_string()),
                declared_frames,
                skip,
                keep: None,
                edit: None,
            });
        }
        let mut params = params.clone();
        if params.codec == CODEC_TYPE_ALAC {
            params.extra_data = Some(alac_config(&params)?);
        }
        let params = &params;
        let codec = guarded("codec", || {
            symphonia::default::get_codecs().make(params, &DecoderOptions::default()).map_err(from_symphonia)
        })?;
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
        // An MPEG audio stream without a LAME tag may carry a length Symphonia estimated from
        // the bitrate; only the LAME tag's count (which comes with the encoder delay) is exact.
        let mpeg_audio = matches!(params.codec, CODEC_TYPE_MP1 | CODEC_TYPE_MP2 | CODEC_TYPE_MP3);
        let declared_frames = params.n_frames.filter(|_| in_frames && (!mpeg_audio || params.delay.is_some()));
        Ok(Source {
            format,
            codec: Codec::Symphonia(codec),
            track_id,
            rate,
            channels,
            declared_frames,
            skip: 0,
            keep: None,
            cut: None,
            edit: None,
        })
    }

    fn params(&self) -> &CodecParameters {
        &self.format.tracks().iter().find(|t| t.id == self.track_id).expect("the track is the reader's").codec_params
    }
}

/// The ALAC configuration Symphonia's decoder takes (24 bytes, or 48 with a channel layout)
/// from a file's magic cookie. A CAF file's cookie may come wrapped in `frma` and `alac` atoms
/// (as ffmpeg and older Apple tools write it, and Apple's decoder accepts): they are unwrapped.
///
/// Symphonia allocates a buffer of the configuration's frame length per channel before checking
/// it; a hostile file could ask for gigabytes. Apple's encoder writes 4096.
fn alac_config(params: &CodecParameters) -> Result<Box<[u8]>, MediaError> {
    let mut cookie = params.extra_data.as_deref().unwrap_or_default();
    for atom in [b"frma", b"alac"] {
        if cookie.len() >= 12 && &cookie[4..8] == atom {
            cookie = &cookie[12..];
        }
    }
    let cookie = match cookie.len() {
        24 | 48 => cookie,
        n if n > 24 => &cookie[..24],
        _ => return Err(MediaError::Unsupported("ALAC without its configuration".into())),
    };
    let frame_length = u32::from_be_bytes([cookie[0], cookie[1], cookie[2], cookie[3]]);
    if !(1..=MAX_ALAC_FRAME_LENGTH).contains(&frame_length) {
        return Err(MediaError::Rejected(format!("ALAC frame length {frame_length} is outside 1..={MAX_ALAC_FRAME_LENGTH}")));
    }
    Ok(cookie.into())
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
    /// first. Once handed out, it is kept and repeated, of the same kind and text, for every
    /// later read.
    error: Option<MediaError>,
    failed: Option<MediaError>,
    /// Packets decoded, and packets dropped as damaged.
    good_packets: u64,
    damaged_packets: u64,
    /// Why the file is known to be cut short (see `Source::cut`).
    cut: Option<String>,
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
        let window = source.edit;
        let declared_source_frames = match window {
            // An edit's length is in the movie's timescale (often milliseconds), so it can round
            // past what the track holds; what the track holds is the most that can come out.
            Some(w) => {
                let held = source.declared_frames.map(|n| n.saturating_sub(w.skip));
                match (w.frames, held) {
                    (Some(f), Some(h)) => Some(f.min(h)),
                    (f, h) => f.or(h),
                }
            }
            None => source.declared_frames,
        };
        let (skip_source, keep_source) = match window {
            Some(w) => (w.skip, w.frames),
            None => (source.skip, source.keep),
        };
        Ok(Decoder {
            path: path.to_path_buf(),
            cut: source.cut.clone(),
            source,
            resampler,
            skip_source,
            keep_source,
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
                self.failed = Some(e.repeat());
                return Err(e);
            }
            if let Some(e) = &self.failed {
                return Err(e.repeat());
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
        let format = &mut self.source.format;
        let packet = match guarded("format reader", || Ok(format.next_packet()))? {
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
        let (samples, channels): (&[f32], usize) = match &mut self.source.codec {
            Codec::Symphonia(codec) => {
                let decoded = match guarded("codec", || Ok(codec.decode(&packet)))? {
                    Ok(d) => d,
                    // A damaged packet is dropped; which packets are damaged never changes, so
                    // the output stays the same on every decode.
                    Err(SymError::DecodeError(_)) => {
                        self.damaged_packets += 1;
                        return Ok(());
                    }
                    // Any other codec failure is the file's content (a codec reading past the
                    // end of a corrupt packet reports an I/O error, but nothing was read from
                    // disk): a decode error, never a transient I/O one.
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
                (buf.samples(), channels)
            }
            Codec::Opus(codec) => {
                let channels = codec.channels();
                let Ok(pcm) = codec.decode(packet.buf()) else {
                    // As for Symphonia's codecs: a packet the decoder rejects is dropped.
                    self.damaged_packets += 1;
                    return Ok(());
                };
                self.good_packets += 1;
                // The Ogg reader marks what lies outside the stream (past its last granule
                // position) for the codec to drop; libopus does not, so it is dropped here.
                let total = pcm.len() / channels;
                let start = usize::try_from(packet.trim_start()).unwrap_or(usize::MAX).min(total);
                let end = total.saturating_sub(usize::try_from(packet.trim_end()).unwrap_or(usize::MAX)).max(start);
                (&pcm[start * channels..end * channels], channels)
            }
        };

        let frames = samples.chunks_exact(channels);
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
        if let Some(why) = &self.cut {
            return Some(why.clone());
        }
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
    read_tags_and_cues(path).0
}

/// Title and artist, and the cue points the tags give (`CUE_IN`, `CUE_OUT`, `SEGUE`, `INTRO`,
/// in seconds: see [`crate::cart::CartTimers`]; here in 48 kHz frames). The cue points are
/// `None` when no tag gives one.
pub(crate) fn read_tags_and_cues(path: &Path) -> (Tags, Option<CartTimers>) {
    let Ok(mut probed) = Layout::read(path).and_then(|layout| probe(path, layout.file)) else {
        return (Tags::default(), None);
    };
    let mut tags = Tags::default();
    let mut cues = TagCues::default();
    // Container tags first; tags found ahead of the container (ID3v2) fill any gaps.
    if let Some(rev) = probed.format.metadata().current() {
        take_tags(rev, &mut tags, &mut cues);
    }
    if let Some(meta) = probed.metadata.get() {
        if let Some(rev) = meta.current() {
            take_tags(rev, &mut tags, &mut cues);
        }
    }
    (tags, cues.any.then_some(cues.timers))
}

#[derive(Default)]
struct TagCues {
    timers: CartTimers,
    any: bool,
}

/// A tag's cue point: its key's last part (after any `:`, so `TXXX:CUE_IN` and
/// `com.apple.iTunes:CUE_IN` count, as does a Vorbis comment `cue_in`), and a time in seconds
/// (a decimal number, at least 0), as a 48 kHz frame. Anything else is not a cue point.
fn tag_cue(key: &str, value: &str, cues: &mut TagCues) {
    let name = key.rsplit(':').next().unwrap_or(key).trim();
    let slot = match name.to_ascii_uppercase().as_str() {
        "CUE_IN" => &mut cues.timers.start,
        "CUE_OUT" => &mut cues.timers.end,
        "SEGUE" => &mut cues.timers.segue,
        "INTRO" => &mut cues.timers.intro_end,
        _ => return,
    };
    let Ok(seconds) = value.trim().parse::<f64>() else { return };
    if !(seconds.is_finite() && seconds >= 0.0) {
        return;
    }
    let frame = (seconds * f64::from(PROGRAM_RATE)).round();
    if frame > f64::from(u32::MAX) {
        return;
    }
    if slot.is_none() {
        *slot = Some(frame as u32);
        cues.any = true;
    }
}

fn take_tags(rev: &MetadataRevision, tags: &mut Tags, cues: &mut TagCues) {
    for tag in rev.tags() {
        if tag.std_key.is_none() {
            tag_cue(&tag.key, &tag.value.to_string(), cues);
        }
        let slot = match tag.std_key {
            Some(StandardTagKey::TrackTitle) => &mut tags.title,
            Some(StandardTagKey::Artist) => &mut tags.artist,
            _ => continue,
        };
        // RIFF INFO strings keep their terminating NUL, ID3v1 pads with spaces: neither is
        // part of the name. A tag that is nothing else counts as absent.
        let value = tag.value.to_string();
        let value = value.trim_end_matches(|c: char| c == '\0' || c.is_whitespace());
        if slot.is_none() && !value.is_empty() {
            *slot = Some(value.to_string());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use symphonia::core::audio::AudioBufferRef;
    use symphonia::core::codecs::{CodecDescriptor, FinalizeResult};
    use symphonia::core::formats::Packet;

    #[test]
    fn a_panic_inside_guarded_is_an_error() {
        let r: Result<(), MediaError> = guarded("codec", || panic!("bad slice"));
        assert!(matches!(r, Err(MediaError::Decode(ref m)) if m.contains("panicked") && m.contains("bad slice")), "{r:?}");
        let r: Result<(), MediaError> = guarded("codec", || panic!("{}", String::from("owned")));
        assert!(matches!(r, Err(MediaError::Decode(ref m)) if m.contains("owned")), "{r:?}");
        assert_eq!(guarded("codec", || Ok(7)).unwrap(), 7);
    }

    /// A codec that decodes `left` packets with the real one, then panics.
    struct PanicsAfter {
        inner: Box<dyn codecs::Decoder>,
        left: u32,
    }

    impl codecs::Decoder for PanicsAfter {
        fn try_new(_: &CodecParameters, _: &DecoderOptions) -> symphonia::core::errors::Result<Self> {
            Err(SymError::Unsupported("test codec"))
        }
        fn supported_codecs() -> &'static [CodecDescriptor] {
            &[]
        }
        fn reset(&mut self) {
            self.inner.reset();
        }
        fn codec_params(&self) -> &CodecParameters {
            self.inner.codec_params()
        }
        fn decode(&mut self, packet: &Packet) -> symphonia::core::errors::Result<AudioBufferRef<'_>> {
            if self.left == 0 {
                panic!("test codec panic");
            }
            self.left -= 1;
            self.inner.decode(packet)
        }
        fn finalize(&mut self) -> FinalizeResult {
            self.inner.finalize()
        }
        fn last_decoded(&self) -> AudioBufferRef<'_> {
            self.inner.last_decoded()
        }
    }

    /// A codec that panics mid-file: what it decoded before comes out, then the panic is a
    /// decode error at that frame, on that read and every later one (the codec is not called
    /// again). The process goes on.
    #[test]
    fn a_codec_that_panics_fails_the_decoder_at_that_frame() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/audio/tone-48k-stereo.flac");
        let whole = decode_all(&path).unwrap();
        let mut d = Decoder::open(&path).unwrap();
        let inner = symphonia::default::get_codecs().make(d.source.params(), &DecoderOptions::default()).unwrap();
        d.source.codec = Codec::Symphonia(Box::new(PanicsAfter { inner, left: 3 }));
        let mut out = Vec::new();
        let error = loop {
            match d.read(&mut out, 1000) {
                Ok(0) => panic!("the decoder ended without the codec's panic"),
                Ok(_) => {}
                Err(e) => break e.to_string(),
            }
        };
        assert!(error.contains("panicked") && error.contains("test codec panic"), "{error}");
        assert!(!out.is_empty() && out.len() < whole.len(), "{} of {} samples", out.len(), whole.len());
        assert!(out[..] == whole[..out.len()], "what came out before the panic differs");
        assert_eq!(d.read(&mut out, 1000).unwrap_err().to_string(), error);
    }
}
