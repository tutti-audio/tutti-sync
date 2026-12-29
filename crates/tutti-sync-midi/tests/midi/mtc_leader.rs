//! A leader's MIDI Time Code, with the jitter of an input, through the reader and the follower
//! into a real `Machine`, against the leader's own place in closed form.

use crate::random::Random;
use tutti_sync_midi::MtcReader;
use tutti_sync_midi::TIME_CODE_FOLLOW;
use tutti_sync_midi::tutti_sync::tutti_timeline::tutti_music::MeterMap;
use tutti_sync_midi::tutti_sync::tutti_timeline::tutti_tempo::TempoMap;
use tutti_sync_midi::tutti_sync::tutti_timeline::{Command, Machine, Playback, Transport};
use tutti_sync_midi::tutti_sync::tutti_units::{Bpm, Frame, SampleRate, Samples};
use tutti_sync_midi::tutti_sync::{Follower, Following, Heard, Reading, SourceEvent};
use tutti_sync_midi::tutti_ump::Instant;
use tutti_sync_midi::tutti_universal_sysex::mtc::{Rate, TimeCode};

const RATE: f64 = 48_000.0;
/// The block and the graph's latency: 10 ms.
const BLOCK: u64 = 480;
/// The input's time of frame 0.
const ORIGIN: f64 = 10.0;
/// How long after it is rendered a frame is heard.
const OUTPUT: f64 = 0.02;
/// The leader's first Quarter Frame, from the input's time of frame 0.
const START: f64 = 0.5;
/// How long the leader plays before it goes silent.
const PLAYS: f64 = 20.0;
/// The time code it starts at, in seconds.
const FROM: f64 = 10.0;
/// The deviation of an arrival over USB, as in the clock's test.
const JITTER: f64 = 0.5e-3;
/// The cycles of a source read from VITC, in frames: a mean of one and a half.
const VITC: [u64; 6] = [2, 1, 2, 2, 0, 2];

#[derive(Clone, Copy)]
struct Leader {
    rate: Rate,
    fps: f64,
    speed: f64,
    jitter: f64,
    vitc: bool,
}

impl Leader {
    fn new(rate: Rate, speed: f64, jitter: f64) -> Self {
        let fps = match rate {
            Rate::Fps24 => 24.0,
            _ => 30.0,
        };
        Self {
            rate,
            fps,
            speed,
            jitter,
            vitc: false,
        }
    }

    /// The spacing of its Quarter Frames. A VITC reader sends them at the frame rate
    /// whatever the tape does.
    fn spacing(&self) -> f64 {
        let speed = if self.vitc { 1.0 } else { self.speed };
        1.0 / (4.0 * self.fps * speed)
    }

    /// The label of its cycle number `cycle`, in frames from midnight.
    fn label(&self, cycle: u64) -> u64 {
        let from = (FROM * self.fps) as u64;
        if self.vitc {
            from + (0..cycle).map(|n| VITC[(n % 6) as usize]).sum::<u64>()
        } else {
            from + 2 * cycle
        }
    }

    /// Its time code, in seconds, `time` seconds after its first Quarter Frame. A VITC
    /// source's labels are a quarter frame ahead of the line through them, on average.
    fn time(&self, time: f64) -> f64 {
        let ahead = if self.vitc { 0.25 / self.fps } else { 0.0 };
        FROM + ahead + self.speed * time
    }
}

/// What the transport did from five seconds on.
#[derive(Debug, Default)]
struct Measured {
    /// The furthest it was from the leader, in seconds.
    error: f64,
    /// Its mean distance behind the leader, in seconds.
    mean: f64,
    /// The largest correction to the speed the reader gave.
    trim: f64,
}

