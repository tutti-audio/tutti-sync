//! `MtcOut`, the node that sends a transport as MIDI Time Code, through the reader and the
//! follower into a second `Machine`, against the sending transport's place in closed form.
//!
//! The bounds are the format's (RP-004), with arrivals stamped on the frames they are sent on:
//! - A message is sent on the first frame at or after its time, and the reader states a place
//!   only as one arrives, so that place is within one frame of audio of the source's.
//! - A rolling transport is on the source's quarter frame: within half of one.
//! - A source that stops has sent its last Quarter Frame at most a quarter frame before.
//! - A Full Message names a whole frame, the one the source is in.

use tutti_graph_node::testing::NodeRig;
use tutti_graph_node::{Alignment, Arrival, OutputFrame, RenderConfig};
use tutti_nodes_midi::{MtcOut, TransportPublisher};
use tutti_sync_midi::MtcReader;
use tutti_sync_midi::TIME_CODE_FOLLOW;
use tutti_sync_midi::tutti_midi1::system::{Common, Message as System};
use tutti_sync_midi::tutti_sync::tutti_timeline::tutti_music::MeterMap;
use tutti_sync_midi::tutti_sync::tutti_timeline::tutti_tempo::TempoMap;
use tutti_sync_midi::tutti_sync::tutti_timeline::{
    At, Command, Machine, Playback, StopMode, Transport,
};
use tutti_sync_midi::tutti_sync::tutti_units::{Beat, Bpm, Frame, SampleRate, Samples};
use tutti_sync_midi::tutti_sync::{Follower, Heard, Reading, SourceEvent};
use tutti_sync_midi::tutti_ump::{Form, Instant, Message, Ump, sysex7};
use tutti_sync_midi::tutti_universal_sysex::mtc::{self, Labels, Rate, TimeCode};
use tutti_sync_midi::tutti_universal_sysex::universal::{NonRealTime, RealTime};
use tutti_sync_midi::tutti_universal_sysex::{Read, Universal, read, sample_dump};

const RATE: u64 = 48_000;
/// The block of both graphs and the follower's latency: 10 ms.
const BLOCK: u64 = 480;
/// The input's time of frame 0.
const ORIGIN: f64 = 10.0;
/// How long after it is rendered a frame is heard: two blocks.
const OUTPUT: u64 = 2 * BLOCK;
/// One frame of audio, and the microsecond of an input's stamps.
const SAMPLE: f64 = 1.0 / RATE as f64 + 1e-6;
/// Two beats a second on both sides.
const BPM: f64 = 120.0;

/// What the sending transport is told, at a frame that starts a block.
#[derive(Clone, Copy, Debug)]
enum Change {
    Play,
    Stop,
    /// A seek to this second of the song.
    Seek(f64),
}

/// The sending transport in closed form, from the changes made to it.
#[derive(Clone, Copy, Debug, Default)]
struct Place {
    rolling: bool,
    /// The frame of the latest change.
    since: u64,
    /// The second of the song at it.
    from: f64,
}

impl Place {
    fn at(&self, frame: u64) -> f64 {
        let ran = if self.rolling {
            (frame - self.since) as f64 / RATE as f64
        } else {
            0.0
        };
        self.from + ran
    }

    fn change(&mut self, change: Change, frame: u64) {
        self.from = self.at(frame);
        self.since = frame;
        match change {
            Change::Play => self.rolling = true,
            Change::Stop => self.rolling = false,
            Change::Seek(to) => self.from = to,
        }
    }
}

/// The largest distances the follower was from the source, in seconds.
#[derive(Debug, Default)]
struct Measured {
    /// Of a time the reader stated, from the source's at that instant.
    read: f64,
    /// Of the rolling transport.
    rolling: f64,
    /// Of the transport at rest after a stop, and after a locate.
    stopped: f64,
    located: f64,
}

fn machine() -> Machine {
    let map = TempoMap::constant(Bpm::new(BPM).unwrap());
    let max_block = Samples::new(BLOCK as usize);
    Machine::new(Transport::new(
        map,
        MeterMap::default(),
        SampleRate::HZ_48000,
        max_block,
    ))
}

fn instant(frame: u64) -> Instant {
    let time = ORIGIN + frame as f64 / RATE as f64;
    Instant::from_micros((time * 1e6).round() as u64)
}

/// The second of the song a transport is on at `frame`.
fn song(machine: &Machine, frame: u64) -> f64 {
    machine
        .transport()
        .at(Frame::new(frame))
        .position_at(Frame::new(frame))
        .beat
        .get()
        * 60.0
        / BPM
}

