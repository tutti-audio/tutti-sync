//! What the app gets back from a `DeviceFollower`, and what of the app's and the follower's
//! commands takes which back.

use tutti_sync_midi::DeviceFollower;
use tutti_sync_midi::tutti_midi1::system::RealTime;
use tutti_sync_midi::tutti_sync::tutti_timeline::{At, Command, PlayState, StopMode};
use tutti_sync_midi::tutti_sync::tutti_units::Beat;

use crate::device::{
    AT_100, AT_150, Rig, frame, map, play, pointer, real_time, region, stop, tempo,
};

fn looped(start: f64, end: f64) -> Command {
    Command::Loop {
        region: region(start, end),
        at: At::NextBlock,
    }
}

/// An app at 100 bpm with a loop of one beat, which follows a device at 150 bpm.
fn from_100_to_150() -> (Rig, DeviceFollower) {
    let mut rig = Rig::new(100.0);
    rig.give(looped(0.0, 1.0));
    rig.render(3);
    let mut follower = rig.follow_clock();
    rig.send_start(40, AT_150);
    rig.run(&mut follower, 60);
    assert!(rig.is_at_150(), "{}", rig.tempo());
    (rig, follower)
}

fn assert_100_and_one_beat_loop(rig: &Rig, follower: &DeviceFollower) {
    assert_eq!(rig.tempo(), 100.0);
    assert_eq!(rig.loop_region(), region(0.0, 1.0));
    assert!(follower.is_finished());
}

/// A device that goes on from beat 16: the follower has a seek and a play waiting.
fn about_to_go_on_from_beat_16(rig: &mut Rig) -> DeviceFollower {
    let mut follower = rig.follow_clock();
    rig.send_at(0, pointer(64));
    rig.send_at(0, real_time(RealTime::Continue));
    rig.send_at(0, real_time(RealTime::TimingClock));
    rig.block = 3;
    rig.poll(&mut follower);
    follower
}

/// A follower whose device has played and then stopped, with the stop still waiting.
fn about_to_stop(rig: &mut Rig) -> DeviceFollower {
    let mut follower = rig.follow_clock();
    rig.send_start(40, AT_100);
    rig.run(&mut follower, 50);
    assert_eq!(rig.state(), PlayState::Playing);
    rig.send_at(rig.now().as_micros(), real_time(RealTime::Stop));
    rig.poll(&mut follower);
    follower
}

#[test]
fn a_new_configuration_keeps_the_tempo_and_loop_of_the_app() {
    let (mut rig, mut follower) = from_100_to_150();
    rig.set_config(&mut follower);
    rig.run(&mut follower, 3);
    rig.end(&mut follower);
    rig.run(&mut follower, 3);
    assert_100_and_one_beat_loop(&rig, &follower);
}

/// The restore still waits when the next following starts, and is not applied over it.
#[test]
fn a_new_follow_takes_back_what_waits_to_be_given_back() {
    let (mut rig, mut follower) = from_100_to_150();
    rig.end(&mut follower);
    rig.set_config(&mut follower);
    rig.send_start(40, AT_150);
    rig.run(&mut follower, 40);
    assert!(rig.is_at_150(), "{}", rig.tempo());
    rig.end(&mut follower);
    rig.run(&mut follower, 3);
    assert_100_and_one_beat_loop(&rig, &follower);
}

#[test]
fn a_tempo_given_after_the_end_wins_at_the_next_follow() {
    let (mut rig, mut follower) = from_100_to_150();
    rig.end(&mut follower);
    rig.command(&mut follower, tempo(90.0));
    rig.set_config(&mut follower);
    assert_eq!(follower.app_transport().tempo_map, map(90.0));
    rig.end(&mut follower);
    rig.run(&mut follower, 3);
    assert_eq!(rig.tempo(), 90.0);
}

