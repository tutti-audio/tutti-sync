//! A follower over a real `Machine`, and a source stated in closed form.

use crate::common::at;
use tutti_sync::tutti_midi1::Instant;
use tutti_sync::tutti_timeline::tutti_music::MeterMap;
use tutti_sync::tutti_timeline::tutti_tempo::TempoMap;
use tutti_sync::tutti_timeline::{
    At, Command, CommandError, CommandId, LoopRegion, Machine, PlayState, StopMode, Transport,
};
use tutti_sync::tutti_units::{Beat, Bpm, Frame, SampleRate, Samples};
use tutti_sync::{Commands, FollowSettings, Follower, Heard, Position, Reading, SourceEvent};

const RATE: f64 = 48_000.0;
/// The block, which is also the graph's latency: 10 ms.
pub(crate) const BLOCK: u64 = 480;
/// Blocks between two corrections of a locked source: 250 ms.
pub(crate) const CORRECTION: u64 = 25;
/// The input's time of frame 0.
pub(crate) const ORIGIN: f64 = 10.0;
/// How long after it is rendered a frame is heard.
pub(crate) const OUTPUT: f64 = 0.02;
/// From a reading at a block's start to when the frame its commands go on is heard: the output
/// delay, the latency and one block.
pub(crate) const AHEAD: f64 = OUTPUT + 0.02;

pub(crate) fn bpm(bpm: f64) -> Bpm {
    Bpm::new(bpm).unwrap()
}

/// The tempo `map` ends on: that of everything ahead of the last correction.
pub(crate) fn ahead(map: &TempoMap) -> f64 {
    map.points().last().unwrap().tempo.get()
}

/// A source that rolls from `started`, a time of the input, at `tempo` bpm.
#[derive(Clone, Copy)]
pub(crate) struct Source {
    pub(crate) started: f64,
    pub(crate) tempo: f64,
    /// Added to its position from now on.
    pub(crate) shift: f64,
    /// What its reader says its tempo is, as a part of what it is.
    pub(crate) stated: f64,
}

impl Source {
    pub(crate) fn new(started: f64, tempo: f64) -> Self {
        Self {
            started,
            tempo,
            shift: 0.0,
            stated: 1.0,
        }
    }

    pub(crate) fn beat(&self, time: f64) -> f64 {
        self.shift + (time - self.started) * self.tempo / 60.0
    }
}

pub(crate) struct Rig {
    pub(crate) machine: Machine,
    pub(crate) follower: Follower,
    /// The first frame not yet rendered.
    pub(crate) now: u64,
    /// The numbers of the follower's commands.
    given: Vec<CommandId>,
    /// Whether a full queue may refuse one of them.
    may_refuse: bool,
}

impl Rig {
    pub(crate) fn new(settings: FollowSettings) -> Self {
        Self::looped(settings, None)
    }

    pub(crate) fn looped(settings: FollowSettings, region: Option<LoopRegion>) -> Self {
        Self::of(settings, TempoMap::constant(bpm(120.0)), region)
    }

    /// An app whose tempo map is `map`.
    pub(crate) fn of(settings: FollowSettings, map: TempoMap, region: Option<LoopRegion>) -> Self {
        let transport = Transport::new(
            map,
            MeterMap::default(),
            SampleRate::HZ_48000,
            Samples::new(BLOCK as usize),
        )
        .with_loop(region)
        .unwrap();
        Self {
            machine: Machine::new(transport),
            follower: Follower::new(settings),
            now: 0,
            given: Vec::new(),
            may_refuse: false,
        }
    }

    /// The input's time as the next block is rendered.
    pub(crate) fn time(&self) -> f64 {
        ORIGIN + self.now as f64 / RATE
    }

    pub(crate) fn instant(&self) -> Instant {
        at(self.time())
    }

    /// The frame the next step's commands go on.
    pub(crate) fn target(&self) -> Frame {
        Frame::new(self.now + 2 * BLOCK)
    }

    /// Gives the follower `events` and one step, and renders a block.
    pub(crate) fn step(&mut self, events: &[SourceEvent]) -> Commands {
        let commands = self.ask(events);
        self.give_own(&commands);
        self.render();
        commands
    }

    /// As [`step`](Self::step), but the machine takes none of the commands, as with a full
    /// queue.
    pub(crate) fn step_refused(&mut self, events: &[SourceEvent]) -> Commands {
        let commands = self.ask(events);
        self.render();
        commands
    }

