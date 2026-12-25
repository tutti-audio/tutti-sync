use tutti_midi1::system::QuarterFrame;
use tutti_sync::arrayvec::ArrayVec;
use tutti_sync::tutti_ump::Instant;
use tutti_sync::tutti_units::{PlaybackRate, Seconds};
use tutti_sync::{Position, Reading, SourceEvent, TickCounts, TickSettings, TickState, Ticks};
use tutti_universal_sysex::mtc::{Labels, QuarterFrameCycle, Rate, TimeCode};
use tutti_universal_sysex::sample_dump::{Handshake, HandshakeFlag};

/// The Quarter Frames of a cycle, which spans two frames.
const PIECES: u8 = 8;
/// The most frames the label of a cycle is past the one before it: the two it spans. A source
/// read from VITC may also give one or none (RP-004 p. 4).
const ADVANCE: i64 = 2;
/// How far a label may be from where the source is expected and still agree, in frames.
const AGREE: f64 = 2.0;
/// Cycles with no advance that say the source stands.
const STANDING: u8 = 2;
/// The cycles the position is fitted over.
const WINDOW: usize = 32;
/// The fewest cycles a slope is taken from.
const SLOPE_FROM: usize = 8;

/// The events of one message, in order: at most three, as a loss, a stop and a locate.
pub type MtcEvents = ArrayVec<SourceEvent, 3>;

/// What an [`MtcReader`] has counted since it was made.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct MtcCounts {
    /// What its [`Ticks`] counted of the Quarter Frames. It starts again with them, after a
    /// Full Message, a NAK or a change of direction.
    pub ticks: TickCounts,
    /// Cycles of Quarter Frames that were not used: one with a piece missing, one that states
    /// no time code, such as a label drop-frame skips, or one that jumped and the next did not
    /// bear out.
    pub discarded_cycles: u64,
    /// Full Messages that stated where a playing source was, and so moved nothing.
    pub ignored_full_messages: u64,
}

/// What the source was doing when last heard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    /// Not running, or not yet known to.
    Stopped,
    Rolling,
    /// Quarter Frames arrive and state the same frame.
    Standing,
    /// Rolling, and silent since.
    Lost,
}

/// A complete cycle that was used.
#[derive(Clone, Copy, Debug)]
struct Cycle {
    time: TimeCode,
    /// The number, on the reader's count of Quarter Frames, of its first.
    first: i64,
    /// Its label in quarter frames, counted on past midnight.
    quarters: i64,
    /// When its last Quarter Frame arrived.
    at: Instant,
}

impl Cycle {
    /// The frames from this cycle's label to `time`'s, the nearer way round a day, or `None`
    /// for another rate.
    fn advance(&self, time: TimeCode) -> Option<i64> {
        (self.time.rate() == time.rate())
            .then(|| wrap(frames(time) - frames(self.time), day(time.rate())))
    }

    /// The advance to a cycle that starts at `first`, if it is one a source that went on could
    /// give: none, or up to two frames for each cycle since.
    fn follows(&self, time: TimeCode, first: i64) -> Option<i64> {
        let cycles = ((first - self.first) / i64::from(PIECES)).max(1);
        self.advance(time)
            .filter(|frames| (0..=ADVANCE * cycles).contains(frames))
    }
}

/// The last cycles' offsets of label from count, fitted with a line.
#[derive(Clone, Copy, Debug)]
struct Window {
    /// The count of a cycle's first Quarter Frame, and how far its label in quarter frames is
    /// ahead of it.
    samples: [(i64, i64); WINDOW],
    len: usize,
    next: usize,
}

impl Default for Window {
    fn default() -> Self {
        Self {
            samples: [(0, 0); WINDOW],
            len: 0,
            next: 0,
        }
    }
}

impl Window {
    fn push(&mut self, count: i64, offset: i64) {
        self.samples[self.next] = (count, offset);
        self.next = (self.next + 1) % WINDOW;
        self.len = (self.len + 1).min(WINDOW);
    }