/// What still waits for room is the app's no more once the app has given a newer one.
#[test]
fn a_newer_tempo_and_loop_win_over_those_that_wait_at_the_next_follow() {
    let (mut rig, mut follower) = from_100_to_150();
    rig.fill_the_queue(8.0);
    rig.end(&mut follower);
    // Past beat 8, with no poll: the restore has not been queued.
    rig.render(500);
    rig.command(&mut follower, tempo(90.0));
    rig.command(&mut follower, looped(0.0, 2.0));
    rig.render(3);
    rig.set_config(&mut follower);
    assert_eq!(follower.app_transport().tempo_map, map(90.0));
    assert_eq!(follower.app_transport().loop_region, region(0.0, 2.0));
}

/// The device's start still happens when the configuration changes before it.
#[test]
fn a_new_configuration_keeps_the_moves_of_the_follower() {
    let mut rig = Rig::new(120.0);
    let mut follower = about_to_go_on_from_beat_16(&mut rig);
    rig.set_config(&mut follower);
    rig.render(20);
    assert_eq!(rig.state(), PlayState::Playing);
    assert!(rig.beat() >= 16.0, "{}", rig.beat());
}

/// The restore was queued behind half a second of latency, and the latency is gone when the next
/// following starts.
#[test]
fn a_follow_after_a_latency_drop_takes_back_what_waits() {
    let (mut rig, mut follower) = from_100_to_150();
    rig.latency = 24_000;
    rig.end(&mut follower);
    rig.latency = 480;
    rig.render(5);
    rig.set_config(&mut follower);
    rig.render(3);
    rig.end(&mut follower);
    rig.run(&mut follower, 80);
    assert_100_and_one_beat_loop(&rig, &follower);
}

/// The restore of 100 bpm is too near to be cancelled when 90 bpm is given while following.
#[test]
fn a_tempo_given_while_following_wins_over_an_older_restore() {
    let (mut rig, mut follower) = from_100_to_150();
    rig.latency = 24_000;
    rig.end(&mut follower);
    rig.render(5);
    rig.set_config(&mut follower);
    rig.command(&mut follower, tempo(90.0));
    rig.latency = 480;
    rig.render(5);
    rig.set_config(&mut follower);
    rig.end(&mut follower);
    rig.run(&mut follower, 80);
    assert_eq!(rig.tempo(), 90.0);
}

/// The queue has room for 32 commands. What the app gets back waits for room.
#[test]
fn the_tempo_is_given_back_when_the_queue_has_room() {
    let (mut rig, mut follower) = from_100_to_150();
    // Beat 8 is a few seconds ahead.
    rig.fill_the_queue(8.0);
    rig.render(1);
    rig.end(&mut follower);
    rig.run(&mut follower, 3);
    assert!(rig.is_at_150(), "{}", rig.tempo());
    assert!(!follower.is_finished());
    rig.run(&mut follower, 500);
    assert_100_and_one_beat_loop(&rig, &follower);
}

#[test]
fn a_new_follow_keeps_what_could_not_be_given_back_yet() {
    let (mut rig, mut follower) = from_100_to_150();
    rig.fill_the_queue(8.0);
    rig.end(&mut follower);
    rig.set_config(&mut follower);
    rig.run(&mut follower, 500);
    rig.end(&mut follower);
    rig.run(&mut follower, 3);
    assert_100_and_one_beat_loop(&rig, &follower);
}

/// A stop can take back more than it takes room for. A tempo that the app gives into that room is
/// not undone by the one that waits to be given back.
#[test]
fn a_tempo_of_the_app_wins_over_the_one_that_waits_for_room() {
    let mut rig = Rig::new(100.0);
    let mut follower = about_to_go_on_from_beat_16(&mut rig);
    rig.fill_the_queue(1_000.0);
    rig.end(&mut follower);
    rig.command(&mut follower, stop());
    rig.command(&mut follower, tempo(90.0));
    rig.run(&mut follower, 20);
    assert_eq!(rig.tempo(), 90.0);
}

/// Nothing ends while the song stands, so there is nothing to try again and nothing to poll for.
#[test]
fn an_ended_follower_with_a_full_queue_waits_for_no_instant() {
    let (mut rig, mut follower) = from_100_to_150();
    rig.command(&mut follower, stop());
    rig.render(3);
    rig.fill_the_queue(1_000.0);
    rig.end(&mut follower);
    rig.run(&mut follower, 20);
    assert!(!follower.is_finished());
    assert_eq!(follower.deadline(rig.now()), None);
}

