#![warn(clippy::undocumented_unsafe_blocks)]
// Portions of this file are derived from code that is
// Copyright © 2015 Sebastian Thiel
// <https://github.com/Byron/open-rs>

/// Open a local text file for editing.
///
/// Distinct from `open_url` because our config files use a `.ktav`
/// extension that nothing registers a handler for: handing that straight
/// to the shell's "open" verb gets you an "how do you want to open this
/// file?" dialog.
///
/// Fire-and-forget, like the rest of this module -- the launch happens on
/// a background thread and there is no result to wait for.
pub fn open_text_file(path: &std::path::Path) {
    let path = path.to_string_lossy().to_string();

    // Deliberately `CreateProcess` (via `Command`) rather than
    // `ShellExecuteW`: the shell API kept returning `SE_ERR_FNF` (2)
    // here regardless of whether notepad was named bare or by absolute
    // path, and since it launches through the shell there is no error
    // to inspect beyond that opaque code. Spawning the editor directly
    // is both simpler and diagnosable -- `spawn()` returns a real
    // `io::Error` naming what failed.
    //
    // notepad.exe ships with every Windows install, so unlike a
    // file-association lookup for our `.ktav` extension this cannot
    // come up empty.
    std::thread::spawn(move || {
        if let Err(err) = std::process::Command::new("notepad.exe").arg(&path).spawn() {
            log::error!("failed to launch notepad.exe for {path:?}: {err:#}");
        }
    });
}

fn shell_execute(url: String, with: Option<String>) {
    use std::os::windows::ffi::OsStrExt;
    use winapi::um::shellapi::ShellExecuteW;
    /// Convert a rust string to a windows wide string
    fn wide_string(s: &str) -> Vec<u16> {
        std::ffi::OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }
    std::thread::spawn(move || {
        let operation = wide_string("open");

        let original = url.clone();
        let url = wide_string(&url);
        let with = with.map(|s| wide_string(&s));

        let (app, path) = match with {
            Some(app) => (app.as_ptr(), url.as_ptr()),
            None => (url.as_ptr(), std::ptr::null()),
        };

        // SAFETY: ShellExecuteW is the documented Win32 shell API for opening a
        // URL/document. The string arguments (`lpOperation`, `lpFile`, and when
        // present `lpParameters`) are NUL-terminated UTF-16 buffers produced by
        // `wide_string`, which remain valid for the duration of this synchronous
        // call. `hwnd`, `lpDirectory` and (in the plain open-URL case) `lpParameters`
        // are NULL, which MSDN explicitly permits, and `SW_SHOW` is a valid
        // window-show constant.
        let result = unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                operation.as_ptr(),
                app,
                path,
                std::ptr::null(),
                winapi::um::winuser::SW_SHOW,
            )
        };

        // ShellExecuteW returns a fake HINSTANCE that is only an error code
        // when it is <= 32. Nothing can be done about a failure from this
        // detached thread, but saying so beats the previous behaviour of
        // discarding it: a caller whose launch silently did nothing had no
        // way at all to find out why.
        if result as usize <= 32 {
            log::error!(
                "ShellExecuteW failed with code {} for {:?}",
                result as usize,
                original
            );
        }
    });
}

pub fn open_url(url: &str) {
    shell_execute(url.to_string(), None);
}

/// Why a link that came from the terminal is not opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkRefused {
    /// Not a web, mail or file address: a scheme that hands the text to some
    /// other program (`ms-msdt:`, `search-ms:`, `javascript:` ...), or no scheme at
    /// all, which would be taken for a path and run.
    Scheme(String),
    /// A file on another machine (`file://host/share/...`).
    NetworkPath,
    /// A file that the system would run, not show (`.exe`, `.bat`, `.lnk` ...).
    Program(String),
    /// Text that is not an address at all.
    Malformed,
}

impl std::fmt::Display for LinkRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LinkRefused::Scheme(scheme) if scheme.is_empty() => {
                write!(f, "it has no address scheme")
            }
            LinkRefused::Scheme(scheme) => write!(f, "the scheme {scheme:?} is not allowed"),
            LinkRefused::NetworkPath => write!(f, "it names a file on another machine"),
            LinkRefused::Program(extension) => {
                write!(f, "a .{extension} file would be run, not shown")
            }
            LinkRefused::Malformed => write!(f, "it is not a valid address"),
        }
    }
}

