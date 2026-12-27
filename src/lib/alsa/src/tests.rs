use super::*;
use std::path::{Path, PathBuf};

const ELD: &str = "monitor_present\t\t1
eld_valid\t\t1
monitor_name\t\tAVR-X2800H
connection_type\t\tHDMI
sad_count\t\t4
sad0_coding_type\t[0x1] LPCM
sad0_channels\t\t8
sad0_rates\t\t[0x1ee0] 32000 44100 48000 88200 96000 176400 192000
sad0_bits\t\t[0xe0000] 16 20 24
sad1_coding_type\t[0x2] AC-3
sad1_channels\t\t8
sad1_rates\t\t[0xe0] 32000 44100 48000
sad2_coding_type\t[0xa] E-AC-3/DD+ (Dolby Digital Plus)
sad2_channels\t\t8
sad2_rates\t\t[0xc0] 44100 48000
sad3_coding_type\t[0xc] MLP (Dolby TrueHD)
sad3_channels\t\t8
sad3_rates\t\t[0x1480] 48000 96000 192000
";

fn policy() -> AudioPolicy {
    AudioPolicy::load_from(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../policy/audio-formats.toml"),
    )
    .unwrap()
}

#[test]
fn parses_receiver_eld() {
    let c = parse_eld(ELD);
    assert!(c.monitor_present);
    assert_eq!(c.monitor_name, "AVR-X2800H");
    assert_eq!(c.pcm_max_channels, 8);
    assert!(c.pcm_rates.contains(&96000));
    assert_eq!(c.bitstreams, vec!["ac3", "eac3", "truehd"]);
    // Everything it lists, for diagnostics.
    assert_eq!(c.connection, "HDMI");
    let f: Vec<_> = c
        .formats
        .iter()
        .map(|f| (f.name.as_str(), f.channels, f.bits.clone()))
        .collect();
    assert_eq!(
        f,
        vec![
            ("LPCM", 8, vec![16, 20, 24]),
            ("AC-3", 8, vec![]),
            ("E-AC-3", 8, vec![]),
            ("Dolby TrueHD", 8, vec![])
        ]
    );
    assert_eq!(c.formats[3].rates, vec![48000, 96000, 192000]);
}

#[test]
fn reads_an_hda_codec() {
    let text = "Codec: Realtek ALC269VC\nAddress: 0\nNode 0x02 [Audio Output] wcaps 0x41d: Stereo Amp-Out\n  PCM:\n    rates [0x560]: 44100 48000 96000 192000\n    bits [0xe]: 16 20 24\n    formats [0x1]: PCM\nNode 0x03 [Audio Output] wcaps 0x41d: Stereo Amp-Out\n  PCM:\n    rates [0x60]: 44100 48000\n";
    let (name, rates, bits) = parse_hda_codec(text);
    assert_eq!(name.as_deref(), Some("Realtek ALC269VC"));
    assert_eq!(rates, vec![44100, 48000, 96000, 192000]);
    assert_eq!(bits, vec![16, 20, 24]);
}

#[test]
fn passthrough_needs_policy_sink_and_device_settings() {
    let c = parse_eld(ELD);
    let p = policy();
    let auto = AudioDevice::default();
    assert_eq!(
        decide(&p, &c, &auto, "truehd", 8, 48000),
        AudioPath::Passthrough
    );
    // Sink lacks DTS: decode.
    assert_eq!(
        decide(&p, &c, &auto, "dts", 6, 48000),
        AudioPath::Pcm {
            channels: 6,
            rate: 48000
        }
    );
    // TrueHD turned off for this device: decoded, other formats still pass.
    let no_truehd = AudioDevice {
        passthrough_off: vec!["truehd".into()],
        ..Default::default()
    };
    assert_eq!(
        decide(&p, &c, &no_truehd, "truehd", 8, 48000),
        AudioPath::Pcm {
            channels: 8,
            rate: 48000
        }
    );
    assert_eq!(enabled_passthrough(&p, &c, &no_truehd), vec!["ac3", "eac3"]);
    // Decode to PCM: multichannel, no bitstream. Stereo: two channels.
    let pcm = AudioDevice {
        surround: SurroundMode::Pcm,
        ..Default::default()
    };
    assert_eq!(
        decide(&p, &c, &pcm, "ac3", 6, 48000),
        AudioPath::Pcm {
            channels: 6,
            rate: 48000
        }
    );
    let stereo = AudioDevice {
        surround: SurroundMode::Stereo,
        ..Default::default()
    };
    assert_eq!(
        decide(&p, &c, &stereo, "ac3", 6, 48000),
        AudioPath::Pcm {
            channels: 2,
            rate: 48000
        }
    );
    // Unlisted rate resampled to 48k.
    assert_eq!(
        decide(&p, &c, &auto, "aac", 2, 32000),
        AudioPath::Pcm {
            channels: 2,
            rate: 48000
        }
    );
}

