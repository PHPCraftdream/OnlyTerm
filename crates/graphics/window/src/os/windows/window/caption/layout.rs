use std::ops::Range;

#[derive(Debug, PartialEq, Eq)]
pub(super) struct CaptionLayout {
    pub title: Range<i32>,
    pub status: Option<(usize, Range<i32>)>,
}

/// A caption button drawn by the band itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Button {
    Minimize,
    Maximize,
    Close,
}

impl Button {
    /// The hit-test code Windows knows the button by (snap layouts, accessibility).
    pub(super) fn hit(self) -> isize {
        use winapi::um::winuser::{HTCLOSE, HTMAXBUTTON, HTMINBUTTON};
        match self {
            Self::Minimize => HTMINBUTTON,
            Self::Maximize => HTMAXBUTTON,
            Self::Close => HTCLOSE,
        }
    }

    pub(super) fn from_hit(hit: isize) -> Option<Self> {
        [Self::Minimize, Self::Maximize, Self::Close]
            .into_iter()
            .find(|button| button.hit() == hit)
    }

    /// The `WM_SYSCOMMAND` a click sends.
    pub(super) fn command(self, maximized: bool) -> usize {
        use winapi::um::winuser::{SC_CLOSE, SC_MAXIMIZE, SC_MINIMIZE, SC_RESTORE};
        match self {
            Self::Minimize => SC_MINIMIZE,
            Self::Maximize if maximized => SC_RESTORE,
            Self::Maximize => SC_MAXIMIZE,
            Self::Close => SC_CLOSE,
        }
    }
}

/// Which buttons the window style asks for; close is always there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Boxes {
    pub minimize: bool,
    pub maximize: bool,
}

/// Width of one button: 46 px at 96 DPI, as Windows 10 draws them.
pub(super) fn button_width(dpi: u32) -> i32 {
    (dpi.saturating_mul(46) / 96).min(i32::MAX as u32) as i32
}

/// The buttons from the right edge leftwards, with their x ranges in band pixels.
pub(super) fn buttons(
    band_width: i32,
    dpi: u32,
    boxes: Boxes,
) -> impl Iterator<Item = (Button, Range<i32>)> {
    let width = button_width(dpi);
    [
        Some(Button::Close),
        boxes.maximize.then_some(Button::Maximize),
        boxes.minimize.then_some(Button::Minimize),
    ]
    .into_iter()
    .flatten()
    .scan(band_width.max(0), move |right, button| {
        let end = *right;
        *right = end.saturating_sub(width).max(0);
        Some((button, *right..end))
    })
}

pub(super) fn button_at(band_width: i32, dpi: u32, boxes: Boxes, x: i32) -> Option<Button> {
    buttons(band_width, dpi, boxes)
        .find(|(_, range)| range.contains(&x))
        .map(|(button, _)| button)
}

/// Where the buttons start: the right limit of the title.
pub(super) fn buttons_left(band_width: i32, dpi: u32, boxes: Boxes) -> i32 {
    buttons(band_width, dpi, boxes)
        .last()
        .map_or(band_width.max(0), |(_, range)| range.start)
}

/// `(top, band)`: rows of the native top frame cut from the client area, and
/// the band height. A maximized window keeps its invisible resize padding out
/// of the client area, so nothing is painted above the work area; a restored
/// one paints its band over that padding, which stays a resize edge.
pub(super) fn caption_insets(native_top: i32, caption_height: i32, maximized: bool) -> (i32, i32) {
    let native_top = native_top.max(0);
    if maximized {
        let frame = native_top - caption_height.clamp(0, native_top);
        (frame, native_top - frame)
    } else {
        (0, native_top)
    }
}