/// File types that opening runs (or that run something) rather than shows.
const PROGRAM_EXTENSIONS: &[&str] = &[
    "exe",
    "com",
    "scr",
    "pif",
    "bat",
    "cmd",
    "msi",
    "msp",
    "msix",
    "appx",
    "appinstaller",
    "lnk",
    "url",
    "ps1",
    "psm1",
    "psd1",
    "ps1xml",
    "vbs",
    "vbe",
    "js",
    "jse",
    "wsf",
    "wsh",
    "hta",
    "cpl",
    "reg",
    "msc",
    "jar",
    "dll",
    "sys",
    "inf",
    "sct",
    "gadget",
    "application",
    "appref-ms",
    "library-ms",
    "searchconnector-ms",
    "settingcontent-ms",
    "chm",
    "iso",
    "vhd",
    "vhdx",
    "py",
    "pyw",
    "rb",
    "pl",
    "sh",
];

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
            if let Ok(value) = u8::from_str_radix(hex, 16) {
                out.push(value);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Decides whether a link that was found in the output of a program may be
/// opened when it is clicked. What a link says it is (its text) and what it
/// opens (its address) are two different things, and the address comes from the
/// program that printed it, or from the far end of an ssh connection: opening
/// it with the shell would run `C:\Windows\System32\calc.exe`, or hand the
/// text to any program that registered a scheme. Only web, mail and ftp
/// addresses, and `file:` addresses of files that the system shows rather than
/// runs, on this machine, are opened.
pub fn check_terminal_link(link: &str) -> Result<(), LinkRefused> {
    let link = link.trim();
    if link.is_empty() || link.chars().any(|c| c.is_control()) {
        return Err(LinkRefused::Malformed);
    }
    let Some((scheme, rest)) = link.split_once(':') else {
        return Err(LinkRefused::Scheme(String::new()));
    };
    // `C:\x.exe` is a path, not an address with the scheme `C`.
    let scheme_ok = scheme.len() >= 2
        && scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
    if !scheme_ok {
        return Err(LinkRefused::Scheme(String::new()));
    }
    match scheme.to_ascii_lowercase().as_str() {
        "http" | "https" | "mailto" | "ftp" | "ftps" => Ok(()),
        "file" => check_file_link(rest),
        other => Err(LinkRefused::Scheme(other.to_string())),
    }
}

/// `rest` is what follows `file:`.
fn check_file_link(rest: &str) -> Result<(), LinkRefused> {
    let rest = rest.split(['?', '#']).next().unwrap_or("");
    let path = match rest.strip_prefix("//") {
        Some(after) => {
            let (host, path) = after.split_once('/').unwrap_or((after, ""));
            if !host.is_empty() && !host.eq_ignore_ascii_case("localhost") {
                return Err(LinkRefused::NetworkPath);
            }
            path.to_string()
        }
        None => rest.to_string(),
    };
    let path = percent_decode(&path);
    // Backslashes and a second `//` at the start mean a network path.
    let normalized = path.replace('\\', "/");
    if normalized.starts_with("//") {
        return Err(LinkRefused::NetworkPath);
    }
    let name = normalized.rsplit('/').next().unwrap_or("");
    if name.is_empty() {
        // A folder: it is shown.
        return Ok(());
    }
    // `C:` is a drive. Any other colon makes `name:stream`, an alternate data
    // stream of a file, not a file name.
    let is_drive = name.len() == 2
        && name.ends_with(':')
        && name.starts_with(|c: char| c.is_ascii_alphabetic());
    if is_drive {
        return Ok(());
    }
    if name.contains(':') {
        return Err(LinkRefused::Malformed);
    }
    // Windows ignores trailing dots and spaces: `a.exe.` is `a.exe`.
    let name = name.trim_end_matches(['.', ' ']);
    let extension = name
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase());
    match extension {
        Some(ext) if PROGRAM_EXTENSIONS.contains(&ext.as_str()) => Err(LinkRefused::Program(ext)),
        _ => Ok(()),
    }
}

/// Opens a link from the terminal, if `check_terminal_link` allows it.
pub fn open_link_from_terminal(link: &str) -> Result<(), LinkRefused> {
    open_checked(link, open_url)
}

/// The check, and then `open` for what passed it (and for nothing else).
fn open_checked(link: &str, open: impl FnOnce(&str)) -> Result<(), LinkRefused> {
    check_terminal_link(link)?;
    open(link.trim());
    Ok(())
}

#[cfg(test)]
mod link_tests {
    use super::*;

    #[test]
    fn web_mail_and_ftp_links_are_opened() {
        for link in [
            "https://example.com/a?b=c#d",
            "http://example.com",
            "HTTPS://EXAMPLE.COM/",
            "mailto:someone@example.com",
            "ftp://host/file.exe",
            "  https://example.com/padded  ",
        ] {
            assert_eq!(check_terminal_link(link), Ok(()), "{link}");
        }
    }

    #[test]
    fn a_link_that_hands_its_text_to_another_program_is_refused() {
        for link in [
            "ms-msdt:/id PCWDiagnostic /skip force /param \"IT_BrowseForFile=x\"",
            "search-ms:query=a&crumb=location:\\\\attacker\\share",
            "ms-settings:network",
            "javascript:alert(1)",
            "vbscript:msgbox(1)",
            "data:text/html;base64,AAAA",
            "tel:+10000000",
            "x-unknown:thing",
        ] {
            assert!(
                matches!(check_terminal_link(link), Err(LinkRefused::Scheme(_))),
                "{link}"
            );
        }
    }

