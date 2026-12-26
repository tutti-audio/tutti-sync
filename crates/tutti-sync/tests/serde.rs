//! What the `serde` feature saves of how a follower follows: the JSON that pins its names, and
//! what reads back.

#![cfg(feature = "serde")]

use tutti_sync::{FollowSettings, Freewheel};
use tutti_units::Seconds;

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
