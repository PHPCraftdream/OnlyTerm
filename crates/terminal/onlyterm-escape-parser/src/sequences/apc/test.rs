use super::*;
use k9::assert_equal as assert_eq;

#[test]
fn kitty_payload() {
    assert_eq!(
        KittyImage::parse_apc("Gf=24,s=10,v=20;aGVsbG8=".as_bytes()).unwrap(),
        KittyImage::TransmitData {
            transmit: KittyImageTransmit {
                format: Some(KittyImageFormat::Rgb),
                data: KittyImageData::Direct("aGVsbG8=".to_string()),
                width: Some(10),
                height: Some(20),
                image_id: None,
                image_number: None,
                compression: KittyImageCompression::None,
                more_data_follows: false,
            },
            verbosity: KittyImageVerbosity::Verbose,
        }
    );

    assert_eq!(
        KittyImage::parse_apc("Ga=d,q=2".as_bytes()).unwrap(),
        KittyImage::Delete {
            what: KittyImageDelete::All { delete: false },
            verbosity: KittyImageVerbosity::Quiet
        }
    );

    assert_eq!(
        KittyImage::parse_apc("Ga=f,x=119,y=384,s=17,v=32,i=7257421,X=1,r=1,q=2;AAAA=".as_bytes())
            .unwrap(),
        KittyImage::TransmitFrame {
            transmit: KittyImageTransmit {
                format: None,
                data: KittyImageData::Direct("AAAA=".to_string()),
                width: Some(17),
                height: Some(32),
                image_id: Some(7257421),
                image_number: None,
                compression: KittyImageCompression::None,
                more_data_follows: false,
            },
            verbosity: KittyImageVerbosity::Quiet,
            frame: KittyImageFrame {
                x: Some(119),
                y: Some(384),
                base_frame: None,
                frame_number: Some(1),
                composition_mode: KittyFrameCompositionMode::Overwrite,
                background_pixel: None,
                duration_ms: None,
            },
        }
    );
}

/// The gap of an animation frame is the `z` key of the protocol
/// (<https://sw.kovidgoyal.net/kitty/graphics-protocol/#animation-frame-gap>),
/// which these vectors spell out by hand: that the writer and the reader agree
/// with each other would not show it.
#[test]
fn the_gap_of_an_animation_frame_is_the_z_key() {
    let frame_of = |apc: &str| match KittyImage::parse_apc(apc.as_bytes()).unwrap() {
        KittyImage::TransmitFrame { frame, .. } => frame,
        other => panic!("expected a frame, got {other:?}"),
    };

    assert_eq!(
        frame_of("Ga=f,i=7,r=1,s=2,v=2,z=100;AAAA=").duration_ms,
        Some(100)
    );
    assert_eq!(frame_of("Ga=f,i=7,r=1,s=2,v=2,z=0;AAAA=").duration_ms, None);
    assert_eq!(frame_of("Ga=f,i=7,r=1,s=2,v=2;AAAA=").duration_ms, None);
    // An upper-case Z is no key of a frame.
    assert_eq!(
        frame_of("Ga=f,i=7,r=1,s=2,v=2,Z=100;AAAA=").duration_ms,
        None
    );

    let written = format!(
        "{}",
        KittyImage::parse_apc(b"Ga=f,i=7,r=1,s=2,v=2,z=100;AAAA=").unwrap()
    );
    assert!(written.contains("z=100"), "{written:?}");
    assert!(!written.contains("Z="), "{written:?}");
}

#[test]
fn every_delete_selector_survives_being_written_and_read() {
    let selectors = [
        "a", "A", "i", "I", "n", "N", "c", "C", "f", "F", "p", "P", "q", "Q", "x", "X", "y", "Y",
        "z", "Z",
    ];
    for d in selectors {
        let apc = format!("Ga=d,d={d},i=1,I=2,x=3,y=4,z=5");
        let parsed = KittyImage::parse_apc(apc.as_bytes()).unwrap_or_else(|| panic!("{apc}"));
        let written = format!("{parsed}");
        let body = written
            .trim_start_matches("\x1b_")
            .trim_end_matches("\x1b\\");
        let reparsed = KittyImage::parse_apc(body.as_bytes())
            .unwrap_or_else(|| panic!("{body:?} written for {apc}"));
        assert_eq!(parsed, reparsed, "selector {d}: {body:?}");
    }
}

#[test]
fn deleting_at_a_cell_and_a_layer_is_written_as_q() {
    let parsed = KittyImage::parse_apc(b"Ga=d,d=Q,x=3,y=4,z=-1").unwrap();
    assert_eq!(
        parsed,
        KittyImage::Delete {
            what: KittyImageDelete::DeleteAtZ {
                x: 3,
                y: 4,
                z: -1,
                delete: true
            },
            verbosity: KittyImageVerbosity::Verbose
        }
    );
    let written = format!("{parsed}");
    assert!(written.contains("d=Q"), "{written:?}");
}