/// The reader's side of an input: MIDI Time Code from the packets of a wire.
struct Input {
    reader: MtcReader,
    /// The bytes of the System Exclusive message part way in.
    sysex: Vec<u8>,
}

impl Input {
    fn packet(&mut self, packet: Ump, at: Instant) -> Vec<SourceEvent> {
        match packet.decode().unwrap() {
            Message::System(_, System::Common(Common::QuarterFrame(quarter))) => {
                self.reader.receive_quarter_frame(quarter, at).to_vec()
            }
            Message::SysEx7(_, part) => {
                self.sysex
                    .extend(part.payload().data().map(|byte| byte.get()));
                if !matches!(part.form(), Form::Complete | Form::End) {
                    return Vec::new();
                }
                let payload = sysex7::Payload::try_from(self.sysex.as_slice()).unwrap();
                let events = match read(payload) {
                    Read::Universal(addressed) => match addressed.message {
                        Universal::RealTime(RealTime::MidiTimeCode(mtc::Message::FullMessage(
                            time,
                        ))) => self.reader.receive_full_message(time, at),
                        Universal::NonRealTime(NonRealTime::SampleDump(
                            sample_dump::Message::Handshake(handshake),
                        )) => self.reader.receive_handshake(handshake, at),
                        other => panic!("{other:?}"),
                    },
                    other => panic!("{other:?}"),
                };
                self.sysex.clear();
                events.to_vec()
            }
            other => panic!("{other:?}"),
        }
    }
}

/// Runs an `MtcOut` whose transport takes `changes`, each at a second of the run, for `seconds`,
/// with beat 0 on the time code `origin` at `rate`, and a follower of what it sends.
fn run(rate: Rate, origin: Labels, changes: &[(f64, Change)], seconds: f64) -> Measured {
    let (frames_a, per) = match rate {
        Rate::Fps24 => (24, 1),
        Rate::Fps25 => (25, 1),
        Rate::Fps30 => (30, 1),
        Rate::Fps30DropFrame => (30_000, 1001),
    };
    // The length of a frame of the time code, in seconds.
    let frame = f64::from(per) / f64::from(frames_a);
    let quarter = frame / 4.0;

    let mut leader = TransportPublisher::new(machine().transport().clone());
    let (mut node, readings) = MtcOut::new(&leader, TimeCode::new(rate, origin).unwrap());
    let mut rig = NodeRig::<f32>::prepare(&mut node, RenderConfig::default()).unwrap();
    let [output] = rig.declaration().event_outputs().indices().unwrap();

    let mut follower_side = machine();
    let mut follower = Follower::new(TIME_CODE_FOLLOW);
    let mut given = Vec::new();
    let mut input = Input {
        reader: MtcReader::new(origin),
        sysex: Vec::new(),
    };

    let block_of = |seconds: f64| (seconds * RATE as f64).round() as u64 / BLOCK;
    let changes: Vec<(u64, Change)> = changes
        .iter()
        .map(|&(at, change)| (block_of(at) * BLOCK, change))
        .collect();
    // The source's place from each change on, to compare with what is heard before the next.
    let mut places = vec![(0, Place::default())];
    for &(at, change) in &changes {
        let mut place = places.last().unwrap().1;
        place.change(change, at);
        places.push((at, place));
    }
    let place_at = |frame: u64| places.iter().rfind(|(at, _)| *at <= frame).unwrap().1;

    let mut measured = Measured::default();
    let mut wire: Vec<(u64, Ump)> = Vec::new();
    for block in 0..block_of(seconds) {
        let now = block * BLOCK;

        // The follower, with what was sent before this block.
        let mut events = Vec::new();
        for (sent, packet) in wire.drain(..) {
            events.extend(input.packet(packet, instant(sent)));
        }
        events.extend(input.reader.on_timeout(instant(now)));
        for event in events {
            if let SourceEvent::Timing {
                at,
                reading: Reading::Time {
                    time: Some(time), ..
                },
                ..
            } = event
            {
                let sent = ((at.duration_since(instant(0)).as_secs_f64()) * RATE as f64).round();
                let off = (time.get() - place_at(sent as u64).at(sent as u64)).abs();
                measured.read = measured.read.max(off);
            }
            follower.source(event);
        }
        let heard = Heard {
            frame: Frame::new(now),
            at: instant(now + OUTPUT),
        };
        let latency = Samples::new(BLOCK as usize);
        let waiting = given
            .iter()
            .filter_map(|&id| follower_side.command_frame(id))
            .max();
        let transport = follower_side.transport();
        for command in follower.step(transport, heard, Frame::new(now), latency, waiting) {
            given.push(follower_side.command(command, Frame::new(now)).unwrap().id);
        }
        while let Some(due) = follower_side
            .deadline()
            .filter(|due| due.get() < now + BLOCK)
        {
            follower_side.advance(due);
        }

        // The transport on frame `now`, against the source's place when that frame is heard.
        let hears = now + OUTPUT;
        let source = place_at(hears);
        // The change the source's place comes from, which the follower has had time to follow:
        // two cycles of Quarter Frames at most, and four blocks of delivery and lead.
        let since = hears - source.since;
        let followed = since >= (4.0 * frame * RATE as f64) as u64 + 4 * BLOCK + OUTPUT;
        if source.since > 0 && followed {
            let playing = matches!(
                follower_side.transport().at(Frame::new(now)).playback(),
                Playback::Playing { .. }
            );
            assert_eq!(
                playing, source.rolling,
                "{rate:?} at frame {now}: {source:?}"
            );
            let off = (song(&follower_side, now) - source.at(hears)).abs();
            let worst = match (source.rolling, changes.iter().rfind(|(at, _)| *at <= hears)) {
                (true, _) => &mut measured.rolling,
                (false, Some((_, Change::Seek(_)))) => &mut measured.located,
                (false, _) => &mut measured.stopped,
            };
            *worst = worst.max(off);
        }

        // The sending transport and its node.
        for &(at, change) in &changes {
            if at == now {
                let at = At::Frame(Frame::new(at));
                let command = match change {
                    Change::Play => Command::Play { at },
                    Change::Stop => Command::Stop {
                        at,
                        mode: StopMode::Pause,
                    },
                    Change::Seek(to) => Command::Seek {
                        to: Beat::new(to * BPM / 60.0),
                        at,
                    },
                };
                leader.command(command, Frame::new(now)).unwrap();
                leader.advance(Frame::new(now));
            }
        }
        let comes_out = OutputFrame::new(
            Frame::new(now),
            Alignment::new(Samples::new(0)),
            Arrival::new(Samples::ZERO),
        );
        rig.run(Samples::new(BLOCK as usize), comes_out).unwrap();
        let sent = rig
            .event_output(output)
            .events(Samples::new(BLOCK as usize));
        wire.extend(
            sent.iter()
                .map(|event| (now + event.offset.get() as u64, *event.value)),
        );
    }
    assert_eq!(readings.losses().messages.total(), 0);
    assert_eq!(input.reader.counts().discarded_sets.lost, 0);
    assert_eq!(follower.status().slips, 0);

    assert!(measured.read <= SAMPLE, "{rate:?} {measured:?}");
    assert!(measured.rolling <= quarter / 2.0, "{rate:?} {measured:?}");
    assert!(
        measured.stopped <= quarter + SAMPLE,
        "{rate:?} {measured:?}"
    );
    assert!(measured.located <= frame + SAMPLE, "{rate:?} {measured:?}");
    measured
}

