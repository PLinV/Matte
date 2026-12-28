//! The message types every Matte process agrees on.
//!
//! One module per service; all of them are re-exported here, so every
//! type is `matte_ipc::<Type>` whichever service it belongs to.

mod audio;
mod bridge;
mod bluetooth;
mod cec;
mod devd;
mod init;
mod input;
mod net;
mod player;

pub use audio::*;
pub use bridge::*;
pub use bluetooth::*;
pub use cec::*;
pub use devd::*;
pub use init::*;
pub use input::*;
pub use net::*;
pub use player::*;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn action_names_round_trip() {
        for a in Action::ALL {
            assert_eq!(Action::from_name(a.name()), Some(a));
            let json = serde_json::to_string(&a).unwrap();
            assert_eq!(json, format!("\"{}\"", a.name()));
        }
    }

    #[test]
    fn wire_format_is_tagged() {
        let json = serde_json::to_string(&PlayerCommand::Seek { position_ms: 5 }).unwrap();
        assert_eq!(json, r#"{"type":"seek","position_ms":5}"#);
    }

    #[test]
    fn open_takes_a_container_or_a_custom_input() {
        let c = PlayerCommand::Open {
            input: PlayerInput::container("https://x/a.mkv", vec![("A".into(), "b".into())]),
            start_ms: 0,
            title: 0,
            muted: false,
        };
        let json = serde_json::to_string(&c).unwrap();
        assert_eq!(
            json,
            r#"{"type":"open","input":{"kind":"container","uri":"https://x/a.mkv","headers":[["A","b"]]}}"#
        );
        assert!(matches!(
            serde_json::from_str::<PlayerCommand>(&json).unwrap(),
            PlayerCommand::Open { start_ms: 0, .. }
        ));
        // The tracks to start with are only there when chosen, and an Open
        // from before them reads as nothing chosen.
        let chosen = PlayerInput::container("/a.mkv", vec![]).starting_with(StartTracks {
            audio_stream: Some(2),
            subtitle: crate::app::SubtitleChoice::Stream(3),
        });
        let json = serde_json::to_string(&chosen).unwrap();
        assert!(
            json.contains(r#""start":{"audio_stream":2,"subtitle":{"stream":3}}"#),
            "{json}"
        );
        let back: PlayerInput = serde_json::from_str(&json).unwrap();
        assert_eq!(back, chosen);
        assert_eq!(back.start().audio_stream, Some(2));
        let old: PlayerInput =
            serde_json::from_str(r#"{"kind":"container","uri":"/a.mkv"}"#).unwrap();
        assert!(old.start().is_default());
        assert!(!serde_json::to_string(&old).unwrap().contains("start"));
        // The title's id goes there and comes back with its events.
        let json = serde_json::to_string(&PlayerCommand::Open {
            input: PlayerInput::container("/a.mkv", vec![]),
            start_ms: 0,
            title: 7,
            muted: false,
        })
        .unwrap();
        assert!(json.ends_with(r#""title":7}"#), "{json}");
        let json = serde_json::to_string(&PlayerCommand::Open {
            input: PlayerInput::live("http://x/live.ts", vec![]),
            start_ms: 0,
            title: 8,
            muted: true,
        })
        .unwrap();
        assert!(json.ends_with(r#""title":8,"muted":true}"#), "{json}");
        let ev: PlayerEvent = serde_json::from_str(
            r#"{"type":"progress","position_ms":1,"duration_ms":2,"paused":true,"title":7}"#,
        )
        .unwrap();
        assert!(matches!(ev, PlayerEvent::Progress { title: 7, .. }));
        let ev: PlayerEvent =
            serde_json::from_str(r#"{"type":"display-plan","plan":{},"title":7}"#).unwrap();
        assert!(matches!(ev, PlayerEvent::DisplayPlan { title: 7, .. }));
        // Everything but the sources' places is optional.
        let json = r#"{"type":"open","start_ms":5,"input":{"kind":"custom","video":{"uri":"/v.hevc","format":"hevc","frame_rate":[24000,1001]},
            "audio":[{"source":{"uri":"/a.ac3","offset_ms":-40},"language":"eng","default":true}],
            "subtitles":[{"source":{"uri":"/a.srt"},"audio":[0]}]}}"#;
        let PlayerCommand::Open {
            input: PlayerInput::Custom(c),
            start_ms: 5,
            ..
        } = serde_json::from_str(json).unwrap()
        else {
            panic!()
        };
        assert_eq!(
            c.video.as_ref().and_then(|v| v.frame_rate),
            Some((24000, 1001))
        );
        assert_eq!(
            (c.audio[0].source.offset_ms, c.audio[0].default),
            (-40, true)
        );
        assert_eq!(
            (c.subtitles[0].audio.clone(), c.subtitles[0].forced),
            (vec![0], false)
        );
        assert_eq!(PlayerInput::Custom(c).uri(), "/v.hevc");
        let set: PlayerCommand =
            serde_json::from_str(r#"{"type":"set-subtitles","subtitles":[]}"#).unwrap();
        assert!(matches!(set, PlayerCommand::SetSubtitles { .. }));
    }

    #[test]
    fn live_custom_audio_is_opt_in() {
        let normal: PlayerInput = serde_json::from_str(r#"{"kind":"custom","audio":[]}"#).unwrap();
        let PlayerInput::Custom(normal) = normal else {
            panic!()
        };
        assert!(!normal.live);

        let live: PlayerInput =
            serde_json::from_str(r#"{"kind":"custom","live":true,"audio":[]}"#).unwrap();
        let PlayerInput::Custom(live) = live else {
            panic!()
        };
        assert!(live.live);
        assert!(!serde_json::to_string(&normal).unwrap().contains("\"live\""));
    }

    #[test]
    fn display_caps_defaults_plane_fields() {
        let legacy = r#"{
            "offered":[],
            "current":{"width":1920,"height":1080,"refresh":60.0},
            "vrr":null,
            "tv_vrr":false,
            "gpu_vrr":false,
            "hdr_pq":false,
            "hdr_hlg":false
        }"#;
        let caps: DisplayCaps = serde_json::from_str(legacy).unwrap();
        assert_eq!(caps.card_node, None);
        assert!(caps.plane_formats.is_empty());

        let with_planes = DisplayCaps {
            card_node: Some("/dev/dri/card2".into()),
            plane_formats: vec![u32::from_le_bytes(*b"YU12"), u32::from_le_bytes(*b"S010")],
            ..caps
        };
        let round: DisplayCaps =
            serde_json::from_str(&serde_json::to_string(&with_planes).unwrap()).unwrap();
        assert_eq!(round, with_planes);
    }
}
