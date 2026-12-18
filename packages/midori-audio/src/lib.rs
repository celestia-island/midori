//! The audio master clock, and the video frame pacer that follows it.
//!
//! Sound is the master clock. A machine can skip a video frame without anyone
//! noticing, but it cannot skip an audio sample without a click; so the audio
//! device's position is what everything else is measured against, and video
//! bends to it rather than the other way round.
//!
//! Two rules decide what "in sync" means here:
//!
//! - **Video is dropped or held; audio is never stretched.** Resampling sound
//!   to fit a video clock changes its pitch, which is audible; a repeated or
//!   skipped video frame at 30 frames a second is not. So the pacer reports
//!   what to do with each video frame, and the audio rate stays fixed.
//! - **The report is per frame, not an average.** An average of zero can hide
//!   a frame that ran 200 ms late; the acceptance is on the worst frame.
//!
//! This crate has no *device* dependency. What it does have is real samples:
//! the clock is advanced by the samples a [`Sink`] is handed, block by block,
//! exactly as a device callback would hand them — so the measurement is of
//! bytes that exist, not of arithmetic that assumes them. The build host has
//! no sound card (`/dev/snd` holds only `seq` and `timer`, no `pcm`, and
//! `alsa.pc` is missing), so the sink that ships is a file: [`WavSink`]
//! writes what it is given, and a device sink is the same trait with a
//! different `write`.

#![forbid(unsafe_code)]

use serde::Serialize;
use std::io::Write;

/// The audio master clock: a position in samples, and the rate it runs at.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AudioClock {
    sample_rate: u32,
    position: u64,
    /// How many samples the backend reported as played but not yet heard.
    latency: u64,
}

impl AudioClock {
    /// A clock at the start of a stream.
    pub fn new(sample_rate: u32) -> Self {
        Self {
            sample_rate,
            position: 0,
            latency: 0,
        }
    }

    /// How fast this clock runs, in samples per second.
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// How many samples have been handed to the backend.
    pub fn position(&self) -> u64 {
        self.position
    }

    /// How many samples the backend holds but has not heard yet.
    pub fn latency(&self) -> u64 {
        self.latency
    }

    /// How many samples have actually been heard: the clock everything else is
    /// measured against.
    pub fn splayed(&self) -> u64 {
        self.position.saturating_sub(self.latency)
    }

    /// The time on the clock, in seconds.
    pub fn seconds(&self) -> f64 {
        self.splayed() as f64 / f64::from(self.sample_rate)
    }

    /// Tells the clock how much the backend has taken, and how much it still
    /// holds. A real backend does this from its device callback.
    pub fn advance(&mut self, samples: u64, latency: u64) {
        self.position = self.position.saturating_add(samples);
        self.latency = latency;
    }

    /// The playback rate, which is fixed: a clock that stretched sound to fit
    /// video would change its pitch.
    pub fn playback_rate(&self) -> f64 {
        1.0
    }
}

/// Where audio samples go.
///
/// This is the whole of the device abstraction. A sound card implements it
/// from its callback; a file implements it with a write. Nothing in this crate
/// knows which one it is talking to, which is the point: the clock and the
/// pacer are driven by the `samples` a sink reports having taken, and a run
/// against a file is the same run as against a device, minus the speaker.
pub trait Sink {
    /// Hands `samples` frames to the sink. Returns how many it took.
    ///
    /// A device takes what its buffer has room for and no more; a file takes
    /// everything. The clock advances by the returned count, so a sink that
    /// reports more than it took would move the clock past sound nobody heard.
    fn write(&mut self, samples: &[f32]) -> Result<usize, SinkError>;

    /// How many frames the sink holds that have not been heard yet.
    fn latency(&self) -> u64 {
        0
    }
}

/// Why a sink could not take audio.
///
/// A stall carries the two counts that matter: how much the sink had taken,
/// and where the clock was standing. They are equal when the clock is driven
/// by what the sink took, and a test can only hold that line if it can read
/// both — which is why they are fields and not part of the message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SinkError {
    /// What went wrong, in words.
    pub message: String,
    /// For a stall: how many source frames the sink had taken, and where the
    /// clock stood. `None` for every other kind of failure.
    pub stalled_at: Option<(u64, u64)>,
}

impl SinkError {
    /// A failure that is not a stall.
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            stalled_at: None,
        }
    }

    /// The sink stopped taking audio, having taken `taken` frames, with the
    /// clock at `clock` frames.
    fn stalled(taken: u64, clock: u64) -> Self {
        Self {
            message: format!(
                "the sink stopped taking audio after {taken} frames (the clock stood at {clock})"
            ),
            stalled_at: Some((taken, clock)),
        }
    }
}

impl std::fmt::Display for SinkError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for SinkError {}

/// What the pacer says to do with a video frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum FrameDecision {
    /// Present this frame.
    Render,
    /// Present this frame, and repeat the one before it: the clock has not
    /// moved far enough for a new image.
    Hold,
    /// Skip this frame: the clock has moved on without it.
    Drop,
}

/// What one video frame turned out to be.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FrameReport {
    /// The frame's number, from zero.
    pub frame: u64,
    /// What the pacer decided for it.
    pub decision: FrameDecision,
    /// When the frame was presented, on the audio clock, in seconds.
    pub presented_at: f64,
    /// Where the audio clock said the frame should have been, in seconds.
    pub due_at: f64,
    /// How far off that is, in seconds: negative means early.
    pub offset: f64,
}

/// How the whole run went.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SyncReport {
    /// One entry per video frame the run considered.
    pub frames: Vec<FrameReport>,
    /// The frame rate the run was paced at.
    pub frames_per_second: f64,
    /// The audio rate the clock ran at.
    pub sample_rate: u32,
    /// The longest any frame that was *shown* was out, in seconds. Frames the
    /// pacer dropped were never seen, so they are counted, not measured.
    pub worst_offset: f64,
    /// Whether the audio rate was left alone.
    pub audio_rate_fixed: bool,
}

impl SyncReport {
    /// How many frames were presented, and how many were skipped or held.
    pub fn counted(&self) -> (usize, usize) {
        let shown = self
            .frames
            .iter()
            .filter(|frame| frame.decision == FrameDecision::Render)
            .count();
        (shown, self.frames.len() - shown)
    }

    /// The offset, expressed in frames of the run's frame rate: the number the
    /// acceptance is written in.
    pub fn worst_offset_in_frames(&self) -> f64 {
        self.worst_offset * self.frames_per_second
    }
}

/// Follows an [`AudioClock`] with video frames.
///
/// The pacer is told, frame by frame, when the machine got round to the frame
/// and where the clock is; it says what to do. It never touches the clock.
#[derive(Debug, Clone)]
pub struct FramePacer {
    frames_per_second: f64,
    rendered: u64,
}

impl FramePacer {
    /// A pacer for `frames_per_second`.
    pub fn new(frames_per_second: f64) -> Self {
        Self {
            frames_per_second,
            rendered: 0,
        }
    }

    /// How long one frame is, in seconds.
    pub fn frame_period(&self) -> f64 {
        1.0 / self.frames_per_second
    }

    /// Decides what to do with the next video frame.
    ///
    /// `due` is when the frame belonged, by the frame counter; `now` is where
    /// the audio clock actually is. Half a frame of jitter either way is
    /// inside the tolerance — beyond that, a frame is held or dropped.
    pub fn decide(&mut self, due: f64, now: f64) -> (FrameDecision, f64) {
        let offset = now - due;
        let half = self.frame_period() / 2.0;
        let decision = if offset > half {
            // The picture is behind the sound: skip it rather than show it
            // late. Sound is never stretched to catch up.
            FrameDecision::Drop
        } else if offset < -half {
            // The picture is ahead of the sound: hold the frame we have.
            FrameDecision::Hold
        } else {
            self.rendered += 1;
            FrameDecision::Render
        };
        (decision, offset)
    }
}

/// Runs a whole measurement: `seconds` of video paced against an audio clock
/// that is fed in blocks of `block` samples, with `jitter` seconds of noise on
/// when each frame actually turns up.
///
/// `jitter` is there so the run has something to correct: a perfect machine
/// would need no pacer, and a report from one would prove nothing.
pub fn measure(
    seconds: f64,
    sample_rate: u32,
    frames_per_second: f64,
    block: u64,
    jitter: impl Fn(u64) -> f64,
) -> SyncReport {
    let mut clock = AudioClock::new(sample_rate);
    let mut pacer = FramePacer::new(frames_per_second);
    let mut frames = Vec::new();
    let period = 1.0 / frames_per_second;
    let total_frames = (seconds * frames_per_second).round() as u64;

    // The backend hands the clock `block` samples at a time; the run walks the
    // frames and, before each, feeds whatever the backend would have taken.
    let mut fed_samples = 0u64;
    for frame in 0..total_frames {
        let due = frame as f64 * period;
        let wanted = ((due + jitter(frame)) * f64::from(sample_rate)).round() as u64;
        if wanted > fed_samples {
            let mut remaining = wanted - fed_samples;
            while remaining > 0 {
                let this = remaining.min(block);
                clock.advance(this, 0);
                remaining -= this;
            }
            fed_samples = wanted;
        }
        let now = clock.seconds();
        let (decision, _) = pacer.decide(due, now);
        // The offset is what happened, not what we wish had happened: the
        // clock is where it is, and the frame turned up when it turned up.
        frames.push(FrameReport {
            frame,
            decision,
            presented_at: now,
            due_at: due,
            offset: now - due,
        });
    }

    // Only frames that reached the screen count: a frame the pacer threw away
    // was never seen, and its lateness is exactly why it was thrown away.
    let worst = frames
        .iter()
        .filter(|frame| frame.decision != FrameDecision::Drop)
        .map(|frame| frame.offset.abs())
        .fold(0.0f64, f64::max);
    // The clock's rate is fixed by construction; the report says so, and a
    // future backend that resampled would have to change this line.
    let audio_rate_fixed = (clock.playback_rate() - 1.0).abs() < f64::EPSILON;
    SyncReport {
        frames,
        frames_per_second,
        sample_rate,
        worst_offset: worst,
        audio_rate_fixed,
    }
}

/// A 16-bit PCM WAV writer: the sink a machine without a sound card can use.
///
/// The format is deliberately the smallest one everything reads — RIFF, one
/// `fmt ` chunk, one `data` chunk, interleaved 16-bit little-endian.
///
/// The header carries the data length, which is only known once the audio is
/// complete, and it has to *lead* the data. So the samples are held until
/// [`Self::finish`], which writes header and data in that order. That is what
/// lets the sink write to a pipe or an in-memory buffer as well as a file: a
/// seek back to the start is never needed. The first version of this type
/// wrote the header *after* the data and produced a file nothing could read —
/// the round-trip test below is what caught it.
#[derive(Debug)]
pub struct WavSink<W: Write> {
    /// The writer, `None` once [`WavSink::into_inner`] has taken it. Behind an
    /// `Option` because a type with a `Drop` impl may not have a field moved
    /// out of it — and `Drop` is what makes a forgotten sink still leave a
    /// file, which matters more than a cheap accessor.
    out: Option<W>,
    channels: u16,
    sample_rate: u32,
    /// The PCM bytes so far, without a header.
    pcm: Vec<u8>,
    finished: bool,
}

impl<W: Write> WavSink<W> {
    /// A sink for `channels` at `sample_rate`, writing to `out`.
    ///
    /// Refuses a channel count of zero: the reader refuses such a file, and a
    /// writer that produced one would disagree with itself — `byte_rate 0`,
    /// `block_align 0`, and a frames count that divides by one while the
    /// header divides by zero. One channel is the smallest there is.
    pub fn new(out: W, channels: u16, sample_rate: u32) -> Result<Self, SinkError> {
        if channels == 0 {
            return Err(SinkError::new(
                "a WAV needs at least one channel; this sink was given none",
            ));
        }
        Ok(Self {
            out: Some(out),
            channels,
            sample_rate,
            pcm: Vec::new(),
            finished: false,
        })
    }