/// Of two tempos the app gave, the one given last is the app's, also while the other one still
/// waits for its beat.
#[test]
fn the_tempo_given_last_is_given_back() {
    let later = At::Beat(Beat::new(16.0));
    for (first, second, expected) in [
        ((60.0, later), (90.0, At::NextBlock), 90.0),
        ((90.0, At::NextBlock), (60.0, later), 60.0),
    ] {
        for is_rendered_between in [true, false] {
            let mut rig = Rig::new(120.0);
            for (tempo, at) in [first, second] {
                rig.give(Command::Tempo {
                    map: map(tempo),
                    at,
                });
            }
            if is_rendered_between {
                rig.render(5);
            }
            let mut follower = rig.follow_clock();
            rig.end(&mut follower);
            rig.run(&mut follower, 10);
            assert_eq!(rig.tempo(), expected, "{is_rendered_between}");
        }
    }
}

#[test]
fn the_loop_given_last_is_given_back() {
    let later = At::Beat(Beat::new(16.0));
    for (first, second, expected) in [
        ((region(0.0, 1.0), later), (None, At::NextBlock), None),
        (
            (None, At::NextBlock),
            (region(0.0, 1.0), later),
            region(0.0, 1.0),
        ),
    ] {
        let mut rig = Rig::new(120.0);
        rig.give(play());
        for (region, at) in [first, second] {
            rig.give(Command::Loop { region, at });
        }
        rig.render(5);
        let mut follower = rig.follow_clock();
        rig.end(&mut follower);
        rig.run(&mut follower, 10);
        assert_eq!(rig.loop_region(), expected);
    }
}

/// A tempo given first, for a beat that has passed, is in force, and so it is the app's.
#[test]
fn a_tempo_that_took_effect_at_its_beat_is_given_back() {
    let mut rig = Rig::new(120.0);
    rig.give(Command::Tempo {
        map: map(60.0),
        at: At::Beat(Beat::new(0.5)),
    });
    rig.give(tempo(90.0));
    rig.give(play());
    rig.render(100);
    assert_eq!(rig.tempo(), 60.0);
    let mut follower = rig.follow_clock();
    rig.end(&mut follower);
    rig.run(&mut follower, 10);
    assert_eq!(rig.tempo(), 60.0);
}

/// Nothing is rendered in between, so the tempo that the follower queued from the clocks is for a
/// later frame than what the app gives after the end.
#[test]
fn a_tempo_given_after_an_end_during_the_start_stays() {
    let mut rig = Rig::new(120.0);
    let mut follower = rig.follow_clock();
    rig.send_start(40, AT_150);
    rig.block = 40;
    assert!(rig.poll(&mut follower).has_changed);
    rig.end(&mut follower);
    rig.give(tempo(90.0));
    rig.run(&mut follower, 20);
    assert_eq!(rig.tempo(), 90.0);
}

#[test]
fn a_play_of_the_app_takes_back_a_stop_of_the_follower() {
    // A frame that is rendered already means the next block too.
    for at in [At::NextBlock, At::Frame(frame(0))] {
        let mut rig = Rig::new(120.0);
        let mut follower = about_to_stop(&mut rig);
        rig.end(&mut follower);
        rig.command(&mut follower, Command::Play { at });
        rig.run(&mut follower, 20);
        assert_eq!(rig.state(), PlayState::Playing);
    }
}

#[test]
fn a_stop_of_the_app_takes_back_a_play_of_the_follower() {
    for is_ended in [true, false] {
        let mut rig = Rig::new(120.0);
        let mut follower = about_to_go_on_from_beat_16(&mut rig);
        if is_ended {
            rig.end(&mut follower);
        }
        rig.command(
            &mut follower,
            Command::Stop {
                at: At::NextBlock,
                mode: StopMode::Stop,
            },
        );
        rig.render(20);
        assert_eq!(rig.state(), PlayState::Stopped, "{is_ended}");
        assert!(rig.beat() < 16.0, "{}", rig.beat());
    }
}