    /// The offset at the count `at`, and how much it grows for each Quarter Frame.
    ///
    /// The samples are weighted by `((i + 1)(n - i))²`, `i` their place from the oldest: the
    /// weights fall to nothing at both ends, so a sample enters and leaves the window without
    /// a step, and steps that repeat hardly move the line.
    fn fit(&self, at: f64) -> (f64, f64) {
        let oldest = (self.next + WINDOW - self.len) % WINDOW;
        let Some(&(count, offset)) = self.samples.get((self.next + WINDOW - 1) % WINDOW) else {
            return (0.0, 0.0);
        };
        if self.len == 0 {
            return (0.0, 0.0);
        }
        let n = self.len;
        let weighted = || {
            (0..n).map(move |i| {
                let (x, d) = self.samples[(oldest + i) % WINDOW];
                let taper = ((i + 1) * (n - i)) as f64;
                (taper * taper, (x - count) as f64, (d - offset) as f64)
            })
        };
        let (total, sum_x, sum_d) = weighted().fold((0.0, 0.0, 0.0), |(t, a, b), (w, x, d)| {
            (t + w, a + w * x, b + w * d)
        });
        let (mean_x, mean_d) = (sum_x / total, sum_d / total);
        let (cross, square) = weighted().fold((0.0, 0.0), |(c, s), (w, x, d)| {
            let from = x - mean_x;
            (c + w * from * (d - mean_d), s + w * from * from)
        });
        let slope = if n >= SLOPE_FROM && square > 0.0 {
            cross / square
        } else {
            0.0
        };
        let here = at - count as f64;
        (offset as f64 + mean_d + slope * (here - mean_x), slope)
    }
}

/// Where the source was last known to be.
#[derive(Clone, Copy, Debug)]
struct Heard {
    /// In frames from midnight, counted on past the next one.
    frames: f64,
    rate: Rate,
    at: Instant,
}

/// The direction of the Quarter Frames and the cycle being put together.
#[derive(Clone, Copy, Debug)]
struct Pieces {
    /// The number of the latest.
    latest: Option<u8>,
    /// The reader's count of Quarter Frames, which is the latest's number in eights.
    count: i64,
    cycle: QuarterFrameCycle,
    /// How many of the cycle are in.
    have: u8,
    /// A piece one step against the direction, until the next says whether it turned.
    against: Option<u8>,
}

impl Default for Pieces {
    fn default() -> Self {
        Self {
            latest: None,
            count: 0,
            cycle: QuarterFrameCycle::ZERO,
            have: 0,
            against: None,
        }
    }
}