/// The changes of a run that plays for `plays` seconds: a stop, a locate while stopped, a play,
/// a locate while playing and a stop. The places located to are within frames, not on them.
fn changes(plays: f64) -> [(f64, Change); 6] {
    let stops = 0.5 + plays;
    [
        (0.5, Change::Play),
        (stops, Change::Stop),
        (stops + 1.0, Change::Seek(20.015)),
        (stops + 2.0, Change::Play),
        (stops + 5.0, Change::Seek(40.015)),
        (stops + 8.0, Change::Stop),
    ]
}

/// Two seconds before the end of `minutes`, in hour 1.
fn before_minute(minutes: u8) -> Labels {
    Labels {
        hours: 1,
        minutes,
        seconds: 58,
        frames: 0,
    }
}

#[test]
fn an_mtc_out_is_followed_at_each_frame_rate_through_a_stop_and_two_locates() {
    for rate in [Rate::Fps24, Rate::Fps25, Rate::Fps30DropFrame, Rate::Fps30] {
        let plays = 6.0;
        run(rate, before_minute(0), &changes(plays), plays + 10.0);
    }
}

/// A minute and more of drop-frame time code, over two minute boundaries, which skip the labels
/// of two frames, and over a tenth minute, which skips none.
#[test]
fn an_mtc_out_is_followed_through_the_minutes_of_drop_frame() {
    let plays = 64.0;
    run(
        Rate::Fps30DropFrame,
        before_minute(0),
        &changes(plays),
        plays + 10.0,
    );
    let plays = 6.0;
    run(
        Rate::Fps30DropFrame,
        before_minute(9),
        &changes(plays),
        plays + 10.0,
    );
}