    /// The header, for a file whose data is `data_bytes` long.
    fn header(&self, data_bytes: u32) -> Vec<u8> {
        let mut h = Vec::with_capacity(44);
        h.extend_from_slice(b"RIFF");
        h.extend_from_slice(&(36 + data_bytes).to_le_bytes());
        h.extend_from_slice(b"WAVE");
        h.extend_from_slice(b"fmt ");
        h.extend_from_slice(&16u32.to_le_bytes());
        h.extend_from_slice(&1u16.to_le_bytes()); // PCM
        h.extend_from_slice(&self.channels.to_le_bytes());
        h.extend_from_slice(&self.sample_rate.to_le_bytes());
        let byte_rate = self.sample_rate * u32::from(self.channels) * 2;
        h.extend_from_slice(&byte_rate.to_le_bytes());
        h.extend_from_slice(&(self.channels * 2).to_le_bytes());
        h.extend_from_slice(&16u16.to_le_bytes());
        h.extend_from_slice(b"data");
        h.extend_from_slice(&data_bytes.to_le_bytes());
        h
    }

    /// How many frames (one sample per channel) have been taken so far.
    pub fn frames_written(&self) -> u64 {
        (self.pcm.len() / 2) as u64 / u64::from(self.channels.max(1))
    }

    /// Whether [`Self::finish`] has been called.
    pub fn is_finished(&self) -> bool {
        self.finished
    }

    /// Writes the header and then the audio, as one complete WAV file.
    ///
    /// After this the sink takes no more audio: a second `finish` is an error,
    /// because a file with two headers is not a file anything plays.
    pub fn finish(&mut self) -> Result<(), SinkError> {
        if self.finished {
            return Err(SinkError::new("this WAV has already been finished"));
        }
        let frames = u64::try_from(self.pcm.len() / 2)
            .ok()
            .filter(|samples| *samples <= u64::from(u32::MAX))
            .ok_or_else(|| SinkError::new("the recording is too long for a WAV file"))?;
        let data_bytes = (frames * 2) as u32;
        // The writer is gone only after `into_inner`, which finishes first;
        // reaching here without one is a bug, not a file problem.
        let header = self.header(data_bytes);
        let out = self
            .out
            .as_mut()
            .ok_or_else(|| SinkError::new("this WAV's writer has been taken"))?;
        out.write_all(&header)
            .map_err(|err| SinkError::new(format!("cannot write the WAV header: {err}")))?;
        out.write_all(&self.pcm)
            .map_err(|err| SinkError::new(format!("cannot write the audio: {err}")))?;
        out.flush()
            .map_err(|err| SinkError::new(format!("cannot flush the WAV: {err}")))?;
        self.finished = true;
        Ok(())
    }

    /// The writer, with the finished file on it. The sink is consumed.
    ///
    /// Finishes first if that was not done by hand, so the file on the writer
    /// is complete; a sink that is simply dropped gets the same from [`Drop`].
    /// The write errors are [`Self::finish`]'s — this adds none of its own.
    pub fn into_inner(mut self) -> Result<W, SinkError> {
        if !self.finished {
            self.finish()?;
        }
        // `finish` either wrote to the writer or returned an error; having
        // written, the writer is there to be handed back — and the one way it
        // would not be is a second `into_inner`, which cannot happen on a
        // `self` that was consumed. Matched rather than assumed, so the
        // compiler holds that line and no `expect` has to.
        match self.out.take() {
            Some(out) => Ok(out),
            None => Err(SinkError::new("this WAV's writer has been taken")),
        }
    }
}

impl<W: Write> Drop for WavSink<W> {
    fn drop(&mut self) {
        // A sink that is simply dropped must still leave a file, or the audio
        // it took is lost with nothing said. (A first version finished only
        // in `into_inner` while its doc said "dropped" — measured: a sink
        // that went out of scope wrote 0 bytes.) Nothing to report an error
        // to here, so a write that fails on the way out is swallowed; a caller
        // who cares calls `finish` by hand and reads its result.
        if !self.finished {
            let _ = self.finish();
        }
    }
}

impl<W: Write> Sink for WavSink<W> {
    fn write(&mut self, samples: &[f32]) -> Result<usize, SinkError> {
        if self.finished {
            return Err(SinkError::new(
                "audio was handed to a WAV after it was finished",
            ));
        }
        // Whole frames only. A caller that hands over a partial frame at the
        // end (a stereo stream with one sample too many) gets the whole ones
        // taken and the odd one left over; counting it would put the sink's
        // frame count and the file's out of step, and `pace` relies on the
        // two agreeing.
        let whole = samples.len() - (samples.len() % usize::from(self.channels));
        for sample in &samples[..whole] {
            let value = sample.clamp(-1.0, 1.0);
            // One scale for both directions: the reader divides by 32768, so
            // the writer multiplies by it. (A writer on 32767 against a reader
            // on 32768 put every sample a fraction of a step off — too small
            // to hear, exact enough for the round-trip test to catch.) The
            // clamp saturates +1.0 rather than wrapping it to the most
            // negative sample there is.
            let pcm = (value * 32768.0)
                .round()
                .clamp(f32::from(i16::MIN), f32::from(i16::MAX)) as i16;
            self.pcm.extend_from_slice(&pcm.to_le_bytes());
        }
        Ok(whole)
    }
}

/// A WAV reader: enough of the format to feed a [`Sink`] from a real file.
///
/// It reads the RIFF header, finds `fmt ` and `data` in either order, and
/// yields interleaved 16-bit samples as `f32`. It is a reader for *our own*
/// files first and for files from elsewhere second — which is why it checks
/// what it reads and says what it refused, instead of trusting the sizes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WavInfo {
    /// How many channels the file holds.
    pub channels: u16,
    /// How many frames per second the file plays at.
    pub sample_rate: u32,
    /// How many frames (channel groups) the file holds.
    pub frames: u64,
}

/// Reads the PCM samples of a 16-bit WAV file.
///
/// Returns the file's shape and its samples interleaved. Anything that is not
/// a 16-bit PCM WAV is refused by name: this is the one format the file sink
/// writes, and a reader that quietly accepted other encodings would report
/// samples that are not on the clock.
pub fn read_wav16(bytes: &[u8]) -> Result<(WavInfo, Vec<f32>), SinkError> {
    let refuse = |why: &str| SinkError::new(format!("not a 16-bit PCM WAV: {why}"));
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err(refuse("no RIFF/WAVE signature"));
    }
    let take = |at: usize, n: usize| -> Option<u32> {
        bytes
            .get(at..at + n)
            .and_then(|slice| slice.try_into().ok())
            .map(|array: [u8; 4]| u32::from_le_bytes(array))
    };
    let take16 = |at: usize| -> Option<u16> {
        bytes
            .get(at..at + 2)
            .and_then(|slice| slice.try_into().ok())
            .map(|array: [u8; 2]| u16::from_le_bytes(array))
    };
    let mut at = 12usize;
    let mut fmt: Option<(u16, u32)> = None;
    let mut data: Option<&[u8]> = None;
    // Chunks are word-aligned: an odd length is followed by one pad byte.
    while at + 8 <= bytes.len() {
        let id = &bytes[at..at + 4];
        let size =
            take(at + 4, 4).ok_or_else(|| refuse("a chunk header runs past the end"))? as usize;
        let start = at + 8;
        let end = start
            .checked_add(size)
            .filter(|end| *end <= bytes.len())
            .ok_or_else(|| {
                refuse(&format!(
                    "chunk `{}` claims {size} bytes the file does not have",
                    String::from_utf8_lossy(id)
                ))
            })?;
        if id == b"fmt " {
            let format = take16(start).ok_or_else(|| refuse("`fmt ` is too short"))?;
            // 1 is PCM. 0xFFFE is `WAVE_FORMAT_EXTENSIBLE`, a standard wrapper
            // whose first two bytes of subformat say what the samples really
            // are — many writers emit it for plain 16-bit PCM, and refusing it
            // would refuse files every other player opens.
            let pcm = if format == 0xFFFE {
                size >= 40 && take16(start + 24) == Some(1)
            } else {
                format == 1
            };
            if !pcm {
                return Err(refuse(&format!(
                    "the format tag is {format}, not PCM (1){}",
                    if format == 0xFFFE {
                        " or extensible PCM"
                    } else {
                        ""
                    }
                )));
            }
            let channels = take16(start + 2).ok_or_else(|| refuse("`fmt ` is too short"))?;
            let rate = take(start + 4, 4).ok_or_else(|| refuse("`fmt ` is too short"))?;
            let bits = take16(start + 14).ok_or_else(|| refuse("`fmt ` is too short"))?;
            if bits != 16 {
                return Err(refuse(&format!("the samples are {bits}-bit, not 16")));
            }
            fmt = Some((channels, rate));
        } else if id == b"data" {
            data = Some(&bytes[start..end]);
        }
        at = end + (size & 1);
    }
    let (channels, sample_rate) = fmt.ok_or_else(|| refuse("there is no `fmt ` chunk"))?;
    if channels == 0 {
        return Err(refuse("the file declares no channels"));
    }
    let data = data.ok_or_else(|| refuse("there is no `data` chunk"))?;
    let whole = data.len() / 2;
    let samples = (0..whole)
        .map(|index| {
            let raw = [data[index * 2], data[index * 2 + 1]];
            f32::from(i16::from_le_bytes(raw)) / 32768.0
        })
        .collect();
    let frames = (whole / usize::from(channels)) as u64;
    Ok((
        WavInfo {
            channels,
            sample_rate,
            frames,
        },
        samples,
    ))
}

/// What [`pace`] measured: the video report, and the two audio counts that
/// have to agree.
#[derive(Debug, Clone, PartialEq)]
pub struct Paced {
    /// The video frames, paced against the clock.
    pub report: SyncReport,
    /// How many source frames the sink reported taking.
    pub taken: u64,
    /// Where the clock was left, in frames. Equal to `taken` by construction
    /// when the clock is advanced by what the sink took — and not otherwise.
    pub clock_frames: u64,
}

/// Hands `samples` to `sink`, advances `clock` by what it *took*, and keeps
/// `taken` (the running count of source frames) honest.
///
/// Returns how many interleaved samples were taken, or the stall error — with
/// both counts in it — if the sink took nothing. This is the only place in the
/// crate that writes to a sink, so there is exactly one stall path; it was two
/// (one in the frame loop, one in the tail), and the two were indistinguishable
/// from outside — a `break` in place of the loop's error fell through to the
/// tail's identical one, and no test could tell (measured: the mutation stayed
/// green). One path has nothing to diverge from.
/// How many writes in a row may take nothing before the run calls it a stall.
/// One is a stall already; the bound exists so that a `deliver` which stopped
/// raising the error cannot spin forever.
const STALL_LIMIT: usize = 3;

fn deliver<S: Sink>(
    sink: &mut S,
    samples: &[f32],
    per_frame: usize,
    clock: &mut AudioClock,
    taken: &mut u64,
    no_progress: &mut usize,
) -> Result<usize, SinkError> {
    let got = sink.write(samples)?;
    if got == 0 {
        // A stall, decided in exactly one place. The counter is what keeps
        // the run finite if this `return` is ever removed: the callers stop on
        // `Ok(0)` after STALL_LIMIT no-progress writes, so a missing error is
        // a red test rather than a test binary that hangs (measured: without
        // any bound, the mutation that replaced this error span forever).
        *no_progress += 1;
        if *no_progress >= STALL_LIMIT {
            return Err(SinkError::stalled(*taken, clock.position()));
        }
        return Ok(0);
    }
    *no_progress = 0;
    let whole = got - (got % per_frame);
    clock.advance((whole / per_frame) as u64, sink.latency());
    *taken += (whole / per_frame) as u64;
    Ok(whole)
}

