//! The directory that the `file:` URL of a pane names.

use percent_encoding::percent_decode_str;
use url::Url;

/// The directory of `url` as a path of the system the pane runs on.
///
/// `local_host` is the name of this machine for a pane that runs on it, and
/// `None` for a pane of another domain (whose paths are its own, and which
/// may have a Linux host name where a Windows server name would be).
///
/// - A path that starts with a drive (`/C:/Users`) is a local path whatever
///   the host says; the slash before the drive is dropped.
/// - On this machine, a host that is not this machine, and not `localhost`,
///   is the server of a UNC path: `file://server/share/dir` is
///   `\\server\share\dir`. Dropping the host would name another folder.
/// - Anything else is the path as it is.
pub(crate) fn directory_of_url(url: &Url, local_host: Option<&str>) -> Option<String> {
    let path = percent_decode_str(url.path()).decode_utf8().ok()?;

    let bytes = path.as_bytes();
    if bytes.len() > 2 && bytes[0] == b'/' && bytes[2] == b':' {
        return Some(path[1..].to_owned());
    }

    if let (Some(local_host), Some(host)) = (local_host, url.host_str()) {
        let is_other_machine = !host.is_empty()
            && !host.eq_ignore_ascii_case("localhost")
            && !host.eq_ignore_ascii_case(local_host);
        if is_other_machine {
            return Some(format!("\\\\{host}{}", path.replace('/', "\\")));
        }
    }

    Some(path.into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(url: &str, local_host: Option<&str>) -> Option<String> {
        directory_of_url(&Url::parse(url).unwrap(), local_host)
    }

    #[test]
    fn a_drive_path_loses_the_slash_before_the_drive() {
        assert_eq!(
            dir("file:///C:/Users/me", Some("PC")).as_deref(),
            Some("C:/Users/me")
        );
        // The host of a drive path is whatever the shell reported.
        assert_eq!(
            dir("file://other/C:/Users/me", Some("PC")).as_deref(),
            Some("C:/Users/me")
        );
    }

    #[test]
    fn a_server_that_is_not_this_machine_is_the_server_of_a_unc_path() {
        assert_eq!(
            dir("file://server/share/dir", Some("PC")).as_deref(),
            Some(r"\\server\share\dir")
        );
    }

    #[test]
    fn this_machine_by_name_or_as_localhost_is_not_a_server() {
        for host in ["PC", "pc", "localhost", "LOCALHOST"] {
            assert_eq!(
                dir(&format!("file://{host}/share/dir"), Some("PC")).as_deref(),
                Some("/share/dir"),
                "{host}"
            );
        }
        assert_eq!(
            dir("file:///share/dir", Some("PC")).as_deref(),
            Some("/share/dir")
        );
    }

    #[test]
    fn a_pane_of_another_domain_keeps_its_own_paths() {
        assert_eq!(
            dir("file://linuxbox/home/me", None).as_deref(),
            Some("/home/me")
        );
    }

    #[test]
    fn what_was_escaped_is_decoded() {
        assert_eq!(
            dir("file://server/sh%20are/d%23ir", Some("PC")).as_deref(),
            Some(r"\\server\sh are\d#ir")
        );
    }

    #[test]
    fn a_path_that_is_not_utf8_has_no_directory() {
        assert_eq!(dir("file:///bad/%FF", Some("PC")), None);
    }
}
