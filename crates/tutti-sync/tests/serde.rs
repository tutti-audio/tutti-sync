//! What the `serde` feature saves of how a follower follows and of the app's tempo map and loop:
//! the JSON that pins its names, what reads back, and what is refused.

#![cfg(feature = "serde")]

use tutti_sync::tutti_timeline::LoopRegion;
use tutti_sync::tutti_timeline::tutti_tempo::{TempoMap, TempoPoint};
use tutti_sync::{AppTransport, FollowSettings, Freewheel};
use tutti_units::{Beat, Bpm, Seconds};

#[test]
fn follow_settings_save_by_name_and_read_back() {
    for (settings, json) in [
        (
            FollowSettings {
                offset: Seconds::new(0.5),
                freewheel: Freewheel::For(Seconds::new(2.0)),
            },
            r#"{"offset":0.5,"freewheel":{"For":2.0}}"#,
        ),
        (
            FollowSettings {
                offset: Seconds::new(0.0),
                freewheel: Freewheel::Unlimited,
            },
            r#"{"offset":0.0,"freewheel":"Unlimited"}"#,
        ),
    ] {
        assert_eq!(serde_json::to_string(&settings).unwrap(), json);
        assert_eq!(
            serde_json::from_str::<FollowSettings>(json).unwrap(),
            settings
        );
    }
}

/// There is no default to stand in for a setting left out.
#[test]
fn a_setting_left_out_is_refused() {
    for bad in [r#"{"offset":0.0}"#, r#"{"freewheel":"Unlimited"}"#] {
        let read = serde_json::from_str::<FollowSettings>(bad);
        assert!(read.is_err(), "{bad} reads as {read:?}");
    }
}

/// 100 bpm, 140 bpm from beat 8, and a loop of the four beats from there.
const APP: &str = concat!(
    r#"{"tempo_map":[{"beat":0.0,"tempo":100.0,"transition":"Step"},"#,
    r#"{"beat":8.0,"tempo":140.0,"transition":"Step"}],"#,
    r#""loop_region":[8.0,12.0]}"#,
);

#[test]
fn an_app_transport_saves_its_tempo_map_and_loop_and_reads_back() {
    let bpm = |bpm| Bpm::new(bpm).unwrap();
    let app = AppTransport {
        tempo_map: TempoMap::new([
            TempoPoint::step(Beat::ZERO, bpm(100.0)),
            TempoPoint::step(Beat::new(8.0), bpm(140.0)),
        ])
        .unwrap(),
        loop_region: LoopRegion::new(Beat::new(8.0), Beat::new(12.0)),
    };
    assert_eq!(serde_json::to_string(&app).unwrap(), APP);
    assert_eq!(serde_json::from_str::<AppTransport>(APP).unwrap(), app);
}

/// A tempo of zero, a map that does not start at beat 0 and a loop that ends before it starts.
#[test]
fn an_app_transport_its_constructors_refuse_is_refused() {
    for (good, bad) in [
        (r#""tempo":140.0"#, r#""tempo":0.0"#),
        (r#""beat":0.0"#, r#""beat":1.0"#),
        ("[8.0,12.0]", "[12.0,8.0]"),
    ] {
        assert!(APP.contains(good), "{good}");
        let bad = APP.replace(good, bad);
        let read = serde_json::from_str::<AppTransport>(&bad);
        assert!(read.is_err(), "{bad} reads as {read:?}");
    }
}