/// Reads MIDI Time Code into the [`SourceEvent`]s of a source that states a time.
///
/// Give it every Quarter Frame ([`quarter_frame`](Self::quarter_frame)), Full Message
/// ([`full_message`](Self::full_message)) and handshake ([`handshake`](Self::handshake)) of one
/// input, in order, and call [`expire`](Self::expire) at [`deadline`](Self::deadline).
///
/// # The time it states
///
/// A source's time code counts frames; the app's song starts at beat 0. `origin` is the time
/// code at beat 0, and the time stated is the frames from it to the source's, at the rate the
/// source states: a frame is 1/24, 1/25 or 1/30 s, and 1001/30000 s for drop-frame. It is taken
/// the nearer way round a day, so a time code up to twelve hours before the origin is a time
/// before the song. Drop-frame labels are counted, not read as hours and minutes. An origin
/// frame number the rate does not reach is counted on into the next second, and a label
/// drop-frame skips is the next it has.
///
/// The speed is measured from the Quarter Frames' spacing. A source that states 30 fps
/// non-drop and runs at 29.97, as some do, is read at 0.999 of speed, and its time follows its
/// labels.
///
/// # Running
///
/// - **Start.** Two cycles of eight whose labels agree give a [`SourceEvent::Start`]. RP-004
///   p. 3 asks for one full sequence before lock; asking for two is this reader's choice, so
///   that one corrupted cycle moves nothing. After a Full Message one cycle that agrees with
///   it, to two frames, is enough.
/// - **Where in the frame.** `F1 0X` is sent on the boundary of the frame it states (p. 3), and
///   the pieces after it a quarter frame apart, so the source's place is known to each. The
///   figures are fitted over the last 32 cycles, which leaves a source that advances by two
///   frames a cycle as it is.
/// - **VITC.** A cycle may advance by one frame or none, and be odd (p. 4). The fit takes the
///   mean advance, so the steps do not move the position. A step of none or one in a source
///   that otherwise advances by two may also be a small move back, of one or two frames: it is
///   taken up over the window, and the transport's slip rule covers what is left.
/// - **Standing.** Two cycles with no advance give a [`SourceEvent::Stop`] at the frame they
///   state, and an advance starts it again. A transport may have run some four frames past,
///   and goes back.
///   A VITC source that does not run at its own speed is read at it for the first eight
///   cycles, so a transport may move to it once after the start.
/// - **Jumps.** A cycle that does not agree with the one before is kept until the next: if
///   that agrees with it, the source has moved, and starts again there.
/// - **Silence.** [`SourceEvent::Lost`] after four periods, or 50 ms if that is longer. A source
///   that says nothing when it stops is stopped by the Follower's freewheel
///   ([`FollowSettings::TIME_CODE`](tutti_sync::FollowSettings::TIME_CODE)). One that returns
///   where it would by then be, to two frames, goes on; another starts.
///
/// # Full Messages and NAK
///
/// A Full Message while the source is not running is a [`SourceEvent::Locate`], as sent while a
/// tape shuttles; time runs again on the Quarter Frames that follow (p. 3 and p. 5). While it
/// runs, one that states where it is to two frames says nothing, and another stops it and
/// locates.
///
/// RP-004 p. 4 says a transmitter whose synchronization drops should send a NAK, which the
/// receiver takes as "tape has stopped". It gives no bytes; the NAK read here is the one of
/// M1 p. 36, `F0 7E <device ID> 7E pp F7`, with any device ID and packet number, and only while
/// time runs. A NAK meant for a sample dump on the same input while time code runs stops the
/// source too, and the Quarter Frames after it start it again.
///
/// # Reverse
///
/// Two steps back in a row in the pieces' numbers say the time code runs backwards (p. 3); one
/// piece out of place is passed over. The source
/// stops, and each complete cycle then gives a [`SourceEvent::Locate`] at the frame it states,
/// until two steps forward.
///
/// Every call takes a bounded time and none allocates.
///
/// # Examples
///
/// ```
/// use tutti_sync_midi::MtcReader;
/// use tutti_sync_midi::tutti_sync::SourceEvent;
/// use tutti_sync_midi::tutti_sync::tutti_ump::Instant;
/// use tutti_sync_midi::tutti_universal_sysex::mtc::{Labels, Rate, TimeCode};
///
/// let midnight = Labels { hours: 0, minutes: 0, seconds: 0, frames: 0 };
/// let mut reader = MtcReader::new(midnight);
///
/// // 25 fps: a Quarter Frame every 10 ms, a cycle every two frames.
/// let mut started = false;
/// for n in 0..16u64 {
///     let cycle = TimeCode::from_frame_count(2 * (n / 8), Rate::Fps25).quarter_frames();
///     let piece = cycle.frames()[(n % 8) as usize];
///     for event in reader.quarter_frame(piece, Instant::from_micros(n * 10_000)) {
///         started |= matches!(event, SourceEvent::Start { .. });
///     }
/// }
/// assert!(started);
/// ```
#[derive(Clone, Debug)]
pub struct MtcReader {
    origin: Labels,
    ticks: Ticks,
    pieces: Pieces,
    mode: Mode,
    reversed: bool,
    last: Option<Cycle>,
    /// A cycle that did not agree with the last one, until the next says whether it was a move.
    jump: Option<Cycle>,
    /// A Full Message no cycle has followed yet.
    cued: Option<TimeCode>,
    /// Cycles in a row with no advance.
    unmoved: u8,
    window: Window,
    heard: Option<Heard>,
    /// The speed last read while rolling.
    speed: f64,
    discarded_cycles: u64,
    ignored_full_messages: u64,
}

