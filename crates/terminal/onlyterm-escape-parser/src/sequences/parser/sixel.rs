use crate::color::RgbColor;
use crate::{Sixel, SixelData};

const MAX_PARAMS: usize = 5;
const MAX_SIXEL_SIZE: usize = 100_000_000;

/// The count of a repeat introducer: a missing count (or 0) repeats once, and
/// one beyond what fits is as large as can be held.
fn repeat_count(param: i64) -> u32 {
    if param <= 0 {
        1
    } else {
        u32::try_from(param).unwrap_or(u32::MAX)
    }
}

/// A parameter that is not there, or is negative, counts as 0.
fn count_or_zero(param: i64) -> u32 {
    u32::try_from(param.max(0)).unwrap_or(u32::MAX)
}

pub struct SixelBuilder {
    pub sixel: Sixel,
    params: [i64; MAX_PARAMS],
    param_no: usize,
    current_command: u8,
}

impl SixelBuilder {
    pub fn new(params: &[i64]) -> Self {
        let pan = match params.first().unwrap_or(&0) {
            7..=9 => 1,
            0 | 1 | 5 | 6 => 2,
            3 | 4 => 3,
            2 => 5,
            _ => 2,
        };
        let background_is_transparent = matches!(params.get(1).unwrap_or(&0), 1);
        let horizontal_grid_size = params.get(2).copied();

        Self {
            sixel: Sixel {
                pan,
                pad: 1,
                pixel_width: None,
                pixel_height: None,
                background_is_transparent,
                horizontal_grid_size,
                data: vec![],
            },
            param_no: 0,
            params: [-1; MAX_PARAMS],
            current_command: 0,
        }
    }

    pub fn push(&mut self, data: u8) {
        match data {
            b'$' => {
                self.finish_command();
                self.sixel.data.push(SixelData::CarriageReturn);
            }
            b'-' => {
                self.finish_command();
                self.sixel.data.push(SixelData::NewLine);
            }
            0x3f..=0x7e if self.current_command == b'!' => {
                self.sixel.data.push(SixelData::Repeat {
                    repeat_count: repeat_count(self.params[0]),
                    data: data - 0x3f,
                });
                self.finish_command();
            }
            0x3f..=0x7e => {
                self.finish_command();
                self.sixel.data.push(SixelData::Data(data - 0x3f));
            }
            b'#' | b'!' | b'"' => {
                self.finish_command();
                self.current_command = data;
            }
            b'0'..=b'9' if self.current_command != 0 => {
                let pos = self.param_no;
                if pos >= MAX_PARAMS {
                    return;
                }
                if self.params[pos] == -1 {
                    self.params[pos] = 0;
                }
                self.params[pos] = self.params[pos]
                    .saturating_mul(10)
                    .saturating_add((data - b'0') as i64);
            }
            b';' if self.current_command != 0 => {
                let pos = self.param_no;
                if pos >= MAX_PARAMS {
                    return;
                }
                self.param_no += 1;
            }
            _ => {
                // Invalid; break out of current command
                self.finish_command();
            }
        }
    }

