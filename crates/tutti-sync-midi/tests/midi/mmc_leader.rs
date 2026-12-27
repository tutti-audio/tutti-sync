//! What a follower asks of its source, as Machine Control. The bytes are RP-013's: the command
//! codes of its examples, and the Standard Time Code of p. 7.

use tutti_sync_midi::tutti_sync::tutti_timeline::tutti_music::MeterMap;
use tutti_sync_midi::tutti_sync::tutti_timeline::tutti_tempo::TempoMap;
use tutti_sync_midi::tutti_sync::tutti_timeline::{Machine, Transport};
use tutti_sync_midi::tutti_sync::tutti_ump::{Instant, sysex7};
use tutti_sync_midi::tutti_sync::tutti_units::{
    Beat, Bpm, Frame, PlaybackRate, SampleRate, Samples, Seconds,
};
use tutti_sync_midi::tutti_sync::{
    Ask, FollowSettings, Follower, Heard, Intent, Position, Reading, SourceEvent,
};
use tutti_sync_midi::tutti_universal_sysex::mtc::{Labels, Rate};
use tutti_sync_midi::tutti_universal_sysex::{DeviceId, read};
use tutti_sync_midi::{MmcReader, MmcRequest, mmc_commands};

use crate::mtc::labels;

const BLOCK: usize = 480;

/// An app at 120 bpm: beat `n` is `n / 2` seconds in.
fn app() -> Transport {
    Transport::new(
        TempoMap::constant(Bpm::new(120.0).unwrap()),
        MeterMap::default(),
        SampleRate::HZ_48000,
        Samples::new(BLOCK),
    )
}

/// What a device `01` reads from what `ask` is sent as, at the origin it was sent from.
fn sent(ask: Ask, transport: &Transport, origin: Labels, rate: Rate) -> Vec<u8> {
    let follower = Follower::new(FollowSettings::TIME_CODE);
    let commands = mmc_commands(ask, &follower, transport, origin, rate);
    framed(
        commands
            .payload(DeviceId::new(1).unwrap().into())
            .as_bytes(),
    )
}

/// A payload as it goes on the wire.
fn framed(payload: &[u8]) -> Vec<u8> {
    let mut bytes = vec![0xF0];
    bytes.extend_from_slice(payload);
    bytes.push(0xF7);
    bytes
}

#[test]
fn play_is_deferred_play_and_stop_is_stop() {
    let transport = app();
    let midnight = labels(0, 0, 0, 0);
    assert_eq!(
        sent(Ask::Play, &transport, midnight, Rate::Fps25),
        [0xF0, 0x7F, 0x01, 0x06, 0x03, 0xF7]
    );
    assert_eq!(
        sent(Ask::Stop, &transport, midnight, Rate::Fps25),
        [0xF0, 0x7F, 0x01, 0x06, 0x01, 0xF7]
    );
}

/// The time code is the origin plus the beat's time, at the rate asked for, with subframes.
#[test]
fn a_locate_states_the_time_code_of_the_beat() {
    let transport = app();
    let locate = |beat: f64, origin: Labels, rate: Rate| {
        sent(Ask::Locate(Beat::new(beat)), &transport, origin, rate)
    };
    let target = |time: [u8; 5]| {
        let mut payload = vec![0x7F, 0x01, 0x06, 0x44, 0x06, 0x01];
        payload.extend(time);
        framed(&payload)
    };
    // 2.05 s after 01:00:00:00 at 25: one frame and a quarter past the second second.
    assert_eq!(
        locate(4.1, labels(1, 0, 0, 0), Rate::Fps25),
        target([0x21, 0x00, 0x02, 0x01, 0x19])
    );
    // Past midnight.
    assert_eq!(
        locate(4.0, labels(23, 59, 59, 0), Rate::Fps30),
        target([0x60, 0x00, 0x01, 0x00, 0x00])
    );
    // A second before beat 0, from midnight.
    assert_eq!(
        locate(-2.0, labels(0, 0, 0, 0), Rate::Fps30),
        target([0x77, 0x3B, 0x3B, 0x00, 0x00])
    );
    // 600 s are 17 982.018 drop frames: ten minutes and 2 hundredths.
    assert_eq!(
        locate(1200.0, labels(0, 0, 0, 0), Rate::Fps30DropFrame),
        target([0x40, 0x0A, 0x00, 0x00, 0x02])
    );
    // 2 s after the origin, to the nearest hundredth, is where the reader puts it.
    let mut reader = MmcReader::new(DeviceId::new(1).unwrap(), labels(1, 0, 0, 0));
    let bytes = locate(4.0, labels(1, 0, 0, 0), Rate::Fps24);
    let message = read(sysex7::Message::try_from(&bytes[..]).unwrap());
    // A finished locate enters PAUSE (RP-013 p.29 note 4).
    let asked = [MmcRequest::Locate(Seconds::new(2.0)), MmcRequest::Pause];
    assert!(reader.receive(&message).eq(asked));
}

/// While following a source at one and a half times its speed the published map runs at it, and
/// the time code asked of the source is from the app's own.
#[test]
fn a_locate_is_from_the_app_s_map_not_the_published_one() {
    let mut machine = Machine::new(app());
    let mut follower = Follower::new(FollowSettings::TIME_CODE);
    for block in 0..100u64 {
        let now = Frame::new(block * BLOCK as u64);
        let seconds = block as f64 * 0.01;
        let at = Instant::from_micros(block * 10_000);
        let time = Seconds::new(1.5 * seconds);
        if block == 0 {
            follower.source(SourceEvent::Start {
                at,
                position: Position::Time(time),
            });
        }
        follower.source(SourceEvent::Timing {
            at,
            reading: Reading::Time {
                time: Some(time),
                speed: PlaybackRate::new(1.5),
            },
            locked: true,
        });
        let heard = Heard { frame: now, at };
        for command in follower.step(machine.transport(), heard, now, Samples::new(BLOCK)) {
            machine.command(command, now).unwrap();
        }
        let end = Frame::new((block + 1) * BLOCK as u64);
        while let Some(due) = machine.deadline().filter(|due| *due < end) {
            machine.advance(due);
        }
    }
    // Beat 4 is 2 s in the app's map, and about 1.33 s in the published one.
    let published = machine.transport().tempo_map().seconds_at(Beat::new(4.0));
    assert!(published.get() < 1.4, "{published:?}");

    let reply = follower.intent(
        Intent::Seek(Beat::new(4.0)),
        machine.transport(),
        Frame::new(48_000),
    );
    let commands = mmc_commands(
        reply.ask.unwrap(),
        &follower,
        machine.transport(),
        labels(1, 0, 0, 0),
        Rate::Fps25,
    );
    assert_eq!(
        commands
            .payload(DeviceId::new(1).unwrap().into())
            .as_bytes(),
        [
            0x7F, 0x01, 0x06, 0x44, 0x06, 0x01, 0x21, 0x00, 0x02, 0x00, 0x00
        ]
    );
}