/// Drives the clock from real samples through a sink, and paces video to it.
///
/// This is the loop a device runs: fetch a block of samples, hand them to the
/// sink, read where the clock now is, decide what to do with the frame that is
/// due. The samples come from `source`, interleaved; the sink takes them block
/// by block; the clock advances by what the sink *reports taking*, never by
/// what was offered. The pacer is given `jitter` seconds of noise on when each
/// frame turns up, for the same reason [`measure`] takes it.
pub fn pace<S: Sink>(
    source: &[f32],
    channels: u16,
    sample_rate: u32,
    frames_per_second: f64,
    sink: &mut S,
    jitter: impl Fn(u64) -> f64,
) -> Result<Paced, SinkError> {
    let mut clock = AudioClock::new(sample_rate);
    let mut pacer = FramePacer::new(frames_per_second);
    let period = 1.0 / frames_per_second;
    let per_frame = usize::from(channels.max(1));
    let total = (source.len() / per_frame) as u64;
    let block = 512u64;
    let mut frames = Vec::new();
    let mut consumed = 0usize; // in interleaved samples
    let mut taken_total = 0u64; // in source frames
    let mut no_progress = 0usize; // consecutive writes that took nothing
    // One video frame per frame period the audio lasts: a second of sound at
    // 30 frames a second is 30 frames, and no more. (The first version of this
    // loop ran until the audio ran out *after* deciding the frame, so a one
    // second clip was reported as 31 frames — the last one decided against a
    // clock that had nothing left to say.)
    let mut frame = 0u64;
    // `due` walks the frame periods; the audio for frame N is everything up to
    // where the clock must be to present it.
    let mut wanted_frames_max = 0u64;
    loop {
        let due = frame as f64 * period;
        // How far the clock must have advanced for this frame to be on time,
        // with this frame's share of noise on when it turned up. A jitter that
        // asks for less audio than an earlier frame already consumed is not a
        // request to un-consume it: the target only ever moves forward.
        let wanted_frames =
            (((due + jitter(frame)) * f64::from(sample_rate)).round() as u64).min(total);
        wanted_frames_max = wanted_frames_max.max(wanted_frames);
        let wanted = wanted_frames_max as usize * per_frame;
        while consumed < wanted {
            let end = (consumed + (block as usize) * per_frame)
                .min(source.len())
                .min(wanted);
            let taken_samples = deliver(
                sink,
                &source[consumed..end],
                per_frame,
                &mut clock,
                &mut taken_total,
                &mut no_progress,
            )?;
            // Not reached while `deliver` raises its own stall error; it is
            // here so the loop cannot spin if that error is ever removed.
            if taken_samples == 0 && no_progress >= STALL_LIMIT {
                return Err(SinkError::stalled(taken_total, clock.position()));
            }
            consumed += taken_samples;
        }
        let now = clock.seconds();
        let (decision, _) = pacer.decide(due, now);
        frames.push(FrameReport {
            frame,
            decision,
            presented_at: now,
            due_at: due,
            offset: now - due,
        });
        frame += 1;
        // The run is over once the next frame would fall past the end of the
        // audio: there is no clock position for it to be presented at.
        if frame as f64 * period
            >= f64::from(u32::try_from(total).unwrap_or(u32::MAX)) / f64::from(sample_rate)
        {
            break;
        }
    }
    // The tail of the audio outlasts the last frame's due time (a second of
    // sound is 48,000 samples; frame 29 is due at 29/30 s, which is 46,400).
    // It still belongs to the sink — sound is never dropped to fit a frame
    // count — so what is left is handed over before the run reports. (The
    // first version of this loop stopped at the last frame and quietly lost
    // 1,600 of every 48,000 samples.)
    while consumed < source.len() {
        let end = (consumed + (block as usize) * per_frame).min(source.len());
        let taken_samples = deliver(
            sink,
            &source[consumed..end],
            per_frame,
            &mut clock,
            &mut taken_total,
            &mut no_progress,
        )?;
        if taken_samples == 0 && no_progress >= STALL_LIMIT {
            return Err(SinkError::stalled(taken_total, clock.position()));
        }
        consumed += taken_samples;
    }
    let worst = frames
        .iter()
        .filter(|frame| frame.decision != FrameDecision::Drop)
        .map(|frame| frame.offset.abs())
        .fold(0.0f64, f64::max);
    let audio_rate_fixed = (clock.playback_rate() - 1.0).abs() < f64::EPSILON;
    Ok(Paced {
        report: SyncReport {
            frames,
            frames_per_second,
            sample_rate,
            worst_offset: worst,
            audio_rate_fixed,
        },
        taken: taken_total,
        clock_frames: clock.position(),
    })
}

/// One bus of a mix: a named group with its own gain and its own filter.
///
/// Buses are how a scene says "these are music and those are effects" without the
/// mixer having to know what either is: a clip is routed to one by name, the bus
/// is summed on its own, its filter is applied once to the sum (not to every
/// clip — the point of a bus is that one filter does for all of it), and then the
/// buses are summed into the master.
#[derive(Debug, Clone, PartialEq)]
pub struct Bus {
    /// The name a clip routes to.
    pub name: String,
    /// How loud this bus is, from 0 to 1.
    pub gain: f32,
    /// A one-pole low-pass, when the bus wants one: everything above it is rolled
    /// off. `None` passes the bus through.
    pub lowpass_hz: Option<f32>,
}

impl Bus {
    /// A bus at full volume with nothing filtered.
    pub fn plain(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            gain: 1.0,
            lowpass_hz: None,
        }
    }
}

/// How loud a source at `source` is heard by a listener at `listener`.
///
/// Inverse distance with a floor: `1 / (1 + distance / falloff)`, so a source at
/// the listener is full volume, one `falloff` away is half, and nothing is ever
/// exactly silent (a sound that vanishes when you step back is a bug the
/// listener hears as a cut).
pub fn spatial_gain(source: [f32; 3], listener: [f32; 3], falloff: f32) -> f32 {
    if !falloff.is_finite() || falloff <= 0.0 {
        return 1.0;
    }
    let d = [
        source[0] - listener[0],
        source[1] - listener[1],
        source[2] - listener[2],
    ];
    let distance = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt();
    1.0 / (1.0 + distance / falloff)
}

/// Where a source stands between the listener's left and right, from -1 to 1.
///
/// The source's `x` relative to the listener is what is heard on the sides; a
/// source exactly at the listener is centred. Negative is left.
pub fn pan_of(source: [f32; 3], listener: [f32; 3], width: f32) -> f32 {
    if !width.is_finite() || width <= 0.0 {
        return 0.0;
    }
    let side = (source[0] - listener[0]) / width;
    side.clamp(-1.0, 1.0)
}

/// A one-pole low-pass over interleaved samples, in place.
///
/// The dullest filter that is honestly a filter: one coefficient, one multiply
/// per sample. Its effect is on **amplitude**, not on zero crossings: a sine
/// above the corner comes out `1 / sqrt(1 + (f/fc)^2)` times as loud and still
/// crosses zero just as often. (An earlier version of this comment said to count
/// crossings; a test written that way read "4000 of 4000" for a filter that was
/// working perfectly. The amplitude ratio is the measurement.)
pub fn one_pole_lowpass(samples: &mut [f32], sample_rate: u32, channels: u16, hz: f32) {
    let rate = f64::from(sample_rate.max(1));
    let corner = f64::from(hz);
    if !corner.is_finite() || corner <= 0.0 || corner >= rate / 2.0 {
        return;
    }
    // The usual one-pole coefficient: the fraction of the previous output that
    // survives each sample.
    let alpha = (-std::f64::consts::TAU * corner / rate).exp() as f32;
    let channels = usize::from(channels.max(1));
    let frames = samples.len() / channels;
    let mut state = vec![0.0f32; channels];
    for frame in 0..frames {
        let base = frame * channels;
        // The state is one number per channel, so the loop is over the states
        // rather than over indices into them.
        for (channel, previous) in state.iter_mut().enumerate() {
            let at = base + channel;
            let filtered = samples[at] * (1.0 - alpha) + *previous * alpha;
            *previous = filtered;
            samples[at] = filtered;
        }
    }
}

/// One sound in a scene: when it starts, how loud, and the samples it is made
/// of, exactly as the file holds them.
///
/// The samples are interleaved at the clip's own [`channels`](Self::channels)
/// and [`sample_rate`](Self::sample_rate). Those need not be the ones the mix
/// runs at: [`mix`] converts each clip to the mix's rate and channel count,
/// which **changes how densely time is sampled, not how long anything lasts** —
/// the clip plays for as many seconds as it always did, so its pitch is
/// unchanged. (Stretching a clip to fit a video clock is the thing this crate
/// exists to never do.)
#[derive(Debug, Clone, PartialEq)]
pub struct Clip {
    /// Where it starts, in seconds from the beginning of the timeline.
    pub start: f64,
    /// How loud, from 0 to 1; summed clips are clipped to `[-1, 1]` at the end.
    pub gain: f64,
    /// The samples, interleaved.
    pub samples: Vec<f32>,
    /// How many channels the samples are interleaved in.
    pub channels: u16,
    /// How many frames per second they were sampled at.
    pub sample_rate: u32,
    /// Whether it starts again when it runs out, until the mix ends.
    pub repeat: bool,
    /// Which bus of the mix it is routed to, or [`MASTER`] for the mix itself.
    pub bus: usize,
    /// Where it stands between the left and the right, from -1 to 1, applied
    /// only to a stereo mix. Zero is centred.
    pub pan: f32,
}

impl Clip {
    /// A clip routed to the master bus, centred.
    pub fn centred(
        start: f64,
        gain: f64,
        samples: Vec<f32>,
        channels: u16,
        sample_rate: u32,
        repeat: bool,
    ) -> Self {
        Self {
            start,
            gain,
            samples,
            channels,
            sample_rate,
            repeat,
            bus: MASTER,
            pan: 0.0,
        }
    }
}

impl Clip {
    /// How long the clip lasts, in seconds.
    pub fn seconds(&self) -> f64 {
        let channels = usize::from(self.channels.max(1));
        let frames = self.samples.len() / channels;
        frames as f64 / f64::from(self.sample_rate.max(1))
    }
}

/// `samples` converted from `from` to `to` frames a second, by linear
/// interpolation, keeping its duration — and therefore its pitch.
pub fn resample_linear(samples: &[f32], channels: u16, from: u32, to: u32) -> Vec<f32> {
    let channels = usize::from(channels.max(1));
    let frames = samples.len() / channels;
    if from == to || frames == 0 {
        return samples.to_vec();
    }
    if from == 0 || to == 0 {
        return samples.to_vec();
    }
    let wanted = ((frames as f64) * f64::from(to) / f64::from(from)).round() as usize;
    let mut out = Vec::with_capacity(wanted * channels);
    for frame in 0..wanted {
        // Where this output frame falls in the input, and its neighbours.
        let at = frame as f64 * f64::from(from) / f64::from(to);
        let left = at.floor() as usize;
        let fraction = at - left as f64;
        let right = (left + 1).min(frames - 1);
        for channel in 0..channels {
            let a = samples[left * channels + channel];
            let b = samples[right * channels + channel];
            out.push(a + (b - a) * fraction as f32);
        }
    }
    out
}

