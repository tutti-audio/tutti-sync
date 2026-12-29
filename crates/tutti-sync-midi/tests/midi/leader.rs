//! A leader's MIDI Clock, with the jitter of an input, through the reader and the follower into
//! a real `Machine`, against the leader's own position in closed form.
//!
//! The leader starts at 100 bpm, ramps by 1 bpm a second to 110, wraps a loop from beat 40 to
//! beat 16 by Stop, Song Position Pointer and Continue, goes silent for half a second and
//! stops.

use crate::random::Random;
use tutti_sync_midi::ClockReader;
use tutti_sync_midi::MIDI_CLOCK_FOLLOW;
use tutti_sync_midi::tutti_midi1::U14;
use tutti_sync_midi::tutti_midi1::system::{Common, Message, RealTime};
use tutti_sync_midi::tutti_sync::tutti_timeline::tutti_music::MeterMap;
use tutti_sync_midi::tutti_sync::tutti_timeline::tutti_tempo::TempoMap;
use tutti_sync_midi::tutti_sync::tutti_timeline::{Machine, Playback, Transport};
use tutti_sync_midi::tutti_sync::tutti_units::{Bpm, Frame, SampleRate, Samples};
use tutti_sync_midi::tutti_sync::{Follower, Following, Heard};
use tutti_sync_midi::tutti_ump::Instant;

const RATE: f64 = 48_000.0;
/// The block and the graph's latency: 10 ms.
const BLOCK: u64 = 480;
/// The input's time of frame 0.
const ORIGIN: f64 = 10.0;
/// How long after it is rendered a frame is heard.
const OUTPUT: f64 = 0.02;
/// The leader's Start, from the input's time of frame 0.
const START: f64 = 0.5;
/// The times, from the Start: the ramp's ends, the silence's and the stop.
const RAMP: (f64, f64) = (6.0, 16.0);
const SILENCE: (f64, f64) = (28.0, 28.5);
const STOP: f64 = 34.0;
/// The beats the loop wraps from and to.
const WRAP: (f64, f64) = (40.0, 16.0);
/// The deviation of an arrival, in seconds.
const JITTER: f64 = 0.5e-3;

/// The leader's beat `time` seconds after its Start, had it not wrapped.
fn unwrapped(time: f64) -> f64 {
    let ramped = |time: f64| (100.0 * time + time * time / 2.0) / 60.0;
    let (from, to) = RAMP;
    if time < from {
        time * 100.0 / 60.0
    } else if time < to {
        from * 100.0 / 60.0 + ramped(time - from)
    } else {
        from * 100.0 / 60.0 + ramped(to - from) + (time - to) * 110.0 / 60.0
    }
}

/// When the loop wraps: 40 beats are 10 by the ramp, 17.5 over it and 12.5 at 110 bpm.
const WRAPS: f64 = 16.0 + (40.0 - 10.0 - 17.5) * 60.0 / 110.0;

fn beat(time: f64) -> f64 {
    if time < WRAPS {
        unwrapped(time)
    } else {
        WRAP.1 + (time - WRAPS) * 110.0 / 60.0
    }
}

/// When the leader, before the wrap, is on `beat`.
fn time_of(beat: f64) -> f64 {
    let (mut low, mut high) = (0.0, WRAPS);
    for _ in 0..60 {
        let middle = (low + high) / 2.0;
        if unwrapped(middle) < beat {
            low = middle;
        } else {
            high = middle;
        }
    }
    low
}

/// The leader's messages with their arrival times from its Start, and the number of the last
/// clock it sent.
fn messages() -> (Vec<(f64, Message)>, u32) {
    let mut random = Random::new();
    let mut messages = Vec::new();
    let mut send = |time: f64, message: Message| {
        if !(SILENCE.0..SILENCE.1).contains(&time) {
            messages.push((time + random.jitter(JITTER), message));
        }
    };
    let clock = Message::RealTime(RealTime::TimingClock);
    send(-0.002, Message::RealTime(RealTime::Start));
    for number in 0..(WRAP.0 as u32 * 24) {
        send(time_of(f64::from(number) / 24.0), clock);
    }
    send(WRAPS - 0.012, Message::RealTime(RealTime::Stop));
    let pointer = U14::new(WRAP.1 as u16 * 4).unwrap();
    send(
        WRAPS - 0.010,
        Message::Common(Common::SongPositionPointer(pointer)),
    );
    send(WRAPS - 0.008, Message::RealTime(RealTime::Continue));
    let mut last = 0;
    for number in WRAP.1 as u32 * 24.. {
        let time = WRAPS + f64::from(number - WRAP.1 as u32 * 24) / 24.0 * 60.0 / 110.0;
        if time >= STOP - 0.002 {
            break;
        }
        send(time, clock);
        last = number;
    }
    send(STOP, Message::RealTime(RealTime::Stop));
    (messages, last)
}

