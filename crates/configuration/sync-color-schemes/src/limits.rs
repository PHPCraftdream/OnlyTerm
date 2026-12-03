//! What the tool fetches, from where, and how much of it.
//!
//! The sources are other people's repositories, and the list of the base16
//! repositories is itself fetched: what they serve is trusted to be neither
//! small nor from the place that was asked for.

use anyhow::{bail, Context};
use std::io::Read;
use std::path::Path;
use std::time::Duration;

/// The hosts that a source is on, and that a redirect may lead to (a GitHub
/// tarball is served from `codeload.github.com`).
const ALLOWED_HOSTS: &[&str] = &[
    "github.com",
    "codeload.github.com",
    "raw.githubusercontent.com",
    "api.github.com",
    "codeberg.org",
];

pub const MAX_REDIRECTS: usize = 5;
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(120);

/// The largest body that is read from a response. The largest tarball of a
/// source is a few megabytes.
pub const MAX_BODY_BYTES: usize = 64 << 20;

/// What a tarball may be, whatever it says about itself.
#[derive(Clone, Copy, Debug)]
pub struct TarLimits {
    /// The most that it may unpack to.
    pub unpacked: u64,
    /// The largest file that is taken out of it.
    pub entry: u64,
    pub entries: usize,
}

impl TarLimits {
    pub const DEFAULT: Self = Self {
        unpacked: 256 << 20,
        entry: 4 << 20,
        entries: 100_000,
    };
}

/// Whether `url` is somewhere the tool may fetch from: https, no credentials,
/// no port, and a host that a source is on.
pub fn check_url(url: &reqwest::Url) -> anyhow::Result<()> {
    if url.scheme() != "https" {
        bail!("{url}: only https is fetched");
    }
    if !url.username().is_empty() || url.password().is_some() {
        bail!("{url}: a url with credentials is not fetched");
    }
    if url.port().is_some() {
        bail!("{url}: a port is not allowed");
    }
    match url.host_str() {
        Some(host) if ALLOWED_HOSTS.contains(&host) => Ok(()),
        Some(host) => bail!("{url}: {host} is not a host that a source is on"),
        None => bail!("{url}: no host"),
    }
}

pub fn check_url_str(url: &str) -> anyhow::Result<()> {
    let parsed = reqwest::Url::parse(url).with_context(|| format!("{url} is not a url"))?;
    check_url(&parsed)
}

/// A client that stays on the allowed hosts, also through redirects, and that
/// gives up on a request that does not end.
pub fn client() -> reqwest::Result<reqwest::Client> {
    reqwest::Client::builder()
        .user_agent("onlyterm-sync-color-schemes/1.0")
        .https_only(true)
        .timeout(REQUEST_TIMEOUT)
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= MAX_REDIRECTS {
                return attempt.error("too many redirects");
            }
            match check_url(attempt.url()) {
                Ok(()) => attempt.follow(),
                Err(err) => attempt.error(err.to_string()),
            }
        }))
        .build()
}

/// The body of `response`, unless it is larger than `max`: that is known from
/// the header when there is one, and from what has arrived when there is not.
pub async fn read_body(mut response: reqwest::Response, max: usize) -> anyhow::Result<Vec<u8>> {
    if let Some(len) = response.content_length() {
        if len > max as u64 {
            bail!("the response is {len} bytes, more than the {max} that are read");
        }
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if body.len() + chunk.len() > max {
            bail!("the response is larger than the {max} bytes that are read");
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// Passes on at most `left` bytes, and fails past that instead of ending: a
/// stream that is cut short must not look like one that is complete.
struct LimitedReader<R> {
    inner: R,
    left: u64,
}

impl<R: Read> Read for LimitedReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.left == 0 {
            return Err(std::io::Error::other(
                "the unpacked data is larger than the limit",
            ));
        }
        let room = buf
            .len()
            .min(usize::try_from(self.left).unwrap_or(usize::MAX));
        let n = self.inner.read(&mut buf[..room])?;
        self.left -= n as u64;
        Ok(n)
    }
}

/// Everything that `reader` has, unless it is more than `max` bytes.
fn read_limited(reader: impl Read, max: u64) -> anyhow::Result<Vec<u8>> {
    let mut data = Vec::new();
    reader.take(max + 1).read_to_end(&mut data)?;
    if data.len() as u64 > max {
        bail!("a file is larger than {max} bytes");
    }
    Ok(data)
}

/// Calls `visit` with the path and the contents of each file of the gzipped
/// tarball whose extension is one of `extensions`.
///
/// The tarball is trusted for nothing: how much it unpacks to, how many files
/// it has and how large each wanted file is are all limited. Nothing is written
/// to disk here, and the work is blocking: run it with `spawn_blocking`, not on
/// the threads of the async runtime.
pub fn for_each_file(
    tar_gz: &[u8],
    extensions: &[&str],
    visit: impl FnMut(&Path, Vec<u8>) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    for_each_file_within(TarLimits::DEFAULT, tar_gz, extensions, visit)
}

pub fn for_each_file_within(
    limits: TarLimits,
    tar_gz: &[u8],
    extensions: &[&str],
    mut visit: impl FnMut(&Path, Vec<u8>) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    let decoder = libflate::gzip::Decoder::new(tar_gz)?;
    let limited = LimitedReader {
        inner: decoder,
        left: limits.unpacked,
    };
    let mut archive = tar::Archive::new(limited);
    for (seen, entry) in archive.entries()?.enumerate() {
        if seen >= limits.entries {
            bail!("the tarball has more than {} entries", limits.entries);
        }
        let mut entry = entry?;
        let path = entry.path()?.into_owned();
        let wanted = path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| extensions.contains(&ext));
        if wanted {
            let data = read_limited(&mut entry, limits.entry)
                .with_context(|| format!("{}", path.display()))?;
            visit(&path, data)?;
        }
    }
    Ok(())
}