/// Coordinates are caption-client pixels; the desired center is the whole window.
pub(super) fn layout(
    window_width: i32,
    client_left: i32,
    text_left: i32,
    text_right: i32,
    widths: &[i32],
    gap: i32,
) -> CaptionLayout {
    let right = text_right.max(0);
    let left = text_left.clamp(0, right);
    for (index, &width) in widths.iter().enumerate() {
        if width <= 0 || width > right - left {
            continue;
        }
        let desired = (window_width.saturating_sub(width) / 2).saturating_sub(client_left);
        let x = desired.clamp(left, right - width);
        return CaptionLayout {
            title: left..x.saturating_sub(gap.max(0)).max(left),
            status: Some((index, x..x + width)),
        };
    }
    CaptionLayout {
        title: left..right,
        status: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: Boxes = Boxes {
        minimize: true,
        maximize: true,
    };

    #[test]
    fn buttons_sit_at_the_right_edge_close_last() {
        let all: Vec<_> = buttons(1000, 96, ALL).collect();
        assert_eq!(
            all,
            [
                (Button::Close, 954..1000),
                (Button::Maximize, 908..954),
                (Button::Minimize, 862..908),
            ]
        );
        assert_eq!(buttons_left(1000, 96, ALL), 862);
        assert_eq!(buttons_left(1000, 144, ALL), 1000 - 3 * 69);
    }

    #[test]
    fn a_style_without_boxes_shows_only_close() {
        let none = Boxes {
            minimize: false,
            maximize: false,
        };
        assert_eq!(
            buttons(500, 96, none).collect::<Vec<_>>(),
            [(Button::Close, 454..500)]
        );
        let no_max = Boxes {
            minimize: true,
            maximize: false,
        };
        assert_eq!(button_at(500, 96, no_max, 430), Some(Button::Minimize));
    }

    #[test]
    fn hits_end_at_the_button_edges() {
        assert_eq!(button_at(1000, 96, ALL, 999), Some(Button::Close));
        assert_eq!(button_at(1000, 96, ALL, 954), Some(Button::Close));
        assert_eq!(button_at(1000, 96, ALL, 953), Some(Button::Maximize));
        assert_eq!(button_at(1000, 96, ALL, 862), Some(Button::Minimize));
        assert_eq!(button_at(1000, 96, ALL, 861), None);
        assert_eq!(button_at(1000, 96, ALL, 1000), None);
    }

    #[test]
    fn a_narrow_band_never_gets_negative_ranges() {
        for (_, range) in buttons(60, 96, ALL) {
            assert!(range.start >= 0 && range.start <= range.end && range.end <= 60);
        }
        assert_eq!(buttons_left(0, 96, ALL), 0);
    }

    #[test]
    fn hit_codes_and_commands_round_trip() {
        use winapi::um::winuser::*;
        for button in [Button::Minimize, Button::Maximize, Button::Close] {
            assert_eq!(Button::from_hit(button.hit()), Some(button));
        }
        assert_eq!(Button::from_hit(HTCAPTION), None);
        assert_eq!(Button::Maximize.command(false), SC_MAXIMIZE);
        assert_eq!(Button::Maximize.command(true), SC_RESTORE);
        assert_eq!(Button::Close.command(true), SC_CLOSE);
        assert_eq!(Button::Minimize.command(false), SC_MINIMIZE);
    }

    #[test]
    fn a_maximized_client_starts_below_the_resize_padding() {
        for (native_top, caption, restored, maximized) in [
            (31, 23, (0, 31), (8, 23)),
            (47, 35, (0, 47), (12, 35)),
            (26, 23, (0, 26), (3, 23)),
        ] {
            assert_eq!(caption_insets(native_top, caption, false), restored);
            assert_eq!(caption_insets(native_top, caption, true), maximized);
            assert_eq!(maximized.0 + maximized.1, native_top);
        }
    }

    #[test]
    fn buttons_limit_space_without_shifting_the_desired_center() {
        for right in [850, 800, 750] {
            let result = layout(1000, 8, 24, right, &[300, 200], 8);
            assert_eq!(result.status, Some((0, 342..642)));
            assert_eq!(result.title, 24..334);
        }
    }

    #[test]
    fn narrow_caption_uses_a_complete_compact_block_or_none() {
        assert_eq!(
            layout(360, 8, 24, 198, &[300, 170], 8).status,
            Some((1, 28..198))
        );
        assert_eq!(layout(200, 8, 24, 100, &[300, 170], 8).status, None);
    }

    #[test]
    fn no_title_or_status_can_overrun_the_drawable_rectangle() {
        for window_width in [0, 120, 300, 800, 1772, 3840] {
            for left in [0, 8, 16] {
                let right = (window_width - 140 - left).max(0);
                let result = layout(window_width, left, 24, right, &[300, 170], 8);
                assert!(result.title.start >= 0 && result.title.end <= right);
                assert!(result.title.start <= result.title.end);
                if let Some((_, range)) = result.status {
                    assert!(range.start >= result.title.end && range.end <= right);
                }
            }
        }
    }

    #[test]
    fn dpi_scaled_layout_keeps_the_same_center() {
        for scale in [1, 2, 3] {
            let result = layout(
                1000 * scale,
                8 * scale,
                24 * scale,
                850 * scale,
                &[300 * scale],
                8 * scale,
            );
            let (_, range) = result.status.unwrap();
            assert_eq!(range.start + range.end + 16 * scale, 1000 * scale);
        }
    }
}