fn follow(leader: Leader) -> Measured {
    let map = TempoMap::constant(Bpm::new(120.0).unwrap());
    let transport = Transport::new(
        map,
        MeterMap::default(),
        SampleRate::HZ_48000,
        Samples::new(BLOCK as usize),
    );
    let mut machine = Machine::new(transport);
    let mut reader = MtcReader::new(crate::mtc::labels(0, 0, 0, 0));
    let mut follower = Follower::new(TIME_CODE_FOLLOW);
    let mut given = Vec::new();
    let instant = |time: f64| Instant::from_micros((time * 1e6).round() as u64);

    let mut random = Random::new();
    let pieces = (PLAYS / leader.spacing()) as u64;
    let messages = (0..pieces).map(|n| {
        let time = TimeCode::from_frame_count(leader.label(n / 8), leader.rate);
        let piece = time.quarter_frames().frames()[(n % 8) as usize];
        let sent = n as f64 * leader.spacing() + random.jitter(leader.jitter);
        (ORIGIN + START + sent, piece)
    });
    let mut messages = messages.peekable();

    let mut measured = Measured::default();
    let (mut speed, mut compared, mut latest) = (1.0, 0_u32, 0.0);
    for block in 0..((START + PLAYS + 1.0) * RATE) as u64 / BLOCK {
        let now = Frame::new(block * BLOCK);
        let time = ORIGIN + now.get() as f64 / RATE;
        let since = time + OUTPUT - ORIGIN - START;
        let mut events = Vec::new();
        while let Some(&(arrival, piece)) = messages.peek()
            && arrival <= time
        {
            messages.next();
            events.extend(reader.receive_quarter_frame(piece, instant(arrival)));
        }
        events.extend(reader.on_timeout(instant(time)));
        for event in events {
            if let SourceEvent::Timing {
                reading: Reading::Time {
                    time, speed: read, ..
                },
                ..
            } = event
            {
                speed = read.map_or(speed, |read| read.get());
                latest = time.map_or(latest, |time| time.get());
            }
            follower.source(event);
        }
        let heard = Heard {
            frame: now,
            at: instant(time + OUTPUT),
        };
        let waiting = given
            .iter()
            .filter_map(|&id| machine.command_frame(id))
            .max();
        let commands = follower.step(
            machine.transport(),
            heard,
            now,
            Samples::new(BLOCK as usize),
            waiting,
        );
        for command in commands {
            if let Command::Tempo { map, .. } = &command
                && (5.0..PLAYS).contains(&since)
            {
                // The last point is the tempo from the playhead on.
                let raised = map.points().last().unwrap().tempo.get() / 120.0;
                measured.trim = measured.trim.max((raised / speed - 1.0).abs());
            }
            given.push(machine.command(command, now).unwrap().id);
        }
        let end = Frame::new(now.get() + BLOCK);
        while let Some(due) = machine.deadline().filter(|due| *due < end) {
            machine.advance(due);
        }
        // The frame being rendered, against the leader when it is heard.
        if (5.0..PLAYS).contains(&since) {
            let song = machine.transport().at(now).position_at(now).beat.get() / 2.0;
            let behind = (leader.time(since) - song) / leader.speed;
            measured.error = measured.error.max(behind.abs());
            measured.mean += behind;
            compared += 1;
        }
    }
    measured.mean /= f64::from(compared);

    // Silent since: the freewheel stopped it and took it back to the last time it was told.
    assert!(compared > 1000, "{compared}");
    // At lock a VITC source away from its own speed is read at it, until the labels have
    // shown their mean: the transport moves to it once.
    assert!(follower.status().slips <= u64::from(leader.vitc));
    assert_eq!(follower.status().following, Following::Armed);
    let Playback::Stopped { beat } = machine.transport().playback() else {
        panic!("the transport rolls");
    };
    assert!(
        (beat.get() - 2.0 * latest).abs() < 1e-6,
        "{beat:?} {latest}"
    );
    assert!((latest - leader.time(PLAYS)).abs() < 0.05, "{latest}");
    measured
}

/// The reader measures the speed, so a leader off its rate leaves no offset. What is left is
/// the arrivals' jitter, 0.87 ms at most, through the reader's loop and the transport's
/// corrections: the transport is within 1 ms, and on average within 0.1 ms.
#[test]
fn a_leaders_time_code_is_followed_at_24_and_30_frames() {
    for rate in [Rate::Fps24, Rate::Fps30] {
        for speed in [1.0, 0.99] {
            let clean = follow(Leader::new(rate, speed, 0.0));
            assert!(clean.error < 1e-4, "{rate:?} {speed} {clean:?}");
            assert!(clean.trim < 2e-4, "{rate:?} {speed} {clean:?}");

            let usb = follow(Leader::new(rate, speed, JITTER));
            assert!(usb.error < 1e-3, "{rate:?} {speed} {usb:?}");
            assert!(usb.mean.abs() < 1e-4, "{rate:?} {speed} {usb:?}");
            assert!(usb.trim < 1e-3, "{rate:?} {speed} {usb:?}");
        }
    }
}

/// VITC steps at three quarters of speed: the position stays on the mean of the labels, and
/// the trim does not see the steps.
#[test]
fn a_leader_read_from_vitc_is_followed_at_its_mean() {
    for rate in [Rate::Fps24, Rate::Fps30] {
        let mut leader = Leader::new(rate, 0.75, JITTER);
        leader.vitc = true;
        let vitc = follow(leader);
        assert!(vitc.error < 1e-3, "{rate:?} {vitc:?}");
        assert!(vitc.trim < 1e-3, "{rate:?} {vitc:?}");
    }
}