impl MtcReader {
    /// Creates a reader whose time is counted from the time code `origin`, the one at beat 0.
    #[must_use]
    pub fn new(origin: Labels) -> Self {
        Self {
            origin,
            ticks: Ticks::new(TickSettings::MTC),
            pieces: Pieces::default(),
            mode: Mode::Stopped,
            reversed: false,
            last: None,
            jump: None,
            cued: None,
            unmoved: 0,
            window: Window::default(),
            heard: None,
            speed: 1.0,
            discarded_cycles: 0,
            ignored_full_messages: 0,
        }
    }

    /// Changes the time code at beat 0, which the events from now on are counted from.
    pub fn set_origin(&mut self, origin: Labels) {
        self.origin = origin;
    }

    /// Takes a Quarter Frame that arrived at `at`.
    pub fn quarter_frame(&mut self, frame: QuarterFrame, at: Instant) -> MtcEvents {
        let mut events = MtcEvents::new();
        events.extend(self.expire(at));
        let number = frame.message_type().get();
        if self.pieces.latest == Some(number) {
            return events;
        }
        // The number one step against the direction from `from`.
        let back = if self.reversed { 1 } else { PIECES - 1 };
        let against = |from: u8| number == (from + back) % PIECES;
        if self.pieces.against.take().is_some_and(against) {
            self.turn(at, &mut events);
            self.pieces.latest = Some(number);
            self.pieces.count = i64::from(number);
            return events;
        }
        if self.pieces.latest.is_some_and(against) {
            self.pieces.against = Some(number);
            return events;
        }
        let step = self
            .pieces
            .latest
            .map(|latest| (number + PIECES - latest) % PIECES);
        self.pieces.latest = Some(number);
        if self.reversed {
            self.backward(frame, at, &mut events);
        } else {
            self.forward(frame, step, at, &mut events);
        }
        events
    }

    /// Takes a Full Message that arrived at `at`.
    pub fn full_message(&mut self, time: TimeCode, at: Instant) -> MtcEvents {
        let mut events = MtcEvents::new();
        events.extend(self.expire(at));
        let locate = SourceEvent::Locate {
            position: self.position(frames(time) as f64, time.rate()),
        };
        match (self.mode, self.heard) {
            (Mode::Rolling, Some(heard)) => {
                let here = self.carried(heard, at);
                let off = wrap_frames(frames(time) as f64 - here, day(heard.rate));
                if heard.rate == time.rate() && off.abs() <= AGREE {
                    self.ignored_full_messages = self.ignored_full_messages.saturating_add(1);
                    return events;
                }
                events.push(SourceEvent::Stop {
                    at,
                    position: Some(self.position(here, heard.rate)),
                });
            }
            (Mode::Lost, _) => events.push(SourceEvent::Stop { at, position: None }),
            _ => {}
        }
        events.push(locate);
        self.reset();
        self.reversed = false;
        self.cued = Some(time);
        self.heard = Some(Heard {
            frames: frames(time) as f64,
            rate: time.rate(),
            at,
        });
        events
    }

    /// Takes a handshaking message that arrived at `at`: a NAK says a running source has
    /// stopped, and any other says nothing.
    pub fn handshake(&mut self, handshake: Handshake, at: Instant) -> MtcEvents {
        let mut events = MtcEvents::new();
        events.extend(self.expire(at));
        if handshake.flag == HandshakeFlag::Nak && matches!(self.mode, Mode::Rolling | Mode::Lost) {
            let position = self
                .heard
                .map(|heard| self.position(heard.frames, heard.rate));
            events.push(SourceEvent::Stop { at, position });
            self.reset();
        }
        events
    }

    /// Returns [`SourceEvent::Lost`] if a rolling source has been silent until the
    /// [`deadline`](Self::deadline) and `now` has reached it.
    pub fn expire(&mut self, now: Instant) -> Option<SourceEvent> {
        let deadline = self.ticks.deadline()?;
        if !self.ticks.expire(now) {
            return None;
        }
        self.pieces = Pieces::default();
        match self.mode {
            Mode::Rolling => {
                self.mode = Mode::Lost;
                Some(SourceEvent::Lost { at: deadline })
            }
            Mode::Standing => {
                self.mode = Mode::Stopped;
                self.last = None;
                None
            }
            Mode::Stopped | Mode::Lost => None,
        }
    }