    fn ask(&mut self, events: &[SourceEvent]) -> Commands {
        for &event in events {
            self.follower.source(event);
        }
        let now = Frame::new(self.now);
        let heard = Heard {
            frame: now,
            at: at(self.time() + OUTPUT),
        };
        self.follower.step(
            self.machine.transport(),
            heard,
            now,
            Samples::new(BLOCK as usize),
            self.waiting(),
        )
    }

    /// The frame on which the last of the follower's commands that still wait takes effect.
    pub(crate) fn waiting(&self) -> Option<Frame> {
        self.given
            .iter()
            .filter_map(|&id| self.machine.command_frame(id))
            .max()
    }

    pub(crate) fn give(&mut self, commands: &[Command]) {
        for command in commands {
            self.queue(command);
        }
    }

    /// Gives commands of the follower, which [`waiting`](Self::waiting) then counts.
    pub(crate) fn give_own(&mut self, commands: &[Command]) {
        self.given.retain(|&id| self.machine.is_waiting(id));
        for command in commands {
            let from = Frame::new(self.now + BLOCK);
            match self.machine.command(command.clone(), from) {
                Ok(queued) => self.given.push(queued.id),
                Err(CommandError::Full(_)) if self.may_refuse => {}
                Err(error) => panic!("{error}"),
            }
        }
    }

    /// Leaves one place in the queue: the others are for commands an hour away.
    pub(crate) fn fill_but_one(&mut self) {
        let at = At::Frame(Frame::new(3600 * RATE as u64));
        while self.machine.pending() + 1 < Machine::CAPACITY {
            self.queue(&Command::Stop {
                at,
                mode: StopMode::Pause,
            });
        }
        self.may_refuse = true;
    }

    fn queue(&mut self, command: &Command) -> CommandId {
        let from = Frame::new(self.now + BLOCK);
        self.machine.command(command.clone(), from).unwrap().id
    }

    pub(crate) fn render(&mut self) {
        let end = Frame::new(self.now + BLOCK);
        while let Some(due) = self.machine.deadline().filter(|due| *due < end) {
            self.machine.advance(due);
        }
        self.now += BLOCK;
    }

    /// A reading of `source`, locked, as it is now.
    pub(crate) fn reading(&self, source: &Source) -> SourceEvent {
        SourceEvent::Timing {
            at: self.instant(),
            reading: Reading::Song {
                beat: Some(Beat::new(source.beat(self.time()))),
                tempo: Some(bpm(source.tempo * source.stated)),
            },
            locked: true,
        }
    }

    /// Steps once with a reading of `source`.
    pub(crate) fn follow(&mut self, source: &Source) -> Commands {
        let reading = self.reading(source);
        self.step(&[reading])
    }

    /// Steps with readings of `source` for `blocks` blocks.
    pub(crate) fn roll(&mut self, source: &Source, blocks: u64) {
        for _ in 0..blocks {
            self.follow(source);
        }
    }

    /// The source's first reading after its Start, at its start position.
    pub(crate) fn start(&mut self, source: &mut Source) -> Commands {
        source.started = self.time();
        let start = SourceEvent::Start {
            at: self.instant(),
            position: Position::Song(Beat::new(source.beat(source.started))),
        };
        let reading = self.reading(source);
        self.step(&[start, reading])
    }

    pub(crate) fn playing(&self) -> bool {
        self.machine
            .transport()
            .at(Frame::new(self.now))
            .position_at(Frame::new(self.now))
            .state
            == PlayState::Playing
    }

    pub(crate) fn beat_at(&self, frame: Frame) -> f64 {
        self.machine
            .transport()
            .at(frame)
            .position_at(frame)
            .beat
            .get()
    }

    /// How far `source` is ahead of the transport at the frame `frame`, in seconds.
    pub(crate) fn behind(&self, source: &Source, frame: Frame) -> f64 {
        let heard = ORIGIN + OUTPUT + frame.get() as f64 / RATE;
        (source.beat(heard) - self.beat_at(frame)) * 60.0 / source.tempo
    }

    /// The position error the follower read at its last step, in seconds.
    pub(crate) fn error(&self) -> f64 {
        self.follower.status().error.unwrap().get()
    }

    /// Steps `source` through `count` corrections and returns the error each one read. The
    /// next step must be a correction's.
    pub(crate) fn corrections(&mut self, source: &Source, count: usize) -> Vec<f64> {
        (0..count)
            .map(|_| {
                self.follow(source);
                let error = self.error();
                self.roll(source, CORRECTION - 1);
                error
            })
            .collect()
    }

    /// Steps until the next step is a correction's, `start` being the block of the Start.
    pub(crate) fn advance_to_correction(&mut self, source: &Source, start: u64) {
        while !(self.now - start).is_multiple_of(CORRECTION * BLOCK) {
            self.follow(source);
        }
    }
}