    #[test]
    fn text_with_no_scheme_is_never_taken_for_a_path_to_run() {
        for link in [
            r"C:\Windows\System32\calc.exe",
            "calc.exe",
            r"\\attacker\share\payload.exe",
            "/usr/bin/env",
            "example.com/page",
        ] {
            assert!(
                matches!(check_terminal_link(link), Err(LinkRefused::Scheme(s)) if s.is_empty()),
                "{link}"
            );
        }
    }

    #[test]
    fn a_file_link_to_a_document_or_a_folder_is_opened() {
        for link in [
            "file:///C:/Users/me/notes.txt",
            "file:///C:/Users/me/report.pdf",
            "file:///C:/Users/me/",
            "file:///C:/Users/me",
            "file:///C:",
            "file://localhost/C:/Users/me/picture.PNG",
            "file:///C:/Users/me/My%20Documents/a%20b.docx",
            "file:///C:/dir/file-without-extension",
        ] {
            assert_eq!(check_terminal_link(link), Ok(()), "{link}");
        }
    }

    #[test]
    fn a_file_link_to_a_program_is_refused() {
        for link in [
            "file:///C:/Windows/System32/calc.exe",
            "file:///C:/a.EXE",
            "file:///C:/a.bat?x=1",
            "file:///C:/a.cmd#frag",
            "file:///C:/a.ps1",
            "file:///C:/a.lnk",
            "file:///C:/a.msi",
            "file:///C:/a.hta",
            "file:///C:/a.js",
            "file:///C:/a.vbs",
            // Written so that a check on the text would not see the extension.
            "file:///C:/a%2Eexe",
            "file:///C:/a.exe.",
            "file:///C:/a.exe%20",
            "file:///C:/a.exe%2e%2e",
            r"file:///C:\a\b.exe",
        ] {
            assert!(
                matches!(check_terminal_link(link), Err(LinkRefused::Program(_))),
                "{link}"
            );
        }
    }

    #[test]
    fn a_file_on_another_machine_is_refused() {
        for link in [
            "file://attacker/share/a.png",
            "file://attacker.example.com/a.txt",
            "file://///attacker/share/a.png",
            r"file:\\\\attacker\share\a.png",
        ] {
            assert_eq!(
                check_terminal_link(link),
                Err(LinkRefused::NetworkPath),
                "{link}"
            );
        }
    }

    #[test]
    fn a_hidden_data_stream_is_refused() {
        assert_eq!(
            check_terminal_link("file:///C:/a.txt:evil.exe"),
            Err(LinkRefused::Malformed)
        );
    }

    #[test]
    fn broken_text_is_refused() {
        for link in [
            "",
            "   ",
            "https://a.example/\nline",
            "https://a.example/\u{0}",
        ] {
            assert_eq!(
                check_terminal_link(link),
                Err(LinkRefused::Malformed),
                "{link:?}"
            );
        }
    }

    #[test]
    fn the_reason_names_what_was_refused_but_not_the_whole_link() {
        let reason = check_terminal_link("javascript:steal(document.cookie)").unwrap_err();
        let text = reason.to_string();
        assert!(text.contains("javascript"), "{text}");
        assert!(!text.contains("steal"), "{text}");
    }

    #[test]
    fn percent_decoding_leaves_a_broken_escape_alone() {
        assert_eq!(percent_decode("a%2Eb"), "a.b");
        assert_eq!(percent_decode("100%"), "100%");
        assert_eq!(percent_decode("%zz"), "%zz");
        assert_eq!(percent_decode("%4"), "%4");
    }
}

#[cfg(test)]
mod open_checked_tests {
    use super::*;
    use std::cell::RefCell;

    fn opened_by(link: &str) -> (Result<(), LinkRefused>, Vec<String>) {
        let opened = RefCell::new(vec![]);
        let result = open_checked(link, |url| opened.borrow_mut().push(url.to_string()));
        (result, opened.into_inner())
    }

    #[test]
    fn a_link_that_passes_is_opened_once_without_the_edges() {
        let (result, opened) = opened_by("  https://example.com/a  ");
        assert!(result.is_ok());
        assert_eq!(opened, ["https://example.com/a"]);
    }

    #[test]
    fn a_link_that_is_refused_is_not_opened() {
        for link in [
            "file:///C:/Windows/System32/calc.exe",
            "file://server/share/x.txt",
            "ms-msdt:/id PCWDiagnostic",
            "https://example.com/\u{7}bell",
            "",
        ] {
            let (result, opened) = opened_by(link);
            assert!(result.is_err(), "{link:?} was not refused");
            assert!(opened.is_empty(), "{link:?} was opened");
        }
    }
}