    /// Returns when a rolling source is lost if no Quarter Frame arrives before, or `None`
    /// when nothing waits on time.
    #[must_use]
    pub fn deadline(&self) -> Option<Instant> {
        self.ticks
            .deadline()
            .filter(|_| matches!(self.mode, Mode::Rolling | Mode::Standing))
    }

    /// Returns the time code of the frame the source was last known to be in, or `None` before
    /// a Full Message or a lock.
    #[must_use]
    pub fn time_code(&self) -> Option<TimeCode> {
        let heard = self.heard?;
        // A frame's start, reached to within the rounding of the fit, is in that frame.
        let mut frame = (heard.frames + 1e-6) as i64;
        if frame as f64 > heard.frames + 1e-6 {
            frame -= 1;
        }
        let count = frame.rem_euclid(day(heard.rate));
        Some(TimeCode::from_frame_count(count.unsigned_abs(), heard.rate))
    }

    /// Returns whether the time code runs backwards.
    #[must_use]
    pub fn reversed(&self) -> bool {
        self.reversed
    }

    /// Returns what has been counted.
    #[must_use]
    pub fn counts(&self) -> MtcCounts {
        MtcCounts {
            ticks: self.ticks.counts(),
            discarded_cycles: self.discarded_cycles,
            ignored_full_messages: self.ignored_full_messages,
        }
    }

    /// Forgets the run of Quarter Frames, not where the source was heard to be.
    fn reset(&mut self) {
        self.ticks = Ticks::new(TickSettings::MTC);
        self.pieces = Pieces::default();
        self.mode = Mode::Stopped;
        self.last = None;
        self.jump = None;
        self.cued = None;
        self.unmoved = 0;
        self.window = Window::default();
    }

    fn turn(&mut self, at: Instant, events: &mut MtcEvents) {
        if matches!(self.mode, Mode::Rolling | Mode::Lost) {
            let position = self
                .heard
                .map(|heard| self.position(heard.frames, heard.rate));
            events.push(SourceEvent::Stop { at, position });
        }
        self.reset();
        self.reversed = !self.reversed;
    }

    /// A piece of a cycle that runs backwards: `F1 7X` first, and `F1 0X` on the boundary of
    /// the frame it states.
    fn backward(&mut self, frame: QuarterFrame, at: Instant, events: &mut MtcEvents) {
        let number = frame.message_type().get();
        if number == PIECES - 1 {
            self.pieces.cycle = QuarterFrameCycle::ZERO.with(frame);
            self.pieces.have = 1;
        } else if self.pieces.have > 0 && number == PIECES - 1 - self.pieces.have {
            self.pieces.cycle = self.pieces.cycle.with(frame);
            self.pieces.have += 1;
        } else {
            self.pieces.have = 0;
        }
        if self.pieces.have == PIECES {
            self.pieces.have = 0;
            let Some(time) = TimeCode::from_cycle(self.pieces.cycle) else {
                self.discarded_cycles = self.discarded_cycles.saturating_add(1);
                return;
            };
            let count = frames(time) as f64;
            self.heard = Some(Heard {
                frames: count,
                rate: time.rate(),
                at,
            });
            events.push(SourceEvent::Locate {
                position: self.position(count, time.rate()),
            });
        }
    }