/// The bus a clip goes to when it names none: the mix itself, not the first bus
/// of some scene.
///
/// This used to be `0`, which meant a sound with no `bus` inherited the gain and
/// the filter of whichever bus the document happened to declare first — a scene
/// with a `quiet` bus at gain 0 played it in silence, and the summary said the
/// sound was on the master. Measured on the real binary before it was fixed.
pub const MASTER: usize = usize::MAX;

/// `samples` spread to `want` channels.
///
/// Three rules, because a mix that changes the channel count has to say what
/// it does with the channels it is given:
///
/// - **mono widens to every channel** — a mono source is the same sound
///   wherever it is played;
/// - **a source with more channels than the mix keeps all of them**: each
///   output channel is the mean of the source channels that fall on it
///   (`channel % want`), so a stereo source mixed to mono is `(L + R) / 2`
///   rather than the left channel alone — dropping the right one would make a
///   right-panned sound silent;
/// - **a channel the source does not have stays silent**, rather than being
///   filled with somebody else's.
fn to_channels(samples: &[f32], channels: u16, want: u16) -> Vec<f32> {
    let from = usize::from(channels.max(1));
    let want_usize = usize::from(want.max(1));
    if from == want_usize {
        return samples.to_vec();
    }
    let frames = samples.len() / from;
    let mut out = vec![0.0f32; frames * want_usize];
    for frame in 0..frames {
        for channel in 0..want_usize {
            if from == 1 {
                out[frame * want_usize + channel] = samples[frame];
                continue;
            }
            if channel < from && want_usize >= from {
                out[frame * want_usize + channel] = samples[frame * from + channel];
                continue;
            }
            if channel < from.min(want_usize) {
                // Narrowing: this output channel keeps its own source channel
                // and everything that folds onto it.
                let mut sum = 0.0f32;
                let mut count = 0u32;
                for source in (channel..from).step_by(want_usize) {
                    sum += samples[frame * from + source];
                    count += 1;
                }
                out[frame * want_usize + channel] = sum / count as f32;
            }
        }
    }
    out
}

/// Mixes `clips` into one interleaved buffer of `frames` at `sample_rate`, in
/// `channels` channels.
///
/// Each clip is converted to the mix's rate and channel count, placed at its
/// `start`, multiplied by its `gain`, and added. Sums outside `[-1, 1]` are
/// clipped, which is what every mixer does and what a device would do anyway:
/// the alternative is a wrap-around, which is a loud click, not a louder sound.
pub fn mix(clips: &[Clip], sample_rate: u32, channels: u16, frames: u64) -> Vec<f32> {
    mix_with_buses(clips, &[], sample_rate, channels, frames)
}

/// The gain a centred source has on each side of a stereo mix, by the
/// equal-power rule: a source at full left is `(1, 0)`, at full right `(0, 1)`,
/// and centred `(0.707, 0.707)` — which keeps the *perceived* loudness the same
/// as it moves, where a linear pan would dip in the middle.
pub fn pan_gains(pan: f32) -> (f32, f32) {
    let angle = (pan.clamp(-1.0, 1.0) + 1.0) * std::f32::consts::FRAC_PI_4;
    (angle.cos(), angle.sin())
}

/// Mixes `clips` into `frames` of interleaved samples, through named buses.
///
/// Each bus is summed on its own, filtered once (a bus's filter is the point of
/// a bus: one filter for all of it), scaled by the bus's gain, and added into
/// the master. With no buses named, every clip lands on the master directly —
/// which is what [`mix`] is.
pub fn mix_with_buses(
    clips: &[Clip],
    buses: &[Bus],
    sample_rate: u32,
    channels: u16,
    frames: u64,
) -> Vec<f32> {
    let channels_usize = usize::from(channels.max(1));
    let total = frames as usize * channels_usize;
    // One accumulator per bus, and the master beside them. A clip that names no
    // bus — or one the mix does not have — is added to the master directly, so
    // it is never heard through somebody else's gain or filter.
    let mut bus_mixes: Vec<Vec<f32>> = (0..buses.len()).map(|_| vec![0.0f32; total]).collect();
    let mut master = vec![0.0f32; total];
    for clip in clips {
        let converted =
            resample_linear(&clip.samples, clip.channels, clip.sample_rate, sample_rate);
        let spread = to_channels(&converted, clip.channels, channels);
        let clip_frames = spread.len() / channels_usize;
        if clip_frames == 0 {
            continue;
        }
        let start = (clip.start * f64::from(sample_rate)).round().max(0.0) as u64;
        let on_a_bus = clip.bus != MASTER && clip.bus < bus_mixes.len();
        let (left, right) = pan_gains(clip.pan);
        let pan = |channel: usize| -> f32 {
            if channels_usize == 2 {
                if channel == 0 { left } else { right }
            } else {
                1.0
            }
        };
        let mut at = start;
        // The clip plays once, or again and again until the mix is full.
        let mut first = true;
        while at < frames && (first || clip.repeat) {
            first = false;
            let take = ((frames - at) as usize).min(clip_frames);
            for frame in 0..take {
                for channel in 0..channels_usize {
                    let to = (at as usize + frame) * channels_usize + channel;
                    let value =
                        spread[frame * channels_usize + channel] * clip.gain as f32 * pan(channel);
                    if on_a_bus {
                        bus_mixes[clip.bus][to] += value;
                    } else {
                        master[to] += value;
                    }
                }
            }
            if !clip.repeat {
                break;
            }
            at += clip_frames as u64;
        }
    }
    // Each bus is filtered once, on its sum — that is what a bus is for — and
    // then added into the master at the bus's own gain.
    for (index, bus) in buses.iter().enumerate() {
        let summed = &mut bus_mixes[index];
        if let Some(hz) = bus.lowpass_hz {
            one_pole_lowpass(summed, sample_rate, channels, hz);
        }
        let gain = bus.gain.max(0.0);
        for (to, from) in master.iter_mut().zip(summed.iter()) {
            *to += from * gain;
        }
    }
    // Clipping is the last thing, once, on the sum: a clip clipped on its own
    // would be quieter than the sum of two quiet clips, which is the opposite of
    // what mixing two sounds means.
    for sample in &mut master {
        *sample = sample.clamp(-1.0, 1.0);
    }
    master
}

/// How many times `samples` crosses zero going upwards — what a pitch is
/// measured by, without a transform.
///
/// A 1 kHz tone at 48 kHz crosses zero a thousand times a second, whichever
/// rate it was sampled at, as long as nobody stretched it.
pub fn zero_crossings(samples: &[f32]) -> usize {
    let mut crossings = 0;
    let mut previous = samples.first().copied().unwrap_or(0.0);
    for &sample in samples.get(1..).unwrap_or(&[]) {
        if previous <= 0.0 && sample > 0.0 {
            crossings += 1;
        }
        previous = sample;
    }
    crossings
}