#[test]
fn a_seek_of_the_app_takes_back_a_seek_of_the_follower() {
    let mut rig = Rig::new(120.0);
    let mut follower = about_to_go_on_from_beat_16(&mut rig);
    rig.end(&mut follower);
    rig.command(
        &mut follower,
        Command::Seek {
            to: Beat::new(8.0),
            at: At::NextBlock,
        },
    );
    rig.render(20);
    assert!(rig.beat() < 16.0, "{}", rig.beat());
    assert_eq!(rig.state(), PlayState::Playing);
}

/// A stop for a later beat comes after what the follower has waiting, which it needs to get there.
#[test]
fn a_later_stop_of_the_app_takes_nothing_back() {
    let mut rig = Rig::new(120.0);
    let mut follower = about_to_go_on_from_beat_16(&mut rig);
    rig.end(&mut follower);
    let at = At::Beat(Beat::new(16.5));
    let later = Command::Stop {
        at,
        mode: StopMode::Pause,
    };
    rig.command(&mut follower, later);
    rig.render(100);
    assert_eq!(rig.state(), PlayState::Stopped);
    assert!(rig.beat() >= 16.0, "{}", rig.beat());
}

#[test]
fn a_stop_takes_the_room_of_what_it_takes_back() {
    let mut rig = Rig::new(120.0);
    let mut follower = rig.follow_clock();
    // A start from beat 0, where the transport is: the follower queues a play only.
    rig.send_start(1, AT_100);
    rig.poll(&mut follower);
    rig.fill_the_queue(1_000.0);
    rig.command(&mut follower, stop());
}

/// An app at 30 bpm with a loop that is long enough at that tempo and at no tempo of the device:
/// 960 frames at 30 bpm and 192 at 150, with blocks of 480. Then it follows a device at 150.
fn from_a_short_loop() -> (Rig, DeviceFollower) {
    let mut rig = Rig::new(30.0);
    rig.give(looped(1_000.0, 1_000.01));
    rig.render(3);
    let mut follower = rig.follow_clock();
    rig.send_start(40, AT_150);
    rig.run(&mut follower, 60);
    assert!(rig.is_at_150(), "{}", rig.tempo());
    (rig, follower)
}

#[test]
fn a_loop_too_short_for_the_device_is_given_back_after_the_tempo() {
    let (mut rig, mut follower) = from_a_short_loop();
    rig.end(&mut follower);
    assert!(!follower.is_finished());
    rig.run(&mut follower, 5);
    assert_eq!(rig.tempo(), 30.0);
    assert_eq!(rig.loop_region(), region(1_000.0, 1_000.01));
    assert!(follower.is_finished());
    assert_eq!(rig.refused, []);
}

/// The loop that waits for the tempo does not undo what the app gives meanwhile.
#[test]
fn a_loop_of_the_app_wins_over_the_one_that_waits() {
    let (mut rig, mut follower) = from_a_short_loop();
    rig.end(&mut follower);
    rig.command(
        &mut follower,
        Command::Loop {
            region: None,
            at: At::NextBlock,
        },
    );
    rig.run(&mut follower, 30);
    assert_eq!(rig.loop_region(), None);
    assert!(follower.is_finished());
}

/// A loop that the app gave while following can be too short at its own tempo: 384 frames at 300
/// bpm. It is refused for good once that tempo is back, and told once.
#[test]
fn a_loop_too_short_for_the_app_is_refused_once() {
    let mut rig = Rig::new(300.0);
    rig.give(play());
    rig.render(3);
    let mut follower = rig.follow_clock();
    rig.send_start(40, AT_150);
    rig.run(&mut follower, 60);
    rig.command(&mut follower, looped(1_000.0, 1_000.04));
    rig.end(&mut follower);
    rig.run(&mut follower, 30);
    assert_eq!(rig.tempo(), 300.0);
    assert_eq!(rig.refused, [looped(1_000.0, 1_000.04)]);
    assert_eq!(rig.loop_region(), None);
    assert!(follower.is_finished());
}