    fn forward(
        &mut self,
        frame: QuarterFrame,
        step: Option<u8>,
        at: Instant,
        events: &mut MtcEvents,
    ) {
        let number = frame.message_type().get();
        match step {
            Some(step) => {
                self.pieces.count += i64::from(step);
                self.ticks.skip(u32::from(step) - 1);
            }
            None => self.pieces.count = i64::from(number),
        }
        self.ticks.tick(at);
        if number == self.pieces.have || number == 0 {
            if number == 0 {
                if self.pieces.have > 0 {
                    self.discarded_cycles = self.discarded_cycles.saturating_add(1);
                }
                self.pieces.cycle = QuarterFrameCycle::ZERO;
                self.pieces.have = 0;
            }
            self.pieces.cycle = self.pieces.cycle.with(frame);
            self.pieces.have += 1;
        } else if self.pieces.have > 0 {
            self.discarded_cycles = self.discarded_cycles.saturating_add(1);
            self.pieces.have = 0;
        }
        let mut started = false;
        if self.pieces.have == PIECES {
            self.pieces.have = 0;
            match TimeCode::from_cycle(self.pieces.cycle) {
                Some(time) => started = self.cycle(time, at, events),
                None => self.discarded_cycles = self.discarded_cycles.saturating_add(1),
            }
        }
        if self.mode != Mode::Rolling {
            return;
        }
        let (Some(position), Some(index), Some(period), Some(last)) = (
            self.ticks.position(at),
            self.ticks.index(),
            self.ticks.period(),
            self.last,
        ) else {
            return;
        };
        let rate = last.time.rate();
        // The count this arrival is at, by the filtered times of the Quarter Frames.
        let count = self.pieces.count as f64 + (position - index as f64);
        let (offset, slope) = self.window.fit(count);
        let frames = (count + offset) / 4.0;
        self.heard = Some(Heard { frames, rate, at });
        let nominal = frame_seconds(rate) / 4.0;
        self.speed = nominal / period.get() * (1.0 + slope);
        if started {
            let position = self.position(frames, rate);
            events.push(SourceEvent::Start { at, position });
        }
        events.push(SourceEvent::Timing {
            at,
            reading: Reading::Time {
                time: Some(self.time(frames, rate)),
                speed: PlaybackRate::new(self.speed),
            },
            locked: self.ticks.state() == TickState::Locked,
        });
    }

    /// Takes a complete cycle and returns whether the source starts with it.
    fn cycle(&mut self, time: TimeCode, at: Instant, events: &mut MtcEvents) -> bool {
        let first = self.pieces.count - i64::from(PIECES - 1);
        let new = Cycle {
            time,
            first,
            quarters: 4 * frames(time),
            at,
        };
        let cued = self.cued.take().is_some_and(|cued| {
            cued.rate() == time.rate()
                && (wrap(frames(time) - frames(cued), day(time.rate())).abs() as f64) <= AGREE
        });
        let follows = self.last.and_then(|last| {
            let advance = last.follows(time, first)?;
            Some((last, advance))
        });
        match (self.mode, follows) {
            (Mode::Stopped, _) if cued => self.take_up(new),
            (Mode::Stopped, Some((_, 0))) => {
                self.mode = Mode::Standing;
                self.last = Some(new);
                events.push(SourceEvent::Locate {
                    position: self.position(frames(time) as f64, time.rate()),
                });
                false
            }
            (Mode::Stopped, Some(_)) => self.take_up(new),
            (Mode::Stopped, None) => {
                self.last = Some(new);
                false
            }
            (Mode::Lost, _) => {
                let went_on = self.last.is_some_and(|last| {
                    let since = at.duration_since(last.at).as_secs_f64();
                    let expected = since * self.speed / frame_seconds(time.rate());
                    last.advance(time)
                        .is_some_and(|advance| (advance as f64 - expected).abs() <= AGREE)
                });
                self.take_up(new);
                !went_on
            }
            (Mode::Rolling, Some((last, advance))) => {
                self.keep(new, last, advance);
                self.unmoved = if advance == 0 {
                    self.unmoved.saturating_add(1)
                } else {
                    0
                };
                if self.unmoved >= STANDING {
                    self.mode = Mode::Standing;
                    let frames = frames(time) as f64;
                    self.heard = Some(Heard {
                        frames,
                        rate: time.rate(),
                        at,
                    });
                    events.push(SourceEvent::Stop {
                        at,
                        position: Some(self.position(frames, time.rate())),
                    });
                }
                false
            }
            (Mode::Standing, Some((_, 0))) => {
                self.last = Some(new);
                self.jump = None;
                false
            }
            (Mode::Standing, Some(_)) => self.take_up(new),
            (Mode::Rolling | Mode::Standing, None) => {
                let confirmed = self.jump.and_then(|jump| jump.follows(time, first));
                match confirmed {
                    Some(advance) if self.mode == Mode::Rolling || advance > 0 => self.take_up(new),
                    Some(_) => {
                        self.last = Some(new);
                        self.jump = None;
                        events.push(SourceEvent::Locate {
                            position: self.position(frames(time) as f64, time.rate()),
                        });
                        false
                    }
                    None => {
                        if self.jump.replace(new).is_some() {
                            self.discarded_cycles = self.discarded_cycles.saturating_add(1);
                        }
                        false
                    }
                }
            }
        }
    }