/// The most the transport may be from the leader, in seconds of song, `time` seconds after its
/// Start, or `None` where a command cannot have taken effect yet.
///
/// - A start is 40 ms late (a reading is that old when its command's frame is heard) and is
///   closed at 2 % and then by the loop of the two gains: under 2 ms after 5 s.
/// - A 1 bpm/s ramp: the stated tempo lags by up to 0.45 s and the transport's tempo holds for
///   250 ms from 40 ms on, a deficit of `(0.45 + 0.04 + 0.125) / 100` that peaks at 2.68 × 0.25
///   of it, 4.1 ms; the position's lag in a 0.5 Hz loop adds 0.84 ms. Its end is the same the
///   other way, gone in 4 s.
/// - A move lands within the jitter of one arrival, 0.87 ms at most, and the start's tempo.
/// - Steady, the position's noise through the 0.5 Hz loop is under 0.1 ms: 2 ms.
fn bound(time: f64) -> Option<f64> {
    let moving = |at: f64| (at - 0.05..at + 0.06).contains(&time);
    if time < 0.06 || moving(WRAPS) || time >= STOP {
        None
    } else if time < 5.0 {
        Some(0.045)
    } else if (RAMP.0..RAMP.1 + 4.0).contains(&time) {
        Some(0.006)
    } else if (WRAPS..WRAPS + 3.0).contains(&time) || (SILENCE.0..SILENCE.1 + 2.0).contains(&time) {
        Some(0.003)
    } else {
        Some(0.002)
    }
}

#[test]
fn a_leaders_clock_is_followed_through_a_ramp_a_wrap_a_silence_and_a_stop() {
    let map = TempoMap::constant(Bpm::new(120.0).unwrap());
    let transport = Transport::new(
        map,
        MeterMap::default(),
        SampleRate::HZ_48000,
        Samples::new(BLOCK as usize),
    );
    let mut machine = Machine::new(transport);
    let mut reader = ClockReader::new();
    let mut follower = Follower::new(MIDI_CLOCK_FOLLOW);
    let mut given = Vec::new();
    let instant = |time: f64| Instant::from_micros((time * 1e6).round() as u64);

    let (messages, last) = messages();
    let mut messages = messages.into_iter().peekable();
    let mut worst: [f64; 2] = [0.0; 2];
    for block in 0..((START + STOP + 1.0) * RATE) as u64 / BLOCK {
        let now = Frame::new(block * BLOCK);
        let time = ORIGIN + now.get() as f64 / RATE;
        while let Some(&(sent, message)) = messages.peek()
            && ORIGIN + START + sent <= time
        {
            messages.next();
            for event in reader.receive(message, instant(ORIGIN + START + sent)) {
                follower.source(event);
            }
        }
        if let Some(event) = reader.on_timeout(instant(time)) {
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
        for command in follower.step(
            machine.transport(),
            heard,
            now,
            Samples::new(BLOCK as usize),
            waiting,
        ) {
            given.push(machine.command(command, now).unwrap().id);
        }
        let end = Frame::new(now.get() + BLOCK);
        while let Some(due) = machine.deadline().filter(|due| *due < end) {
            machine.advance(due);
        }

        // The frame being rendered, against the leader when it is heard.
        let since_start = time + OUTPUT - ORIGIN - START;
        if let Some(bound) = bound(since_start) {
            let position = machine.transport().at(now).position_at(now);
            let error = (beat(since_start) - position.beat.get()) * 60.0 / 110.0;
            assert!(
                error.abs() < bound,
                "{since_start:.3} s after the start: {:.2} ms, at most {} ms",
                error * 1e3,
                bound * 1e3
            );
            if since_start > 5.0 {
                let slot = usize::from(since_start > SILENCE.0);
                worst[slot] = worst[slot].max(error.abs());
            }
        }
    }

    // It compared something: a transport that did not move would leave these at zero.
    assert!(worst.iter().all(|&worst| worst > 1e-5), "{worst:?}");
    assert_eq!(follower.status().slips, 0);
    assert_eq!(follower.status().following, Following::Armed);
    let Playback::Stopped { beat: stopped } = machine.transport().playback() else {
        panic!("the transport rolls");
    };
    // Where the clock after the last would have been.
    assert_eq!(stopped.get(), f64::from(last + 1) / 24.0);
    assert!((stopped.get() - beat(STOP)).abs() < 1.0 / 24.0);
    assert_eq!(reader.counts().ignored_pointers, 0);
}