#[test]
fn pcm_settings_follow_what_the_device_takes() {
    let c = parse_eld(ELD);
    let p = policy();
    // Rates it takes that the policy allows; 16 and 24 bits (no 20 or
    // 32 setting); up to 7.1.
    assert_eq!(pcm_rate_choices(&p, &c), vec![44100, 48000, 88200, 96000]);
    assert_eq!(pcm_bit_choices(&c), vec![16, 24]);
    assert_eq!(pcm_channel_choices(&p, &c), vec![2, 6, 8]);
    // A fixed rate and 5.1, whatever the content.
    let fixed = AudioDevice {
        surround: SurroundMode::Pcm,
        pcm_rate: 96000,
        pcm_bits: 24,
        pcm_channels: 6,
        ..Default::default()
    };
    assert_eq!(
        decide(&p, &c, &fixed, "flac", 8, 44100),
        AudioPath::Pcm {
            channels: 6,
            rate: 96000
        }
    );
    assert_eq!(fixed_bits(&c, &fixed), Some(24));
    // Values the device doesn't take count as Auto.
    let odd = AudioDevice {
        pcm_rate: 192000,
        pcm_bits: 32,
        pcm_channels: 4,
        ..Default::default()
    };
    assert_eq!(fixed_rate(&p, &c, &odd), None);
    assert_eq!(fixed_bits(&c, &odd), None);
    assert_eq!(max_channels(&p, &c, &odd), 8);
    // Stereo wins over the Channels setting.
    let stereo = AudioDevice {
        surround: SurroundMode::Stereo,
        pcm_channels: 8,
        ..Default::default()
    };
    assert_eq!(max_channels(&p, &c, &stereo), 2);
    // A device that says nothing about sample sizes.
    assert_eq!(pcm_bit_choices(&SinkCaps::default()), vec![16, 24]);
}

#[test]
fn hdmi_sink_identity_comes_from_the_eld() {
    let text = format!("{ELD}manufacture_id\t\t0x4c2d\nproduct_id\t\t0xf71\n");
    let pin = HdmiPin {
        card: 0,
        eld_path: PathBuf::from("eld#0.0"),
        caps: parse_eld(&text),
    };
    assert_eq!(pin.device_id(), "hdmi:4c2d0f71:AVR-X2800H");
}

#[test]
fn headphone_jack_and_speakers() {
    let c = |n: &str, iface, v| (n.to_string(), iface, v);
    let mut controls = vec![
        c("Master Playback Volume", ctl::IFACE_MIXER, false),
        c("Headphone Playback Switch", ctl::IFACE_MIXER, false),
        c("Speaker Playback Switch", ctl::IFACE_MIXER, false),
        c("Headphone Jack", ctl::IFACE_CARD, false),
        c("Speaker Phantom Jack", ctl::IFACE_CARD, true),
        c("Mic Jack", ctl::IFACE_CARD, true),
        c("HDMI/DP,pcm=3 Jack", ctl::IFACE_CARD, true),
    ];
    let outs = analog_from_controls(0, "PCH", &controls);
    let state: Vec<(String, String, bool)> = outs
        .iter()
        .map(|o| (o.device_id(), o.name.clone(), o.connected))
        .collect();
    assert_eq!(
        state,
        vec![
            ("analog:PCH:Headphone".into(), "Headphones".into(), false),
            ("analog:PCH:Speaker".into(), "Speakers".into(), true),
        ]
    );
    // Headset plugged in: the speakers are muted by the codec.
    controls[3].2 = true;
    let outs = analog_from_controls(0, "PCH", &controls);
    assert_eq!(
        outs.iter().map(|o| o.connected).collect::<Vec<_>>(),
        vec![true, false]
    );
}

#[test]
fn analog_without_jack_sensing_and_hdmi_only_cards() {
    let c = |n: &str, iface, v| (n.to_string(), iface, v);
    let line = analog_from_controls(
        1,
        "Intel",
        &[c("Master Playback Volume", ctl::IFACE_MIXER, false)],
    );
    assert_eq!(line.len(), 1);
    assert_eq!(
        (line[0].device_id(), line[0].connected),
        ("analog:Intel:out".to_string(), true)
    );
    // An HDMI-only card has no analog output.
    let hdmi = [
        c("IEC958 Playback Switch", ctl::IFACE_MIXER, false),
        c("HDMI/DP,pcm=3 Jack", ctl::IFACE_CARD, true),
    ];
    assert!(analog_from_controls(0, "HDMI", &hdmi).is_empty());
}

