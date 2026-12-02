use clap::{Parser, ValueHint};
use std::ffi::{OsStr, OsString};
use termwiz::escape::osc::OperatingSystemCommand;

use super::TmuxPassthru;
#[derive(Debug, Parser, Clone)]
pub(crate) struct SetCwdCommand {
    /// The directory to specify.
    /// If omitted, will use the current directory of the process itself.
    #[arg(value_parser, value_hint=ValueHint::DirPath)]
    cwd: Option<OsString>,

    /// How to manage passing the escape through to tmux
    #[arg(long, value_parser)]
    tmux_passthru: Option<TmuxPassthru>,

    /// The hostname to use in the constructed file:// URL.
    /// If omitted, the system hostname will be used.
    #[arg(value_parser, value_hint=ValueHint::Hostname)]
    host: Option<OsString>,
}

/// The `file:` URL of `cwd` for OSC 7. The host is the one that was asked for,
/// else the name of this machine. A UNC path already has a host, the server,
/// and replacing it with this machine's name would name another folder.
fn directory_url(cwd: &std::path::Path, host: Option<&OsStr>) -> anyhow::Result<url::Url> {
    let mut url = url::Url::from_directory_path(cwd)
        .map_err(|_| anyhow::anyhow!("cwd {} is not an absolute path", cwd.display()))?;
    match host {
        Some(host) => url.set_host(Some(host.to_str().unwrap_or("localhost")))?,
        None if url.host().is_some() => {}
        None => {
            let host = hostname::get()?;
            url.set_host(Some(host.to_str().unwrap_or("localhost")))?;
        }
    }
    Ok(url)
}

impl SetCwdCommand {
    pub(crate) fn run(&self) -> anyhow::Result<()> {
        let mut cwd = std::env::current_dir()?;
        if let Some(dir) = &self.cwd {
            cwd.push(dir);
        }

        let url = directory_url(&cwd, self.host.as_deref())?;

        let osc = OperatingSystemCommand::CurrentWorkingDirectory(url.into());
        let tmux = self.tmux_passthru.unwrap_or_default();
        let encoded = tmux.encode(osc.to_string());
        print!("{encoded}");
        if tmux.enabled() {
            // Tmux understands OSC 7 but won't automatically pass it through.
            // <https://github.com/tmux/tmux/issues/3127#issuecomment-1076300455>
            // Let's do it again explicitly now.
            print!("{osc}");
        }
        Ok(())
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn a_unc_path_keeps_its_server() {
        let url = directory_url(Path::new(r"\\server\share\dir"), None).unwrap();
        assert_eq!(url.as_str(), "file://server/share/dir/");
    }

    #[test]
    fn a_drive_path_gets_the_name_that_was_asked_for() {
        let url = directory_url(Path::new(r"C:\Users\me"), Some(OsStr::new("box"))).unwrap();
        assert_eq!(url.as_str(), "file://box/C:/Users/me/");
    }

    #[test]
    fn the_host_that_was_asked_for_wins_over_the_server() {
        let url = directory_url(Path::new(r"\\server\share"), Some(OsStr::new("box"))).unwrap();
        assert_eq!(url.host_str(), Some("box"));
    }

    #[test]
    fn a_path_that_is_not_absolute_is_refused() {
        assert!(directory_url(Path::new("relative"), None).is_err());
    }
}