    fn finish_command(&mut self) {
        match self.current_command {
            b'#' if self.param_no >= 4 => {
                // Define a color
                let param = |i| match self.params.get(i).copied().unwrap_or(-1) {
                    -1 => 0,
                    v => v.max(0),
                };
                let color_number = param(0) as u16;
                let system = param(1) as u16;
                let a = param(2) as u16;
                let b = param(3) as u8;
                let c = param(4) as u8;

                if system == 1 {
                    self.sixel.data.push(SixelData::DefineColorMapHSL {
                        color_number,
                        hue_angle: a,
                        lightness: b,
                        saturation: c,
                    });
                } else {
                    let r = a as f32 * 255.0 / 100.;
                    let g = b as f32 * 255.0 / 100.;
                    let b = c as f32 * 255.0 / 100.;
                    let rgb = RgbColor::new_8bpc(r as u8, g as u8, b as u8); // FIXME: from linear
                    self.sixel
                        .data
                        .push(SixelData::DefineColorMapRGB { color_number, rgb });
                }
            }
            b'#' => {
                // Use a color
                let color_number = u16::try_from(self.params[0].max(0)).unwrap_or(u16::MAX);

                self.sixel
                    .data
                    .push(SixelData::SelectColorMapEntry(color_number));
            }
            b'"' => {
                // Set raster attributes
                let pan = if self.params[0] == -1 {
                    2
                } else {
                    self.params[0]
                };
                let pad = if self.params[1] == -1 {
                    1
                } else {
                    self.params[1]
                };
                let pixel_width = self.params[2];
                let pixel_height = self.params[3];

                self.sixel.pan = pan;
                self.sixel.pad = pad;

                if self.param_no >= 3 {
                    let pixel_width = count_or_zero(pixel_width);
                    let pixel_height = count_or_zero(pixel_height);
                    self.sixel.pixel_width.replace(pixel_width);
                    self.sixel.pixel_height.replace(pixel_height);

                    let (size, overflow) =
                        (pixel_width as usize).overflowing_mul(pixel_height as usize);

                    if size > MAX_SIXEL_SIZE || overflow {
                        log::error!(
                            "Ignoring sixel data {}x{} because {} bytes \
                             either overflows or exceeds the max allowed {}",
                            pixel_width,
                            pixel_height,
                            size,
                            MAX_SIXEL_SIZE
                        );
                        self.sixel.pixel_width = None;
                        self.sixel.pixel_height = None;
                        self.sixel.data.clear();
                        return;
                    }
                    // Nothing is reserved for the size: it counts pixels, and
                    // what is held here are commands, of which the data may
                    // have none at all.
                }
            }
            _ => {}
        }
        self.param_no = 0;
        self.params = [-1; MAX_PARAMS];
        self.current_command = 0;
    }