    /// Takes the source up at `cycle`, as rolling: the fit starts again from it.
    fn take_up(&mut self, cycle: Cycle) -> bool {
        self.mode = Mode::Rolling;
        self.window = Window::default();
        self.window.push(cycle.first, cycle.quarters - cycle.first);
        self.last = Some(cycle);
        self.jump = None;
        self.unmoved = 0;
        true
    }

    /// Adds to the fit a cycle that is `advance` frames on from `last`.
    fn keep(&mut self, mut cycle: Cycle, last: Cycle, advance: i64) {
        cycle.quarters = last.quarters + 4 * advance;
        self.window.push(cycle.first, cycle.quarters - cycle.first);
        self.last = Some(cycle);
        if self.jump.take().is_some() {
            self.discarded_cycles = self.discarded_cycles.saturating_add(1);
        }
    }

    /// Where `heard` has got to by `at` at the speed last read.
    fn carried(&self, heard: Heard, at: Instant) -> f64 {
        let since = at.duration_since(heard.at).as_secs_f64();
        heard.frames + since * self.speed / frame_seconds(heard.rate)
    }

    fn position(&self, frames_from_midnight: f64, rate: Rate) -> Position {
        Position::Time(self.time(frames_from_midnight, rate))
    }

    /// The time from the origin to `frames_from_midnight`, at `rate`.
    fn time(&self, frames_from_midnight: f64, rate: Rate) -> Seconds {
        let origin = Labels {
            hours: self.origin.hours.min(23),
            minutes: self.origin.minutes.min(59),
            seconds: self.origin.seconds.min(59),
            frames: self.origin.frames.min(23),
        };
        // Every rate has the frames up to 23, so the clamped labels are some time code; the
        // frames past them are counted on.
        let beyond = self.origin.frames.saturating_sub(origin.frames);
        let origin = TimeCode::next_valid(rate, origin)
            .map_or(0, |origin| frames(origin) + i64::from(beyond));
        let from_origin = wrap_frames(frames_from_midnight - origin as f64, day(rate));
        Seconds::new(from_origin * frame_seconds(rate))
    }
}

/// The frames from midnight to `time`, counted, so that the labels drop-frame skips are none.
fn frames(time: TimeCode) -> i64 {
    i64::try_from(time.timecode().frame_count()).unwrap_or_default()
}

fn frame_seconds(rate: Rate) -> f64 {
    zero(rate).timecode().frame_rate().frame_period().get()
}

fn day(rate: Rate) -> i64 {
    i64::try_from(zero(rate).timecode().frame_rate().frames_per_day()).unwrap_or_default()
}

fn zero(rate: Rate) -> TimeCode {
    TimeCode::from_frame_count(0, rate)
}

/// `frames` the nearer way round a day of `day` frames.
fn wrap(frames: i64, day: i64) -> i64 {
    let turned = frames.rem_euclid(day);
    if turned > day / 2 {
        turned - day
    } else {
        turned
    }
}

fn wrap_frames(frames: f64, day: i64) -> f64 {
    let day = day as f64;
    let turned = frames % day;
    if turned > day / 2.0 {
        turned - day
    } else if turned <= -day / 2.0 {
        turned + day
    } else {
        turned
    }
}