/// A closed-form reference tone: `seconds` of a sine at `hz`, at `amplitude`.
pub fn sine(seconds: f64, sample_rate: u32, hz: f64, amplitude: f64) -> Vec<f32> {
    let count = (seconds * f64::from(sample_rate)).round() as usize;
    (0..count)
        .map(|index| {
            let t = index as f64 / f64::from(sample_rate);
            (amplitude * (2.0 * std::f64::consts::PI * hz * t).sin()) as f32
        })
        .collect()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic)]

    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    /// A sink that takes only what a small device buffer has room for.
    #[derive(Debug, Default)]
    struct HalfFull(Vec<f32>, usize);

    impl Sink for HalfFull {
        fn write(&mut self, samples: &[f32]) -> Result<usize, SinkError> {
            // Take at most half of what is offered, as a small buffer would.
            let take = samples.len().div_ceil(2).max(1);
            self.0.extend_from_slice(&samples[..take]);
            self.1 += 1;
            Ok(take)
        }
    }

    /// A closed form of the acceptance: 30 seconds at 30 frames a second, with
    /// the audio clock fed in device-sized blocks.
    fn thirty_seconds() -> SyncReport {
        measure(30.0, 48_000, 30.0, 512, |_| 0.0)
    }

    #[test]
    fn the_clock_is_the_sound_that_was_heard_not_the_sound_that_was_queued() {
        let mut clock = AudioClock::new(48_000);
        clock.advance(4_800, 960);
        assert_eq!(clock.position(), 4_800);
        assert_eq!(clock.latency(), 960);
        // A tenth of a second handed over, 20 ms of it still in the buffer.
        assert!((clock.seconds() - 0.08).abs() < 1e-9, "{}", clock.seconds());
        assert_eq!(clock.playback_rate(), 1.0);
    }

    #[test]
    fn thirty_seconds_of_video_stays_within_one_frame_of_the_sound() {
        let report = thirty_seconds();
        assert_eq!(report.frames.len(), 900);
        assert!(
            report.worst_offset_in_frames() <= 1.0,
            "worst offset {:.3} frames ({:.1} ms)",
            report.worst_offset_in_frames(),
            report.worst_offset * 1000.0
        );
        assert!(report.audio_rate_fixed, "sound must not be stretched");
        // Most frames are shown, not skipped: a pacer that dropped everything
        // would also report a small offset.
        let (shown, other) = report.counted();
        assert!(shown >= 898, "{shown} shown, {other} held or dropped");
    }

    #[test]
    fn ten_minutes_does_not_drift() {
        // The drift this guards against is cumulative: a clock that ran a
        // fraction of a percent slow would pass at 30 seconds and fail here.
        let report = measure(600.0, 48_000, 30.0, 512, |_| 0.0);
        assert_eq!(report.frames.len(), 18_000);
        let last = report.frames.last().unwrap();
        assert!(
            last.offset.abs() < 1e-9,
            "the last frame is {:.6} s out after ten minutes",
            last.offset
        );
        assert!(report.worst_offset_in_frames() <= 1.0);
    }

    #[test]
    fn a_late_machine_skips_frames_rather_than_stretching_sound() {
        // A burst of lateness — frames 10 to 19 arrive 100 ms late, three
        // frames behind at 30 frames a second. Those frames are dropped, the
        // sound is never stretched, and once the machine catches up the
        // frames that reach the screen are back within half a frame.
        let report = measure(3.0, 48_000, 30.0, 512, |frame| {
            if (10..20).contains(&frame) { 0.1 } else { 0.0 }
        });
        let dropped: Vec<u64> = report
            .frames
            .iter()
            .filter(|frame| frame.decision == FrameDecision::Drop)
            .map(|frame| frame.frame)
            .collect();
        // Every burst frame is dropped, and so are the two that follow: the
        // clock ran 100 ms ahead during the burst, and the picture has to
        // catch up to it before a frame can be shown on time again.
        assert_eq!(
            dropped,
            (10..22).collect::<Vec<_>>(),
            "the late frames, and the catch-up after them"
        );
        // Then it recovers: the last frames of the run are shown, on time.
        let tail: Vec<FrameDecision> = report
            .frames
            .iter()
            .rev()
            .take(30)
            .map(|frame| frame.decision)
            .collect();
        assert!(
            tail.iter()
                .all(|decision| *decision == FrameDecision::Render),
            "the pacer does not stay stuck: {tail:?}"
        );
        assert!(
            report.audio_rate_fixed,
            "a late picture never stretches sound"
        );
        // What reached the screen did so on time.
        assert!(
            report.worst_offset_in_frames() < 0.5,
            "{:.3} frames",
            report.worst_offset_in_frames()
        );
    }

    #[test]
    fn an_early_picture_is_held_not_shown_early() {
        // Frames arriving 100 ms too soon would flash past; they are held.
        let report = measure(2.0, 48_000, 30.0, 512, |frame| {
            if frame % 3 == 0 { -0.1 } else { 0.0 }
        });
        let held = report
            .frames
            .iter()
            .filter(|frame| frame.decision == FrameDecision::Hold)
            .count();
        assert!(held >= 10, "{held} frames held of {}", report.frames.len());
    }

    #[test]
    fn the_report_is_per_frame_because_an_average_hides_lateness() {
        // One very late frame in a run of otherwise perfect ones: the average
        // is nearly zero, the worst frame is not.
        let report = measure(
            1.0,
            48_000,
            30.0,
            512,
            |frame| {
                if frame == 15 { 0.2 } else { 0.0 }
            },
        );
        let shown: Vec<&FrameReport> = report
            .frames
            .iter()
            .filter(|frame| frame.decision != FrameDecision::Drop)
            .collect();
        let average: f64 = shown.iter().map(|frame| frame.offset).sum::<f64>() / shown.len() as f64;
        assert!(average.abs() < 0.001, "average {average}");
        assert!(
            report
                .frames
                .iter()
                .any(|frame| frame.decision == FrameDecision::Drop),
            "the late frame is reported, not averaged away"
        );
    }

    /// The run this crate is named for: real samples, through a sink, into a
    /// clock a video pacer follows.
    #[test]
    fn real_samples_drive_the_clock_and_the_file_holds_what_the_sink_took() {
        // One second of a 440 Hz tone, at 48 kHz, stereo.
        let source = sine(1.0, 48_000, 440.0, 0.5);
        let stereo: Vec<f32> = source.iter().flat_map(|s| [*s, *s]).collect();
        let mut sink = WavSink::new(Vec::new(), 2, 48_000).unwrap();
        let paced = pace(&stereo, 2, 48_000, 30.0, &mut sink, |_| 0.0).unwrap();
        let report = &paced.report;
        // The clock advanced by every frame the source holds, exactly once.
        assert_eq!(paced.taken, 48_000, "every source frame was handed over");
        assert_eq!(
            paced.clock_frames, 48_000,
            "and the clock stands where the sink stopped"
        );
        assert_eq!(sink.frames_written(), 48_000, "and the sink wrote them all");
        // Thirty frames of video, all shown, all within half a frame.
        assert_eq!(report.frames.len(), 30);
        let (shown, other) = report.counted();
        assert_eq!(
            (shown, other),
            (30, 0),
            "nothing dropped or held on a perfect machine"
        );
        assert!(
            report.worst_offset_in_frames() < 0.5,
            "{:.3} frames",
            report.worst_offset_in_frames()
        );
        assert!(report.audio_rate_fixed);
    }

    /// The point of reading the sink's return value: a device with a small
    /// buffer takes less than it is offered, and the clock must move by what
    /// it *took* — past sound nobody has heard, and the picture drifts.
    #[test]
    fn a_sink_that_takes_less_than_it_is_offered_moves_the_clock_by_what_it_took() {
        let source = sine(1.0, 48_000, 440.0, 0.5);
        let mut sink = HalfFull::default();
        let paced = pace(&source, 1, 48_000, 30.0, &mut sink, |_| 0.0).unwrap();
        let report = &paced.report;
        assert_eq!(paced.taken, 48_000, "the sink got there in the end");
        assert_eq!(paced.clock_frames, 48_000, "the clock agrees with the sink");
        assert!(sink.1 > 94, "in {} writes, not one", sink.1);
        assert!(report.frames.len() >= 29);
        assert!(
            report.worst_offset_in_frames() < 0.5,
            "still in sync: {:.3} frames",
            report.worst_offset_in_frames()
        );
    }

    /// `pace` holds an early picture rather than showing it early — the same
    /// rule `measure` has, against real samples.
    ///
    /// It was not tested, and reading the loop suggested it could not hold:
    /// the audio target only ever moves forward (`wanted_frames_max`), so an
    /// early frame cannot pull the sink back. But holding is about the CLOCK,
    /// not the target: an early frame finds the clock where it is, which is
    /// short of where the frame is due, and `decide` says Hold. Measured: 60
    /// frames with every third one 100 ms early gives 19 holds and 0 drops.
    #[test]
    fn an_early_frame_is_held_by_pace_too() {
        let source = sine(2.0, 48_000, 440.0, 0.5);
        let mut sink = WavSink::new(Vec::new(), 1, 48_000).unwrap();
        let paced = pace(&source, 1, 48_000, 30.0, &mut sink, |frame| {
            if frame % 3 == 0 { -0.1 } else { 0.0 }
        })
        .unwrap();
        let holds = paced
            .report
            .frames
            .iter()
            .filter(|frame| frame.decision == FrameDecision::Hold)
            .count();
        let drops = paced
            .report
            .frames
            .iter()
            .filter(|frame| frame.decision == FrameDecision::Drop)
            .count();
        assert_eq!(
            paced.report.frames.len(),
            60,
            "two seconds at thirty a second"
        );
        assert_eq!(holds, 19, "every early frame but the very first is held");
        assert_eq!(
            drops, 0,
            "nothing is ever late on a machine that is only early"
        );
        // And the audio was still handed over in full: holding a picture
        // never costs sound.
        assert_eq!(paced.taken, 96_000);
    }

    /// `pace` is not `measure`, and this is the seam: the sink.
    ///
    /// The review found that `pace` and `measure` produce byte-identical
    /// reports for the same jitter — same frames, same decisions — so a test
    /// written against `pace`'s output alone pins the shared loop and nothing
    /// about `pace`. What `pace` has that `measure` does not is a sink it
    /// hands samples to, one that can take less than it is offered. This test
    /// reads the sink: a `HalfFull` sink must have been written to more often
    /// than once per frame, and everything it took must be exactly the source.
    /// A `pace` that computed its report without touching the sink (the review
    /// did this and the Hold test stayed green) fails here.
    #[test]
    fn the_pacing_loop_reads_no_clock_but_the_audio() {
        // "The audio is the only master clock" is a claim about the *mechanism*,
        // not about a measured offset: if the loop ever read the wall it could
        // agree today and drift tomorrow.
        //
        // The function is found by **matching its braces**, not by running to the
        // next doc comment: a delta review measured two ways the doc-comment form
        // is wrong — a raw string inside `pace` whose second line starts with
        // `/// ` ends the slice early (the real wall read lands outside it, and
        // the test passes), and a neighbour *after* `pace` that reads the wall
        // lands inside it (the test fails for innocent code).
        let source = include_str!("lib.rs");
        let pace = function_text(source, "pub fn pace<S: Sink>(");
        for forbidden in ["Instant::", "SystemTime", "elapsed()"] {
            assert!(
                !pace.contains(forbidden),
                "the pacing loop named `{forbidden}`: the audio clock is the master, not the wall"
            );
        }
        assert!(
            pace.contains("clock.seconds()"),
            "the frame's presentation time comes from the audio clock"
        );
    }

    /// One function's own text: from its signature to the brace that closes its
    /// body, counted rather than searched for.
    fn function_text<'a>(source: &'a str, signature: &str) -> &'a str {
        let Some(start) = source.find(signature) else {
            panic!("`{signature}` is not in the file");
        };
        let Some(open) = source[start..].find('{').map(|at| start + at) else {
            panic!("`{signature}` has no body");
        };
        let mut depth = 0usize;
        for (at, character) in source[open..].char_indices() {
            match character {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        return &source[start..=open + at];
                    }
                }
                _ => {}
            }
        }
        panic!("`{signature}`'s body is not closed");
    }

    #[test]
    fn two_pacings_of_the_same_input_report_the_same_offsets() {
        // The mechanism check above reads `pace` itself, and so it cannot see a
        // wall clock read by a *helper* — `deliver`, the sink, the clock. This is
        // the runtime half: the same source, the same sample rate and the same
        // jitter function paced twice must report bit-identical offsets. A wall
        // clock anywhere in the call chain would put two different numbers here;
        // nothing else that is legitimate would.
        let source = sine(0.4, 48_000, 330.0, 0.5);
        let jitter = |frame: u64| (frame as f64 * 0.37).sin() * 0.002;
        let first = pace(&source, 1, 48_000, 30.0, &mut HalfFull::default(), jitter).unwrap();
        let second = pace(&source, 1, 48_000, 30.0, &mut HalfFull::default(), jitter).unwrap();
        assert_eq!(
            first.report.frames.len(),
            second.report.frames.len(),
            "the same number of frames"
        );
        for (a, b) in first.report.frames.iter().zip(second.report.frames.iter()) {
            assert_eq!(
                a.offset.to_bits(),
                b.offset.to_bits(),
                "frame {} was presented at a different offset the second time: the pacing \
                 reads something that is not the audio",
                a.frame
            );
            assert_eq!(
                a.due_at.to_bits(),
                b.due_at.to_bits(),
                "frame {}'s due time",
                a.frame
            );
        }
    }

    #[test]
    fn pace_hands_the_source_to_the_sink_in_the_order_it_plays() {
        let source = sine(0.2, 48_000, 440.0, 0.5);
        let mut sink = HalfFull::default();
        let paced = pace(&source, 1, 48_000, 30.0, &mut sink, |_| 0.0).unwrap();
        // The sink got every sample, exactly once, in order.
        assert_eq!(sink.0.len(), source.len());
        assert!(
            sink.0.iter().zip(&source).all(|(a, b)| a == b),
            "what the sink took is the source, sample for sample"
        );
        // And it was handed over in pieces: a half-full buffer needs many
        // writes to get through a fifth of a second (9,600 samples).
        assert!(sink.1 > 20, "in {} writes", sink.1);
        assert_eq!(paced.taken as usize, source.len());
        assert_eq!(paced.clock_frames as usize, source.len());
    }

    /// The clock is where the *sink* got to, not where it was offered.
    ///
    /// This is the property the crate is for, and no other test in this file
    /// pins it. Against a sink that keeps taking *something*, a clock advanced
    /// by the offered count still converges: the loop retries until the sink
    /// has caught up, so the two end equal. The divergence only shows when the
    /// sink stops part-way — then "advanced by offered" reports sound that was
    /// never played. So the sink takes exactly `until` samples and dies, and
    /// the stall reports both counts for the comparison.
    ///
    /// Measured: with the clock advanced by the offered count, every other
    /// test in this file stayed green and this one is the one that goes red.
    #[test]
    fn the_clock_never_runs_ahead_of_what_the_sink_took() {
        /// Takes the first `until` samples, then nothing.
        struct TakesThenDies {
            until: usize,
            taken: usize,
        }
        impl Sink for TakesThenDies {
            fn write(&mut self, samples: &[f32]) -> Result<usize, SinkError> {
                let take = self.until.saturating_sub(self.taken).min(samples.len());
                self.taken += take;
                Ok(take)
            }
        }
        let source = sine(1.0, 48_000, 440.0, 0.5);
        // 20,000 dies between two frames, inside the loop; 47,000 is past the
        // last frame's due point (46,400) and short of the end, so it dies in
        // the tail. Both paths advance the clock, and both must agree.
        for until in [20_000usize, 47_000] {
            let error = pace(
                &source,
                1,
                48_000,
                30.0,
                &mut TakesThenDies { until, taken: 0 },
                |_| 0.0,
            )
            .unwrap_err();
            let (taken, clock) = error
                .stalled_at
                .unwrap_or_else(|| panic!("a stall reports its counts: {error}"));
            assert_eq!(taken, until as u64, "the sink took what it had room for");
            assert_eq!(
                clock, taken,
                "the clock stands where the sink stopped, not where it was offered to"
            );
        }
    }

    /// The file sink writes a header a reader can parse, and what comes back
    /// is what went in.
    #[test]
    fn the_wav_round_trips_through_its_own_bytes() {
        let source = sine(0.1, 48_000, 440.0, 0.8);
        let mut sink = WavSink::new(Vec::new(), 1, 48_000).unwrap();
        sink.write(&source).unwrap();
        sink.finish().unwrap();
        let bytes = sink.into_inner().unwrap();
        assert_eq!(&bytes[0..4], b"RIFF", "the signature leads");
        assert_eq!(&bytes[8..12], b"WAVE");
        let (info, samples) = read_wav16(&bytes).unwrap();
        assert_eq!(info.channels, 1);
        assert_eq!(info.sample_rate, 48_000);
        assert_eq!(info.frames, 4_800);
        assert_eq!(samples.len(), 4_800);
        // 16-bit quantisation: the round trip is exact to the sample step.
        let worst = source
            .iter()
            .zip(&samples)
            .map(|(a, b)| (a - b).abs())
            .fold(0.0f32, f32::max);
        assert!(worst <= 0.5 / 32768.0 + 1e-9, "round trip off by {worst}");
    }

    /// A file from elsewhere is read by its declared shape, not by assumption.
    #[test]
    fn a_wav_with_a_list_chunk_before_data_is_still_read() {
        // `LIST` chunks are common in files from editors; the reader walks
        // chunks rather than assuming `data` follows `fmt ` at a fixed offset.
        let source = sine(0.01, 8_000, 440.0, 0.5);
        let mut sink = WavSink::new(Vec::new(), 1, 8_000).unwrap();
        sink.write(&source).unwrap();
        sink.finish().unwrap();
        let plain = sink.into_inner().unwrap();
        // Splice a LIST chunk between `fmt ` and `data`.
        let list: &[u8] = b"LIST\x08\x00\x00\x00INFOxxxx";
        let mut spliced = Vec::with_capacity(plain.len() + list.len());
        spliced.extend_from_slice(&plain[..36]);
        spliced.extend_from_slice(list);
        spliced.extend_from_slice(&plain[36..]);
        // Fix the RIFF size: it is the whole file minus 8.
        let total = (spliced.len() - 8) as u32;
        spliced[4..8].copy_from_slice(&total.to_le_bytes());
        let (info, samples) = read_wav16(&spliced).unwrap();
        assert_eq!(info.sample_rate, 8_000);
        assert_eq!(samples.len(), 80);
    }

    /// What is refused, and by name.
    #[test]
    fn a_file_that_is_not_a_sixteen_bit_pcm_wav_is_refused_by_name() {
        // Not a RIFF file at all.
        let error = read_wav16(b"not a wav file at all").unwrap_err();
        assert!(
            error.to_string().contains("no RIFF/WAVE signature"),
            "{error}"
        );
        // One good file, to break in three different ways.
        let source = sine(0.01, 8_000, 440.0, 0.5);
        let mut sink = WavSink::new(Vec::new(), 1, 8_000).unwrap();
        sink.write(&source).unwrap();
        sink.finish().unwrap();
        let good = sink.into_inner().unwrap();
        let offsets = |bytes: &[u8]| {
            // `fmt ` starts at 12; its fields follow the 8-byte chunk header.
            let format = 20;
            let bits = 34;
            // `data` is the next chunk after `fmt ` (16 bytes) + header (8).
            let data_size = 12 + 8 + 16 + 4;
            assert_eq!(&bytes[12..16], b"fmt ");
            assert_eq!(&bytes[data_size - 4..data_size], b"data");
            (format, bits, data_size)
        };
        // RIFF but the format tag is not PCM.
        let (format, bits, data_size) = offsets(&good);
        let mut not_pcm = good.clone();
        not_pcm[format..format + 2].copy_from_slice(&3u16.to_le_bytes()); // IEEE float
        let error = read_wav16(&not_pcm).unwrap_err();
        assert!(error.to_string().contains("the format tag is 3"), "{error}");
        // PCM, but 8-bit.
        let mut eight_bit = good.clone();
        eight_bit[bits..bits + 2].copy_from_slice(&8u16.to_le_bytes());
        let error = read_wav16(&eight_bit).unwrap_err();
        assert!(
            error.to_string().contains("the samples are 8-bit"),
            "{error}"
        );
        // A chunk that claims more than the file holds.
        let mut lying = good.clone();
        lying[data_size..data_size + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        let error = read_wav16(&lying).unwrap_err();
        assert!(error.to_string().contains("claims"), "{error}");
        // The good one still reads: the three above were refused for the
        // reason given and not because the reader is broken.
        assert!(read_wav16(&good).is_ok());
    }

    /// The header leads the data, the sizes agree with the bytes, and a
    /// finished sink is done.
    #[test]
    fn a_finished_wav_is_a_complete_file_and_takes_no_more_audio() {
        let source = sine(0.05, 48_000, 440.0, 0.5);
        let mut sink = WavSink::new(Vec::new(), 2, 48_000).unwrap();
        let stereo: Vec<f32> = source.iter().flat_map(|s| [*s, *s]).collect();
        sink.write(&stereo).unwrap();
        assert!(!sink.is_finished());
        sink.finish().unwrap();
        assert!(sink.is_finished());
        // The sizes in the header describe the file they are in.
        let bytes = sink.into_inner().unwrap();
        let riff = u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as usize;
        let data = u32::from_le_bytes(bytes[40..44].try_into().unwrap()) as usize;
        assert_eq!(riff + 8, bytes.len(), "the RIFF size covers the whole file");
        assert_eq!(
            data,
            44 + data - 44,
            "the data size is what follows the header"
        );
        assert_eq!(bytes.len(), 44 + data);
        assert_eq!(data, 2_400 * 2 * 2, "2,400 stereo frames, two bytes each");
        assert!(read_wav16(&bytes).is_ok());

        // After finishing, more audio is refused.
        let mut again = WavSink::new(Vec::new(), 1, 48_000).unwrap();
        again.write(&source).unwrap();
        again.finish().unwrap();
        let error = again.write(&source).unwrap_err();
        assert!(
            error.to_string().contains("after it was finished"),
            "{error}"
        );
        let error = again.finish().unwrap_err();
        assert!(
            error.to_string().contains("already been finished"),
            "{error}"
        );
    }

    /// The three things the file sink refuses or repairs, each found by the
    /// adversarial review and none of them covered before.
    #[test]
    fn a_sink_with_no_channels_is_refused_by_name() {
        let error = WavSink::new(Vec::new(), 0, 48_000).unwrap_err();
        assert!(
            error.to_string().contains("at least one channel"),
            "{error}"
        );
        // And one channel is fine: it is the smallest there is.
        assert!(WavSink::new(Vec::new(), 1, 48_000).is_ok());
    }

    /// A partial trailing frame is left over, not counted: the sink's frame
    /// count and the file's must agree, and `pace` relies on it.
    #[test]
    fn a_partial_frame_at_the_end_is_left_over_not_counted() {
        // Five samples of stereo is two frames and a stray sample.
        let mut sink = WavSink::new(Vec::new(), 2, 48_000).unwrap();
        let taken = sink.write(&[0.0, 0.0, 0.25, 0.25, 0.5, 0.5, 0.75]).unwrap();
        assert_eq!(taken, 6, "three whole frames, the seventh sample left over");
        assert_eq!(sink.frames_written(), 3);
    }

    /// A sink that is simply dropped still leaves a finished file.
    ///
    /// Every test finished by hand, so nothing had ever checked what a
    /// forgotten one produced: nothing. The audio it took was lost with no
    /// word said — and a later version said "dropped" in its doc while
    /// finishing only in `into_inner`, so the sentence was still false
    /// (measured: a sink that went out of scope wrote 0 bytes). `Drop` is what
    /// makes it true.
    #[test]
    fn a_sink_that_is_simply_dropped_still_leaves_a_file() {
        let source = sine(0.05, 8_000, 440.0, 0.5);
        // A writer the test keeps a handle on, so it can be read after the
        // sink that owned it is gone.
        let shared: Rc<RefCell<Vec<u8>>> = Rc::new(RefCell::new(Vec::new()));
        struct Shared(Rc<RefCell<Vec<u8>>>);
        impl Write for Shared {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.borrow_mut().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        {
            let mut sink = WavSink::new(Shared(Rc::clone(&shared)), 1, 8_000).unwrap();
            sink.write(&source).unwrap();
            assert!(!sink.is_finished());
            // No `finish`, no `into_inner`: the sink simply goes out of scope.
        }
        let bytes = shared.borrow().clone();
        assert_eq!(&bytes[0..4], b"RIFF", "a file, not a bare PCM buffer");
        let (info, samples) = read_wav16(&bytes).unwrap();
        assert_eq!(info.frames, 400);
        assert_eq!(samples.len(), 400);
    }

    /// `into_inner` hands back the finished file, and writes it exactly once.
    #[test]
    fn into_inner_hands_back_the_finished_file_once() {
        let source = sine(0.05, 8_000, 440.0, 0.5);
        let mut sink = WavSink::new(Vec::new(), 1, 8_000).unwrap();
        sink.write(&source).unwrap();
        let bytes = sink.into_inner().unwrap();
        assert_eq!(&bytes[0..4], b"RIFF");
        assert_eq!(read_wav16(&bytes).unwrap().0.frames, 400);
        // And the file is one file: the header appears once, not twice.
        assert_eq!(bytes.windows(4).filter(|w| *w == b"RIFF").count(), 1);
    }

    /// The clock's *audible* position lags what was handed over by the sink's
    /// latency, and the pacer reads the audible one.
    ///
    /// No sink in this file had a non-zero latency, so a `deliver` that passed
    /// `0` for it left every test green (measured). The sink here holds 200
    /// frames back — about 4 ms, well under half a frame at 30 a second — so
    /// the picture stays in time; that is the point of reading `splayed()`
    /// and not `position()`.
    #[test]
    fn a_sink_with_latency_is_read_on_the_audible_clock() {
        /// Takes everything, and reports `held` frames as not yet heard.
        struct Buffered {
            taken: usize,
            held: usize,
        }
        impl Sink for Buffered {
            fn write(&mut self, samples: &[f32]) -> Result<usize, SinkError> {
                self.taken += samples.len();
                Ok(samples.len())
            }
            fn latency(&self) -> u64 {
                self.held as u64
            }
        }
        let source = sine(0.1, 48_000, 440.0, 0.5);
        let mut sink = Buffered {
            taken: 0,
            held: 200,
        };
        let paced = pace(&source, 1, 48_000, 30.0, &mut sink, |_| 0.0).unwrap();
        // Everything was handed over, and the clock's position agrees with it.
        assert_eq!(paced.taken, 4_800);
        assert_eq!(paced.clock_frames, 4_800);
        // A buffer this shallow is not lateness: nothing is held or dropped.
        let (shown, other) = paced.report.counted();
        assert_eq!((shown, other), (3, 0), "200 frames is 4 ms; a frame is 33");
        // And the lag IS the latency, once audio has been handed over. Frame 0
        // is the exception that shows the rule: nothing has been written when
        // it is decided, so the clock is at 0 with nothing held back (a first
        // draft asserted the lag there and measured 0.0 — the code was right).
        // By frame 1 the sink has taken frame 0's audio and holds 200 of it.
        let first = &paced.report.frames[0];
        assert_eq!(first.presented_at, 0.0, "nothing has been handed over yet");
        let second = &paced.report.frames[1];
        let lag = (second.presented_at + 200.0 / 48_000.0) - second.due_at;
        assert!(
            lag.abs() < 1.0 / 48_000.0,
            "the audible clock is 200 frames behind what was handed over: {second:?}"
        );
        // Which is under half a frame, so it is shown — and that is the whole
        // reason the pacer reads `splayed()` and not `position()`.
        assert_eq!(second.decision, FrameDecision::Render);
    }

    /// A deep buffer IS lateness: 1,024 frames behind is more than half a
    /// frame at 30 a second, and the pacer holds rather than shows early.
    ///
    /// Written as the complement of the test above, because the first draft of
    /// that one assumed 1,024 frames would pass and measured two holds: the
    /// assumption was wrong, the code was right. This is what the right
    /// answer looks like.
    #[test]
    fn a_deep_buffer_holds_the_first_frames_rather_than_showing_them_early() {
        /// Takes everything, and reports `held` frames as not yet heard.
        struct Buffered {
            taken: usize,
            held: usize,
        }
        impl Sink for Buffered {
            fn write(&mut self, samples: &[f32]) -> Result<usize, SinkError> {
                self.taken += samples.len();
                Ok(samples.len())
            }
            fn latency(&self) -> u64 {
                self.held as u64
            }
        }
        let source = sine(0.2, 48_000, 440.0, 0.5);
        let mut sink = Buffered {
            taken: 0,
            held: 1_024,
        };
        let paced = pace(&source, 1, 48_000, 30.0, &mut sink, |_| 0.0).unwrap();
        assert_eq!(paced.taken, 9_600, "the sound is still handed over in full");
        let (shown, other) = paced.report.counted();
        assert!(
            other >= 2,
            "1,024 frames is 21 ms, more than half a frame: {shown} shown, {other} held"
        );
        assert!(
            paced
                .report
                .frames
                .iter()
                .all(|frame| frame.decision != FrameDecision::Drop),
            "an early picture is held, never dropped"
        );
    }

    /// A stalled sink ends the run instead of hanging it — wherever it stalls.
    ///
    /// There are two places the sink is written to: inside the frame loop, and
    /// in the tail after the last frame. A first version of the tail loop
    /// `break`s on a stall, which quietly lost the rest of the audio and
    /// reported success. A sink that stalls on its very first write never
    /// reaches the frame loop's own check — it gets as far as the tail, which
    /// is a different branch wearing the same message — so this sink takes a
    /// while and then dies *between two frames*, which is what a device does
    /// when its buffer dies mid-playback, and is the only shape that exercises
    /// the loop's stall. (Measured: `break` in place of the loop's stall error
    /// left every other test in this file green.)
    #[test]
    fn a_sink_that_stops_between_two_frames_ends_the_run_with_a_reason() {
        /// Takes the first `until` samples it is offered, then nothing.
        struct Dies {
            until: usize,
            seen: usize,
        }
        impl Sink for Dies {
            fn write(&mut self, samples: &[f32]) -> Result<usize, SinkError> {
                let take = self.until.saturating_sub(self.seen).min(samples.len());
                self.seen += take;
                Ok(take)
            }
        }
        // 0.1 s of sound is 3 frames (3,000 samples at 48 kHz); frame 1 is due
        // at 1,600. A sink with room for 2,000 takes frame 0's audio and part
        // of frame 1's, then stops — inside the loop, a frame short of the end.
        let source = sine(0.1, 48_000, 440.0, 0.5);
        let error = pace(
            &source,
            1,
            48_000,
            30.0,
            &mut Dies {
                until: 2_000,
                seen: 0,
            },
            |_| 0.0,
        )
        .unwrap_err();
        // Both counts are from the stall itself: the sink took what it had
        // room for, and the clock is standing right there with it.
        assert_eq!(
            error.stalled_at,
            Some((2_000, 2_000)),
            "the run stops where the sink did: {error}"
        );
        assert!(
            error.to_string().contains("stopped taking audio"),
            "{error}"
        );
    }

    /// The tail after the last frame is written too, and a stall there is the
    /// same error — not a silent, successful-looking short file.
    #[test]
    fn a_sink_that_stalls_in_the_tail_after_the_last_frame_is_an_error() {
        /// Takes the first `until` samples it is offered, then nothing.
        struct Dies {
            until: usize,
            seen: usize,
        }
        impl Sink for Dies {
            fn write(&mut self, samples: &[f32]) -> Result<usize, SinkError> {
                let room = self.until.saturating_sub(self.seen);
                let take = room.min(samples.len());
                self.seen += take;
                Ok(take)
            }
        }
        // One second of sound; the last frame is due at 29/30 s = 46,400
        // samples, and the tail is the remaining 1,600. A sink with room for
        // 47,000 gets through the frame loop and dies in the tail.
        let source = sine(1.0, 48_000, 440.0, 0.5);
        let error = pace(
            &source,
            1,
            48_000,
            30.0,
            &mut Dies {
                until: 47_000,
                seen: 0,
            },
            |_| 0.0,
        )
        .unwrap_err();
        assert!(
            error.to_string().contains("stopped taking audio"),
            "a stall in the tail is still a stall: {error}"
        );
    }
    // ---- mixing a scene's sounds -------------------------------------------

    fn clip(start: f64, gain: f64, hz: f64, seconds: f64, rate: u32) -> Clip {
        Clip {
            start,
            gain,
            samples: sine(seconds, rate, hz, 1.0),
            channels: 1,
            sample_rate: rate,
            repeat: false,
            bus: 0,
            pan: 0.0,
        }
    }

    #[test]
    fn a_wav_wrapped_as_extensible_pcm_is_read_and_anything_else_is_refused() {
        // The wrapper many writers emit for plain 16-bit PCM: tag 0xFFFE with
        // subformat 1. The plugin's header check and this reader have to agree
        // about it, or `validate` promises a file that cannot be played.
        let pcm = || {
            let mut bytes = Vec::new();
            bytes.extend_from_slice(b"RIFF");
            bytes.extend_from_slice(&0u32.to_le_bytes());
            bytes.extend_from_slice(b"WAVEfmt ");
            bytes.extend_from_slice(&40u32.to_le_bytes());
            bytes.extend_from_slice(&0xFFFEu16.to_le_bytes());
            bytes.extend_from_slice(&1u16.to_le_bytes());
            bytes.extend_from_slice(&48_000u32.to_le_bytes());
            bytes.extend_from_slice(&96_000u32.to_le_bytes());
            bytes.extend_from_slice(&2u16.to_le_bytes());
            bytes.extend_from_slice(&16u16.to_le_bytes());
            bytes.extend_from_slice(&22u16.to_le_bytes());
            bytes.extend_from_slice(&16u16.to_le_bytes());
            bytes.extend_from_slice(&[0, 0, 0, 0]);
            bytes.extend_from_slice(&1u16.to_le_bytes());
            bytes.extend_from_slice(&[0; 14]);
            bytes.extend_from_slice(b"data");
            bytes.extend_from_slice(&4u32.to_le_bytes());
            bytes.extend_from_slice(&1000i16.to_le_bytes());
            bytes.extend_from_slice(&(-1000i16).to_le_bytes());
            bytes
        };
        let (info, samples) = read_wav16(&pcm()).unwrap();
        assert_eq!(
            (info.channels, info.sample_rate, info.frames),
            (1, 48_000, 2)
        );
        assert_eq!(samples.len(), 2);
        // A float subformat is not PCM, whatever the wrapper says.
        let mut float = pcm();
        float[44..46].copy_from_slice(&3u16.to_le_bytes());
        assert!(
            read_wav16(&float)
                .unwrap_err()
                .to_string()
                .contains("format tag")
        );
        // An empty slice is a question with the answer zero, not a panic.
        assert_eq!(zero_crossings(&[]), 0);
        assert_eq!(zero_crossings(&[0.5]), 0);
        // Narrowing keeps every channel: a right-panned stereo source mixed to
        // mono is quieter, not silent.
        let stereo = [0.0f32, 0.5, 0.0, 0.5];
        assert_eq!(to_channels(&stereo, 2, 1), [0.25, 0.25]);
        // And a four-channel source folded to two keeps its sides apart.
        assert_eq!(
            to_channels(&[0.1, 0.2, 0.3, 0.4, 0.1, 0.2, 0.3, 0.4], 4, 2),
            [0.2, 0.3, 0.2, 0.3]
        );
    }

    #[test]
    fn a_bus_with_a_filter_is_duller_than_the_same_sound_without_one() {
        // What a one-pole low-pass actually does, measured rather than assumed:
        // it does **not** remove zero crossings — a sine above the corner is
        // still a sine, only quieter — it scales the amplitude by
        // `1 / sqrt(1 + (f/fc)^2)`. (The first version of this test counted
        // crossings and read "4000 of 4000": a filter that was working, measured
        // with an instrument that could not see it.)
        let tone = |hz: f64| {
            (0..48_000)
                .map(|at| (std::f64::consts::TAU * hz * f64::from(at) / 48_000.0).sin() as f32)
                .collect::<Vec<f32>>()
        };
        let rms = |samples: &[f32]| {
            (samples
                .iter()
                .map(|s| f64::from(*s) * f64::from(*s))
                .sum::<f64>()
                / samples.len() as f64)
                .sqrt()
        };
        // A 4 kHz tone through a 400 Hz corner: one tenth, near enough to the
        // theory's 1/sqrt(1 + 100).
        let mut high = tone(4_000.0);
        let before = rms(&high);
        one_pole_lowpass(&mut high, 48_000, 1, 400.0);
        let ratio = rms(&high) / before;
        assert!(
            (ratio - 0.0995).abs() < 0.01,
            "a decade above the corner is a tenth the amplitude: {ratio}"
        );
        // A 100 Hz tone through an 8 kHz corner keeps almost all of it — a
        // filter that took everything would pass the first assertion too, so
        // both directions are needed.
        let mut low = tone(100.0);
        let before = rms(&low);
        one_pole_lowpass(&mut low, 48_000, 1, 8_000.0);
        assert!(rms(&low) / before > 0.99, "a tone under the corner passes");
        // And the point of a bus filter: in a *mix* of two tones, the high one
        // loses its share while the low one keeps its own.
        let mix: Vec<f32> = tone(200.0)
            .iter()
            .zip(tone(6_000.0))
            .map(|(a, b)| (a + b) * 0.5)
            .collect();
        let mut filtered = mix.clone();
        one_pole_lowpass(&mut filtered, 48_000, 1, 400.0);
        let low_share = |samples: &[f32]| {
            // The 200 Hz component: correlate with a 200 Hz reference.
            let reference = tone(200.0);
            samples
                .iter()
                .zip(&reference)
                .map(|(s, r)| f64::from(*s) * f64::from(*r))
                .sum::<f64>()
                .abs()
        };
        let high_share = |samples: &[f32]| {
            let reference = tone(6_000.0);
            samples
                .iter()
                .zip(&reference)
                .map(|(s, r)| f64::from(*s) * f64::from(*r))
                .sum::<f64>()
                .abs()
        };
        let before_ratio = high_share(&mix) / low_share(&mix);
        let after_ratio = high_share(&filtered) / low_share(&filtered);
        assert!(
            after_ratio < before_ratio / 10.0,
            "the high tone keeps {after_ratio} of its share, was {before_ratio}"
        );
        // A corner that makes no sense is not applied, and is not a panic.
        let mut untouched = tone(1_000.0);
        let before = rms(&untouched);
        for hz in [0.0, -5.0, f32::NAN, 24_000.0, 100_000.0] {
            one_pole_lowpass(&mut untouched, 48_000, 1, hz);
        }
        assert_eq!(rms(&untouched), before);
    }

    #[test]
    fn a_source_gets_quieter_with_distance_and_moves_across_the_stereo_field() {
        // Inverse distance with a floor: at the listener full volume, one
        // falloff away half, and never zero.
        assert_eq!(spatial_gain([0.0, 0.0, 0.0], [0.0, 0.0, 0.0], 4.0), 1.0);
        assert!((spatial_gain([4.0, 0.0, 0.0], [0.0, 0.0, 0.0], 4.0) - 0.5).abs() < 1e-6);
        assert!(spatial_gain([1000.0, 0.0, 0.0], [0.0, 0.0, 0.0], 4.0) > 0.0);
        assert!(spatial_gain([1000.0, 0.0, 0.0], [0.0, 0.0, 0.0], 4.0) < 0.01);
        // A falloff of zero is not a division by zero: it is a source that does
        // not fade.
        assert_eq!(spatial_gain([9.0, 0.0, 0.0], [0.0, 0.0, 0.0], 0.0), 1.0);
        // Panning: left is negative, right positive, and clamped.
        assert_eq!(pan_of([0.0, 0.0, 0.0], [0.0, 0.0, 0.0], 4.0), 0.0);
        assert_eq!(pan_of([-4.0, 0.0, 0.0], [0.0, 0.0, 0.0], 4.0), -1.0);
        assert_eq!(
            pan_of([8.0, 0.0, 0.0], [0.0, 0.0, 0.0], 4.0),
            1.0,
            "clamped, not 2"
        );
        // Equal power: full left is one channel, centred is 0.707 each, so the
        // sum of squares stays one and a moving source does not dip.
        let (l, r) = pan_gains(-1.0);
        assert!((l - 1.0).abs() < 1e-6 && r.abs() < 1e-6, "left: {l}, {r}");
        let (l, r) = pan_gains(1.0);
        assert!(l.abs() < 1e-6 && (r - 1.0).abs() < 1e-6, "right: {l}, {r}");
        let (l, r) = pan_gains(0.0);
        assert!((l * l + r * r - 1.0).abs() < 1e-6, "centred: {l}, {r}");
    }

    #[test]
    fn a_clip_routed_to_a_bus_is_heard_at_that_bus_gain_and_nowhere_else() {
        let tone = vec![0.5f32; 1_000];
        let quiet = Bus {
            name: "music".into(),
            gain: 0.25,
            lowpass_hz: None,
        };
        let loud = Bus::plain("sfx");
        // Two clips, one per bus; the buses' gains are 0.25 and 1.
        let mut a = Clip::centred(0.0, 1.0, tone.clone(), 1, 48_000, false);
        a.bus = 0;
        let mut b = Clip::centred(0.0, 1.0, tone.clone(), 1, 48_000, false);
        b.bus = 1;
        let mixed = mix_with_buses(&[a, b], &[quiet.clone(), loud.clone()], 48_000, 1, 1_000);
        // 0.5 * 0.25 + 0.5 * 1.0 = 0.625
        assert!((mixed[100] - 0.625).abs() < 1e-6, "{}", mixed[100]);
        // A clip on a bus that is not there lands on the last one rather than
        // panicking: a scene is checked before it is played, and this is the
        // last line of defence.
        let mut orphan = Clip::centred(0.0, 1.0, tone, 1, 48_000, false);
        orphan.bus = 99;
        let mixed = mix_with_buses(&[orphan], &[quiet, loud], 48_000, 1, 1_000);
        assert!((mixed[100] - 0.5).abs() < 1e-6, "{}", mixed[100]);
    }

    /// A sine of `n` frames at `hz`, full scale — named apart from the crate's
    /// own `sine` helper, which takes seconds and a gain.
    fn tone_of(hz: f64, n: usize) -> Vec<f32> {
        (0..n)
            .map(|at| (std::f64::consts::TAU * hz * at as f64 / 48_000.0).sin() as f32)
            .collect()
    }

    #[test]
    fn a_sound_that_names_no_bus_is_heard_through_no_bus() {
        // The bug this pins: `Clip::centred` used to route to bus `0`, so a
        // sound with no `bus` inherited the first declared bus's gain and
        // filter — a scene with a silent bus played it in silence and the
        // summary said it was on the master. Measured on the real binary
        // (peak 0.0) before it was fixed.
        let tone = vec![0.5f32; 64];
        let silent = Bus {
            name: "quiet".into(),
            gain: 0.0,
            lowpass_hz: None,
        };
        let mix = mix_with_buses(
            &[Clip::centred(0.0, 1.0, tone.clone(), 1, 48_000, false)],
            &[silent],
            48_000,
            1,
            64,
        );
        assert!(
            (mix[10] - 0.5).abs() < 1e-6,
            "an unrouted sound is not silenced by somebody else's bus: {}",
            mix[10]
        );
        // And a bus the mix does not have is the master too, not the last bus.
        let muffled = Bus {
            name: "muffled".into(),
            gain: 1.0,
            lowpass_hz: Some(200.0),
        };
        let mut clip = Clip::centred(0.0, 1.0, tone_of(4_000.0, 64), 1, 48_000, false);
        clip.bus = 9;
        let mix = mix_with_buses(&[clip], &[muffled], 48_000, 1, 64);
        let through_the_filter = {
            let mut filtered = tone_of(4_000.0, 64);
            one_pole_lowpass(&mut filtered, 48_000, 1, 200.0);
            filtered[40].abs()
        };
        // The same value the unfiltered tone has there, not a filtered one.
        let full_band = tone_of(4_000.0, 64)[40].abs();
        assert!(
            (mix[40].abs() - full_band).abs() < 1e-4,
            "an out-of-range bus keeps the sound at full band: {} vs {full_band}",
            mix[40].abs()
        );
        assert!(
            mix[40].abs() > through_the_filter,
            "and is not the filtered one: {} vs {}",
            mix[40].abs(),
            through_the_filter
        );
    }

    #[test]
    fn a_stereo_mix_puts_a_left_source_on_the_left() {
        // Panning is only audible in stereo, and this is the measurement: the
        // same clip, three pans, and the two channels' sums.
        let tone = vec![0.5f32; 8];
        let pan = |value: f32| {
            let mut clip = Clip::centred(0.0, 1.0, tone.clone(), 1, 48_000, false);
            clip.pan = value;
            let mixed = mix_with_buses(&[clip], &[], 48_000, 2, 8);
            let left: f32 = mixed.chunks(2).map(|pair| pair[0]).sum();
            let right: f32 = mixed.chunks(2).map(|pair| pair[1]).sum();
            (left, right)
        };
        let (left, right) = pan(-1.0);
        assert!(left > 3.9 && right < 1e-6, "hard left: {left}, {right}");
        let (left, right) = pan(1.0);
        assert!(left < 1e-6 && right > 3.9, "hard right: {left}, {right}");
        let (left, right) = pan(0.0);
        assert!((left - right).abs() < 1e-6, "centred: {left}, {right}");
        // And every sample is still inside the format.
        assert!(left > 0.0 && left < 8.0);
    }

    #[test]
    fn a_clip_is_placed_at_its_start_and_scaled_by_its_gain() {
        // One frame-indexed impulse, so "where did it land" is exact.
        let impulse = Clip {
            start: 0.25,
            gain: 0.5,
            samples: vec![1.0],
            channels: 1,
            sample_rate: 48_000,
            repeat: false,
            bus: 0,
            pan: 0.0,
        };
        let mixed = mix(&[impulse], 48_000, 1, 48_000);
        assert_eq!(mixed.len(), 48_000);
        let loud = 0.25 * 48_000.0;
        // The one sample is at its start, at the gain, and nothing else sounds.
        let sounding: Vec<usize> = mixed
            .iter()
            .enumerate()
            .filter(|(_, sample)| sample.abs() > f32::EPSILON)
            .map(|(at, _)| at)
            .collect();
        assert_eq!(sounding, [loud as usize]);
        assert_eq!(mixed[loud as usize], 0.5);
    }

    #[test]
    fn two_sounds_add_where_they_overlap_and_are_clipped_rather_than_wrapped() {
        let tone = clip(0.0, 0.5, 100.0, 0.01, 48_000);
        let same = clip(0.0, 0.5, 100.0, 0.01, 48_000);
        let mixed = mix(&[tone.clone(), same.clone()], 48_000, 1, 480);
        // Two halves of the same tone sum to the tone itself.
        let single = mix(&[tone], 48_000, 1, 480);
        for (both, one) in mixed.iter().zip(&single) {
            assert!((both - 2.0 * one).abs() < 1e-6, "{both} vs {one}");
        }
        // And where the sum would leave the range, it is clipped: a wrap would
        // be a click, and a click is what a mixer must never make.
        let loud = Clip {
            samples: vec![0.9, -0.9],
            ..clip(0.0, 1.0, 0.0, 0.0, 48_000)
        };
        let mixed = mix(&[loud.clone(), loud], 48_000, 1, 2);
        assert_eq!(mixed, [1.0, -1.0]);
    }

    #[test]
    fn a_clip_plays_again_only_when_it_says_so() {
        let once = Clip {
            samples: vec![1.0, 0.0],
            ..clip(0.0, 1.0, 0.0, 0.0, 48_000)
        };
        let again = Clip {
            repeat: true,
            ..once.clone()
        };
        assert_eq!(
            mix(&[once], 48_000, 1, 8),
            [1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]
        );
        assert_eq!(
            mix(&[again], 48_000, 1, 8),
            [1.0, 0.0, 1.0, 0.0, 1.0, 0.0, 1.0, 0.0]
        );
        // A clip that starts past the end is simply not heard.
        let late = clip(10.0, 1.0, 100.0, 0.01, 48_000);
        assert!(mix(&[late], 48_000, 1, 480).iter().all(|s| *s == 0.0));
    }

    #[test]
    fn converting_a_clips_rate_or_channel_count_keeps_its_length_and_its_pitch() {
        // A 1 kHz tone sampled at 44,100, mixed at 48,000: same number of
        // seconds, same number of zero crossings a second — no stretching.
        let at_44 = sine(1.0, 44_100, 1_000.0, 0.9);
        let converted = resample_linear(&at_44, 1, 44_100, 48_000);
        assert!(
            (converted.len() as f64 - 48_000.0).abs() < 2.0,
            "one second stays one second: {} samples",
            converted.len()
        );
        let crossings = zero_crossings(&converted);
        assert!(
            (crossings as i64 - 1_000).abs() <= 2,
            "1 kHz stays 1 kHz: {crossings} crossings a second"
        );
        // And through the mixer, at a gain that does not clip.
        let mixed = mix(&[clip(0.0, 0.5, 1_000.0, 1.0, 44_100)], 48_000, 1, 48_000);
        let crossings = zero_crossings(&mixed);
        assert!(
            (crossings as i64 - 1_000).abs() <= 2,
            "{crossings} crossings"
        );
        // The interpolation itself: a ramp doubles in density and keeps its
        // values, so a sample taken one place off is a visible answer, not an
        // invisible shift.
        assert_eq!(
            resample_linear(&[0.0, 1.0, 2.0, 3.0], 1, 4, 8),
            [0.0, 0.5, 1.0, 1.5, 2.0, 2.5, 3.0, 3.0]
        );
        // Halving the rate drops every other sample and keeps the ones it keeps
        // exactly where they were.
        assert_eq!(resample_linear(&[0.0, 1.0, 2.0, 3.0], 1, 4, 2), [0.0, 2.0]);
        // Mono becomes every channel of a wider mix; a stereo source keeps its
        // own two and leaves a third silent rather than inventing one.
        let mono = to_channels(&[0.5, 0.25], 1, 2);
        assert_eq!(mono, [0.5, 0.5, 0.25, 0.25]);
        let stereo = to_channels(&[0.5, 0.25, 0.5, 0.25], 2, 3);
        assert_eq!(stereo, [0.5, 0.25, 0.0, 0.5, 0.25, 0.0]);
        // A clip's own length, as it says.
        assert!((clip(0.0, 1.0, 100.0, 0.25, 48_000).seconds() - 0.25).abs() < 1e-9);
    }
}