/// The sources that failed, kept to be told together: one of them failing must
/// neither stop the others nor go unsaid.
#[derive(Default)]
pub struct Failures(Vec<(String, anyhow::Error)>);

impl Failures {
    pub fn push(&mut self, source: impl Into<String>, error: anyhow::Error) {
        self.0.push((source.into(), error));
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Nothing failed, or the failures are told. They are an error unless
    /// `allow_partial` says that a part of the sources is enough.
    pub fn finish(self, what: &str, allow_partial: bool) -> anyhow::Result<()> {
        if self.0.is_empty() {
            return Ok(());
        }
        let mut report = format!("{what}: {} source(s) failed", self.0.len());
        for (source, error) in &self.0 {
            report.push_str(&format!("\n  {source}: {error:#}"));
        }
        if allow_partial {
            log::error!("{report}");
            Ok(())
        } else {
            bail!("{report}\n(set {ALLOW_PARTIAL_VAR}=1 to go on without them)")
        }
    }
}

pub const ALLOW_PARTIAL_VAR: &str = "SYNC_COLOR_SCHEMES_ALLOW_PARTIAL";

pub fn allow_partial() -> bool {
    std::env::var(ALLOW_PARTIAL_VAR).is_ok_and(|value| value == "1")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn url(text: &str) -> reqwest::Url {
        reqwest::Url::parse(text).unwrap()
    }

    #[test]
    fn the_hosts_of_the_sources_are_allowed() {
        for ok in [
            "https://github.com/catppuccin/onlyterm/tarball/main",
            "https://codeload.github.com/x/y/legacy.tar.gz/refs/heads/main",
            "https://raw.githubusercontent.com/Gogh-Co/Gogh/master/data/themes.json",
            "https://api.github.com/repos/a/b/git/trees/master?recursive=1",
            "https://codeberg.org/anhsirk0/onlyterm-themes/archive/main.tar.gz",
        ] {
            check_url(&url(ok)).unwrap_or_else(|err| panic!("{ok}: {err}"));
        }
    }

    /// A source list, or a redirect, that points elsewhere is not followed.
    #[test]
    fn other_places_are_not_fetched() {
        for bad in [
            "http://github.com/a/b",
            "https://evil.example/a",
            "https://github.com.evil.example/a",
            "https://evilgithub.com/a",
            "https://user:pass@github.com/a",
            "https://github.com:8443/a",
            "https://127.0.0.1/a",
            "https://[::1]/a",
            "https://169.254.169.254/latest/meta-data",
            "ftp://github.com/a",
            "file:///etc/passwd",
        ] {
            assert!(check_url(&url(bad)).is_err(), "{bad} was allowed");
        }
        assert!(check_url_str("not a url").is_err());
    }

    fn tar_gz(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut builder = tar::Builder::new(Vec::new());
        for (path, data) in files {
            let mut header = tar::Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder.append_data(&mut header, path, *data).unwrap();
        }
        let tar = builder.into_inner().unwrap();
        let mut encoder = libflate::gzip::Encoder::new(Vec::new()).unwrap();
        encoder.write_all(&tar).unwrap();
        encoder.finish().into_result().unwrap()
    }

    fn collect(tar_gz: &[u8], extensions: &[&str]) -> anyhow::Result<Vec<(String, Vec<u8>)>> {
        let mut found = vec![];
        for_each_file(tar_gz, extensions, |path, data| {
            found.push((path.to_string_lossy().into_owned(), data));
            Ok(())
        })?;
        Ok(found)
    }

    #[test]
    fn the_wanted_files_of_a_tarball_are_visited() {
        let archive = tar_gz(&[
            ("repo/a.yaml", b"one"),
            ("repo/b.txt", b"skipped"),
            ("repo/dir/c.yml", b"three"),
        ]);
        let found = collect(&archive, &["yaml", "yml"]).unwrap();
        assert_eq!(
            found,
            vec![
                ("repo/a.yaml".to_string(), b"one".to_vec()),
                ("repo/dir/c.yml".to_string(), b"three".to_vec()),
            ]
        );
    }

    fn collect_within(
        limits: TarLimits,
        tar_gz: &[u8],
        extensions: &[&str],
    ) -> anyhow::Result<usize> {
        let mut count = 0;
        for_each_file_within(limits, tar_gz, extensions, |_, _| {
            count += 1;
            Ok(())
        })?;
        Ok(count)
    }

    const SMALL: TarLimits = TarLimits {
        unpacked: 1 << 20,
        entry: 1 << 10,
        entries: 3,
    };

    #[test]
    fn a_file_larger_than_the_limit_is_an_error() {
        let big = vec![b'x'; SMALL.entry as usize + 1];
        let archive = tar_gz(&[("repo/big.yaml", &big)]);
        let err = collect_within(SMALL, &archive, &["yaml"]).unwrap_err();
        assert!(format!("{err:#}").contains("larger than"), "{err:#}");

        // The same file is not read at all when it is not wanted.
        assert_eq!(collect_within(SMALL, &archive, &["toml"]).unwrap(), 0);

        // And the file at the limit is fine.
        let fits = vec![b'x'; SMALL.entry as usize];
        let archive = tar_gz(&[("repo/fits.yaml", &fits)]);
        assert_eq!(collect_within(SMALL, &archive, &["yaml"]).unwrap(), 1);
    }

    /// A small tarball that unpacks to far more than it says: the unpacked
    /// size is limited, not the size of the download.
    #[test]
    fn a_tarball_that_unpacks_to_too_much_is_an_error() {
        let chunk = vec![0u8; 64 << 10];
        let files: Vec<(String, &[u8])> = (0..32)
            .map(|index| (format!("repo/f{index}.bin"), chunk.as_slice()))
            .collect();
        let files: Vec<(&str, &[u8])> = files
            .iter()
            .map(|(name, data)| (name.as_str(), *data))
            .collect();
        let archive = tar_gz(&files);
        // Zeros pack well: 2 MiB unpacked, a few KiB downloaded.
        assert!(archive.len() < (64 << 10), "{} bytes", archive.len());

        let limits = TarLimits {
            unpacked: 1 << 20,
            entry: 1 << 10,
            entries: 1000,
        };
        let err = collect_within(limits, &archive, &["yaml"]).unwrap_err();
        assert!(
            format!("{err:#}").contains("larger than the limit"),
            "{err:#}"
        );

        let roomy = TarLimits {
            unpacked: 4 << 20,
            ..limits
        };
        assert_eq!(collect_within(roomy, &archive, &["yaml"]).unwrap(), 0);
    }

    #[test]
    fn a_tarball_with_too_many_entries_is_an_error() {
        let files: Vec<(String, &[u8])> = (0..4)
            .map(|i| (format!("repo/f{i}.yaml"), &b"x"[..]))
            .collect();
        let files: Vec<(&str, &[u8])> = files
            .iter()
            .map(|(name, data)| (name.as_str(), *data))
            .collect();
        let archive = tar_gz(&files);

        let err = collect_within(SMALL, &archive, &["yaml"]).unwrap_err();
        assert!(
            format!("{err:#}").contains("more than 3 entries"),
            "{err:#}"
        );

        let three = tar_gz(&files[..3]);
        assert_eq!(collect_within(SMALL, &three, &["yaml"]).unwrap(), 3);
    }

    #[test]
    fn a_reader_that_is_cut_short_is_an_error_not_an_end() {
        let mut reader = LimitedReader {
            inner: std::io::repeat(7),
            left: 10,
        };
        let mut buf = [0u8; 4];
        assert_eq!(reader.read(&mut buf).unwrap(), 4);
        assert_eq!(reader.read(&mut buf).unwrap(), 4);
        assert_eq!(reader.read(&mut buf).unwrap(), 2);
        assert!(reader.read(&mut buf).is_err());
    }

    #[test]
    fn failures_are_told_together_or_allowed() {
        let mut failures = Failures::default();
        assert!(failures.is_empty());
        failures.push("https://github.com/a/b", anyhow::anyhow!("404"));
        failures.push("https://github.com/c/d", anyhow::anyhow!("timed out"));
        assert!(!failures.is_empty());

        let err = failures.finish("sync base16", false).unwrap_err();
        let text = format!("{err}");
        assert!(text.contains("2 source(s) failed"), "{text}");
        assert!(text.contains("https://github.com/a/b: 404"), "{text}");
        assert!(text.contains("https://github.com/c/d: timed out"), "{text}");
        assert!(text.contains(ALLOW_PARTIAL_VAR), "{text}");

        let mut failures = Failures::default();
        failures.push("https://github.com/a/b", anyhow::anyhow!("404"));
        failures.finish("sync base16", true).unwrap();

        Failures::default().finish("sync base16", false).unwrap();
    }
}