    pub fn finish(&mut self) {
        self.finish_command();
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use crate::parser::Parser;
    use crate::{Action, Esc, EscCode};
    use alloc::boxed::Box;
    use k9::assert_equal as assert_eq;

    #[test]
    fn sixel() {
        let mut p = Parser::new();
        let actions = p.parse_as_vec(b"\x1bP1;2;3;q@\x1b\\");
        assert_eq!(
            vec![
                Action::Sixel(Box::new(Sixel {
                    pan: 2,
                    pad: 1,
                    pixel_width: None,
                    pixel_height: None,
                    background_is_transparent: false,
                    horizontal_grid_size: Some(3),
                    data: vec![SixelData::Data(1)]
                })),
                Action::Esc(Esc::Code(EscCode::StringTerminator)),
            ],
            actions
        );

        assert_eq!(format!("{}", actions[0]), "\x1bP0;0;3q@");

        // This is the "HI" example from wikipedia
        let mut p = Parser::new();
        let actions = p.parse_as_vec(
            b"\x1bPq\
        #0;2;0;0;0#1;2;100;100;0#2;2;0;100;0\
        #1~~@@vv@@~~@@~~$\
        #2??}}GG}}??}}??-\
        #1!14@\
        \x1b\\",
        );

        assert_eq!(
            format!("{}", actions[0]),
            "\x1bP0;0q\
        #0;2;0;0;0#1;2;100;100;0#2;2;0;100;0\
        #1~~@@vv@@~~@@~~$\
        #2??}}GG}}??}}??-\
        #1!14@"
        );

        use SixelData::*;
        assert_eq!(
            vec![
                Action::Sixel(Box::new(Sixel {
                    pan: 2,
                    pad: 1,
                    pixel_width: None,
                    pixel_height: None,
                    background_is_transparent: false,
                    horizontal_grid_size: None,
                    data: vec![
                        DefineColorMapRGB {
                            color_number: 0,
                            rgb: RgbColor::new_8bpc(0, 0, 0)
                        },
                        DefineColorMapRGB {
                            color_number: 1,
                            rgb: RgbColor::new_8bpc(255, 255, 0)
                        },
                        DefineColorMapRGB {
                            color_number: 2,
                            rgb: RgbColor::new_8bpc(0, 255, 0)
                        },
                        SelectColorMapEntry(1),
                        Data(63),
                        Data(63),
                        Data(1),
                        Data(1),
                        Data(55),
                        Data(55),
                        Data(1),
                        Data(1),
                        Data(63),
                        Data(63),
                        Data(1),
                        Data(1),
                        Data(63),
                        Data(63),
                        CarriageReturn,
                        SelectColorMapEntry(2),
                        Data(0),
                        Data(0),
                        Data(62),
                        Data(62),
                        Data(8),
                        Data(8),
                        Data(62),
                        Data(62),
                        Data(0),
                        Data(0),
                        Data(62),
                        Data(62),
                        Data(0),
                        Data(0),
                        NewLine,
                        SelectColorMapEntry(1),
                        Repeat {
                            repeat_count: 14,
                            data: 1
                        }
                    ]
                })),
                Action::Esc(Esc::Code(EscCode::StringTerminator)),
            ],
            actions
        );
    }

    #[test]
    fn sixel_missing_color_params_default_to_zero() {
        // Regression test for upstream #7345 / issue #7344: a color
        // definition command (`#`) whose trailing parameter is omitted
        // (trailing semicolon with no following digit) must default the
        // missing parameter to 0 instead of reading the stale `-1` sentinel
        // and casting it to a garbage value.
        //
        // Without the fix, `params[4]` stays at -1 and `(-1i64) as u8`
        // wraps to 255, making the blue channel 255 (rgb 255,255,255).
        // With the fix the missing param maps to 0, giving rgb 255,255,0.
        let mut p = Parser::new();
        let actions = p.parse_as_vec(b"\x1bPq#0;2;100;100;\x1b\\");

        use SixelData::*;
        assert_eq!(
            vec![
                Action::Sixel(Box::new(Sixel {
                    pan: 2,
                    pad: 1,
                    pixel_width: None,
                    pixel_height: None,
                    background_is_transparent: false,
                    horizontal_grid_size: None,
                    data: vec![DefineColorMapRGB {
                        color_number: 0,
                        rgb: RgbColor::new_8bpc(255, 255, 0)
                    }]
                })),
                Action::Esc(Esc::Code(EscCode::StringTerminator)),
            ],
            actions
        );
    }

    fn sixel_of(bytes: &[u8]) -> Sixel {
        let mut p = Parser::new();
        match p.parse_as_vec(bytes).into_iter().next() {
            Some(Action::Sixel(sixel)) => *sixel,
            other => panic!("expected a sixel, got {other:?}"),
        }
    }

    #[test]
    fn a_repeat_without_a_count_repeats_once() {
        // Without the count the parameter is still its "missing" marker, -1,
        // which used to become a repeat of 4294967295.
        assert_eq!(
            sixel_of(b"\x1bPq!~\x1b\\").data,
            vec![SixelData::Repeat {
                repeat_count: 1,
                data: b'~' - 0x3f
            }]
        );
        assert_eq!(
            sixel_of(b"\x1bPq!0~\x1b\\").data,
            vec![SixelData::Repeat {
                repeat_count: 1,
                data: b'~' - 0x3f
            }]
        );
    }

    #[test]
    fn a_repeat_count_is_not_wrapped_to_fit() {
        // 4294967297 is 2^32 + 1: it used to wrap to a repeat of 1.
        assert_eq!(
            sixel_of(b"\x1bPq!4294967297~\x1b\\").data,
            vec![SixelData::Repeat {
                repeat_count: u32::MAX,
                data: b'~' - 0x3f
            }]
        );
        assert_eq!(
            sixel_of(b"\x1bPq!14@\x1b\\").data,
            vec![SixelData::Repeat {
                repeat_count: 14,
                data: b'@' - 0x3f
            }]
        );
    }

    #[test]
    fn a_raster_size_reserves_nothing_for_the_commands() {
        // 10000x10000 pixels, and no data at all: the commands that are held
        // are not as many as the pixels.
        let sixel = sixel_of(b"\x1bPq\"1;1;10000;10000\x1b\\");
        assert_eq!(sixel.pixel_width, Some(10000));
        assert_eq!(sixel.pixel_height, Some(10000));
        assert!(sixel.data.capacity() < 1000, "{}", sixel.data.capacity());
    }

    #[test]
    fn a_raster_size_with_a_missing_part_counts_it_as_zero() {
        // The height is missing: it used to be -1, and become 4294967295.
        let sixel = sixel_of(b"\x1bPq\"1;1;100;\x1b\\");
        assert_eq!(sixel.pixel_width, Some(100));
        assert_eq!(sixel.pixel_height, Some(0));
    }

    #[test]
    fn selecting_a_color_without_a_number_selects_color_zero() {
        assert_eq!(
            sixel_of(b"\x1bPq#~\x1b\\").data,
            vec![
                SixelData::SelectColorMapEntry(0),
                SixelData::Data(b'~' - 0x3f)
            ]
        );
    }
}