#[test]
fn reads_usb_audio_cards() {
    let dir = std::env::temp_dir().join(format!("matte-alsa-usb-{}", std::process::id()));
    let card = dir.join("card1");
    std::fs::create_dir_all(&card).unwrap();
    std::fs::write(dir.join("cards"), " 0 [PCH            ]: HDA-Intel - HDA Intel PCH\n                      HDA Intel PCH at 0xfe\n 1 [Dock           ]: USB-Audio - WD15 Dock\n                      Dell-WD15-Dock\n").unwrap();
    std::fs::write(card.join("usbid"), "0bda:4014\n").unwrap();
    std::fs::write(
        card.join("stream0"),
        "Dell-WD15-Dock : USB Audio\n\nPlayback:\n  Status: Stop\n  Interface 2\n    Altset 1\n    Format: S24_3LE\n    Channels: 2\n    Rates: 44100, 48000\n\nCapture:\n  Interface 3\n    Channels: 1\n    Rates: 16000\n",
    )
    .unwrap();
    let outs = usb_outputs(&dir);
    assert_eq!(outs.len(), 1);
    assert_eq!(outs[0].device_id(), "usb:0bda:4014:WD15 Dock");
    assert_eq!(outs[0].caps.pcm_max_channels, 2);
    assert_eq!(outs[0].caps.pcm_rates, vec![44100, 48000]);
    assert!(outs[0].caps.bitstreams.is_empty());
    assert_eq!(outs[0].caps.sample_formats, vec!["S24_3LE"]);
    assert_eq!(outs[0].caps.formats[0].bits, vec![24]);
    assert_eq!(
        (outs[0].caps.card.as_str(), outs[0].caps.chip.as_deref()),
        ("WD15 Dock", Some("USB 0bda:4014"))
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// What ASoC's hdmi-codec writes for a TV on a Raspberry Pi 5: no
/// "monitor_present" or "eld_valid" line.
const SOC_ELD: &str = "monitor_name\t\tMi TV
connection_type\t\tHDMI
eld_version\t\t[0x2] CEA-861D or below
manufacture_id\t\t0xa461
product_id\t\t0x30
speakers\t\t[0x1] FL/FR
sad_count\t\t2
sad0_coding_type\t[0x1] LPCM
sad0_channels\t\t2
sad0_rates\t\t[0x1ee0] 32000 44100 48000 88200 96000 176400 192000
sad0_bits\t\t[0xe] 16 20 24
sad1_coding_type\t[0x2] AC-3
sad1_channels\t\t6
sad1_rates\t\t[0xe0] 32000 44100 48000
";

#[test]
fn a_raspberry_pi_tv_is_there_when_its_jack_says_so() {
    let dir = std::env::temp_dir().join(format!("matte-soc-eld-{}", std::process::id()));
    for card in ["card0", "card1"] {
        std::fs::create_dir_all(dir.join(card)).unwrap();
    }
    std::fs::write(dir.join("card0/eld#0"), SOC_ELD).unwrap();
    // The other port still describes the TV that was unplugged from it.
    std::fs::write(dir.join("card1/eld#0"), SOC_ELD).unwrap();
    let pins = hdmi::pins_with(&dir, |card| card == 0);
    // An HD-Audio card says itself: its jack isn't asked.
    std::fs::write(dir.join("card1/eld#0"), ELD).unwrap();
    let hda = hdmi::pins_with(&dir, |_| false);
    std::fs::remove_dir_all(&dir).unwrap();

    assert_eq!(pins.iter().map(|p| p.card).collect::<Vec<_>>(), [0]);
    assert_eq!(pins[0].device_id(), "hdmi:a4610030:Mi TV");
    assert_eq!(pins[0].caps.pcm_max_channels, 2);
    assert_eq!(pins[0].caps.bitstreams, ["ac3"]);
    assert_eq!(hda.iter().map(|p| p.card).collect::<Vec<_>>(), [1]);
}

#[test]
fn hdmi_jacks_name_their_pcm_device() {
    assert_eq!(hdmi::hdmi_jack_pcm("HDMI/DP,pcm=3 Jack"), Some(3));
    assert_eq!(hdmi::hdmi_jack_pcm("HDMI Jack"), Some(0));
    assert_eq!(hdmi::hdmi_jack_pcm("Headphone Jack"), None);
}
