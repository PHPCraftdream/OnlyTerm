use anyhow::Context;
use onlyterm_config::{ColorSchemeFile, ColorSchemeMetaData, Palette, RgbaColor};
use serde::Deserialize;
use std::collections::HashMap;
use std::path::Path;

#[derive(Deserialize, Debug)]
#[allow(non_snake_case, dead_code)]
pub struct Base16Scheme {
    scheme: String,
    author: String,
    base00: String,
    base01: String,
    base02: String,
    base03: String,
    base04: String,
    base05: String,
    base06: String,
    base07: String,
    base08: String,
    base09: String,
    base0A: String,
    base0B: String,
    base0C: String,
    base0D: String,
    base0E: String,
    base0F: String,
}

impl Base16Scheme {
    pub fn load_file<P: AsRef<Path> + std::fmt::Debug>(path: P) -> anyhow::Result<ColorSchemeFile> {
        let data = std::fs::read_to_string(&path).context(format!("read file {path:?}"))?;
        Self::from_yaml_str(&data)
    }

    pub fn from_yaml_str(data: &str) -> anyhow::Result<ColorSchemeFile> {
        let scheme: Self = serde_saphyr::from_str(data)?;

        let base_0 = RgbaColor::try_from(scheme.base00)?;
        let base_1 = RgbaColor::try_from(scheme.base01)?;
        let base_2 = RgbaColor::try_from(scheme.base02)?;
        let base_3 = RgbaColor::try_from(scheme.base03)?;
        let base_4 = RgbaColor::try_from(scheme.base04)?;
        let base_5 = RgbaColor::try_from(scheme.base05)?;
        let base_6 = RgbaColor::try_from(scheme.base06)?;
        let base_7 = RgbaColor::try_from(scheme.base07)?;
        let base_8 = RgbaColor::try_from(scheme.base08)?;
        let base_9 = RgbaColor::try_from(scheme.base09)?;
        let base_a = RgbaColor::try_from(scheme.base0A)?;
        let base_b = RgbaColor::try_from(scheme.base0B)?;
        let base_c = RgbaColor::try_from(scheme.base0C)?;
        let base_d = RgbaColor::try_from(scheme.base0D)?;
        let base_e = RgbaColor::try_from(scheme.base0E)?;
        let base_f = RgbaColor::try_from(scheme.base0F)?;

        let mut indexed = HashMap::new();
        indexed.insert(16, base_9);
        indexed.insert(17, base_f);
        indexed.insert(18, base_1);
        indexed.insert(19, base_2);
        indexed.insert(20, base_4);
        indexed.insert(21, base_6);

        Ok(ColorSchemeFile {
            colors: Palette {
                foreground: Some(base_5),
                background: Some(base_0),
                cursor_fg: Some(base_0),
                cursor_bg: Some(base_5),
                cursor_border: Some(base_5),
                selection_bg: Some(base_5),
                selection_fg: Some(base_0),
                ansi: Some([
                    base_0, base_8, base_b, base_a, base_d, base_e, base_c, base_5,
                ]),
                brights: Some([
                    base_3, base_8, base_b, base_a, base_d, base_e, base_c, base_7,
                ]),
                indexed,
                ..Default::default()
            },
            metadata: ColorSchemeMetaData {
                name: Some(scheme.scheme),
                author: Some(scheme.author),
                origin_url: None,
                onlyterm_version: None,
                aliases: vec![],
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scheme_text(bases: [&str; 16]) -> String {
        let mut text = String::from("scheme: \"Test Scheme\"\nauthor: \"Somebody\"\n");
        for (index, value) in bases.iter().enumerate() {
            text.push_str(&format!("base{index:02X}: {value}\n"));
        }
        text
    }

    fn color(hex: &str) -> RgbaColor {
        RgbaColor::try_from(hex.to_string()).unwrap()
    }

    const QUOTED: [&str; 16] = [
        "\"1d1f21\"",
        "\"282a2e\"",
        "\"373b41\"",
        "\"969896\"",
        "\"b4b7b4\"",
        "\"c5c8c6\"",
        "\"e0e0e0\"",
        "\"ffffff\"",
        "\"cc6666\"",
        "\"de935f\"",
        "\"f0c674\"",
        "\"b5bd68\"",
        "\"8abeb7\"",
        "\"81a2be\"",
        "\"b294bb\"",
        "\"a3685a\"",
    ];

    #[test]
    fn a_scheme_is_read_with_its_name_and_colors() {
        let file = Base16Scheme::from_yaml_str(&scheme_text(QUOTED)).unwrap();
        assert_eq!(file.metadata.name.as_deref(), Some("Test Scheme"));
        assert_eq!(file.metadata.author.as_deref(), Some("Somebody"));
        assert_eq!(file.colors.background, Some(color("1d1f21")));
        assert_eq!(file.colors.foreground, Some(color("c5c8c6")));
        assert_eq!(file.colors.ansi.unwrap()[1], color("cc6666"));
    }

    /// Hex that looks like a number is still text: it must not lose its
    /// leading zeros or become a float.
    #[test]
    fn unquoted_hex_that_looks_like_a_number_stays_text() {
        let mut bases = QUOTED;
        bases[0] = "000000";
        bases[1] = "123456";
        bases[2] = "1e3456";
        bases[3] = "0a0b0c";
        let file = Base16Scheme::from_yaml_str(&scheme_text(bases)).unwrap();
        assert_eq!(file.colors.background, Some(color("000000")));
        let ansi = file.colors.ansi.unwrap();
        assert_eq!(ansi[0], color("000000"));
        assert_eq!(file.colors.brights.unwrap()[0], color("0a0b0c"));
        assert_eq!(file.colors.indexed[&18], color("123456"));
        assert_eq!(file.colors.indexed[&19], color("1e3456"));
    }

    #[test]
    fn a_scheme_that_is_not_one_is_an_error() {
        assert!(Base16Scheme::from_yaml_str("").is_err());
        assert!(Base16Scheme::from_yaml_str("- not\n- a mapping\n").is_err());
        assert!(Base16Scheme::from_yaml_str("scheme: x\nauthor: y\n").is_err());
        // A colour that is not a colour.
        let mut bases = QUOTED;
        bases[4] = "\"not-a-color\"";
        assert!(Base16Scheme::from_yaml_str(&scheme_text(bases)).is_err());
    }
}
