use crate::domain::ClientDomainConfig;
use anyhow::{anyhow, bail, Context};
use async_trait::async_trait;
use onlyterm_config::{UnixDomain, UnixTarget};
use onlyterm_mux::connui::ConnectionUI;
use onlyterm_uds::UnixStream;
use smol::prelude::*;
use smol::Async;
use std::marker::Unpin;

#[cfg(windows)]
use filedescriptor::OwnedHandle;

#[cfg(windows)]
use super::windows_job::assign_to_kill_on_close_job;

/// Helper type to return both a stream and an optional job handle from
/// unix_connect_with_retry. On Windows, the job handle must be kept alive
/// for the child to live; on other platforms, there is no job handle.
#[cfg(windows)]
type ConnectResult = (UnixStream, Option<OwnedHandle>);

/// On non-Windows platforms, we only return the stream.
#[cfg(not(windows))]
type ConnectResult = UnixStream;

pub fn unix_connect_with_retry(
    target: &UnixTarget,
    just_spawned: bool,
    max_attempts: Option<u64>,
) -> anyhow::Result<ConnectResult> {
    let mut error = None;

    if just_spawned {
        std::thread::sleep(std::time::Duration::from_millis(200));
    }

    let max_attempts = max_attempts.unwrap_or(10);

    for iter in 0..max_attempts {
        if iter > 0 {
            std::thread::sleep(std::time::Duration::from_millis(iter * 50));
        }
        match target {
            UnixTarget::Socket(path) => match UnixStream::connect(path) {
                Ok(stream) => {
                    #[cfg(windows)]
                    return Ok((stream, None));
                    #[cfg(not(windows))]
                    return Ok(stream);
                }
                Err(err) => {
                    error =
                        Some(Err(err).with_context(|| format!("connecting to {}", path.display())))
                }
            },
            UnixTarget::Proxy { argv, env } => {
                let mut cmd = std::process::Command::new(&argv[0]);
                cmd.args(&argv[1..]);
                // Layered on top of the inherited environment rather than
                // replacing it: the child still needs PATH and the rest to
                // start a shell at all.
                cmd.envs(env);

                // Without this, Windows allocates a brand new visible
                // console window for the child, because it's a
                // console-subsystem binary (onlyterm-mux-server.exe) being
                // spawned from a console-less GUI parent -- confirmed by
                // live testing (a real cmd-style window flashed up on
                // screen every time a proxy_command child was spawned).
                // The proxy_command child only ever talks over the
                // stdin/stdout socketpair below; it has no legitimate use
                // for a visible console.
                #[cfg(windows)]
                {
                    use std::os::windows::process::CommandExt;
                    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                    cmd.creation_flags(CREATE_NO_WINDOW);
                }

                let (a, b) = filedescriptor::socketpair()?;

                cmd.stdin(b.as_stdio()?);
                cmd.stdout(b.as_stdio()?);
                cmd.stderr(std::process::Stdio::inherit());
                let mut child = cmd
                    .spawn()
                    .with_context(|| format!("spawning proxy command {:?}", argv))?;

                // Put the non-elevated proxy_command child into a Job Object
                // configured with JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE. This ensures
                // that if the GUI dies (even via TerminateProcess where no user-space
                // cleanup runs), the kernel will force-kill the child. This is a
                // defense-in-depth mechanism; the child already exits when its client
                // goes away (see wait_for_single_pane_shutdown in mux-server), but a
                // wedged child stuck in a blocking syscall cannot respond to that
                // signal.
                //
                // The job handle is returned to the caller and must be kept alive
                // for as long as the connection to this child should exist. When the
                // handle is dropped, the kernel kills the child.
                #[cfg(windows)]
                let job = assign_to_kill_on_close_job(&child, &format!("{:?}", cmd));
                #[cfg(not(windows))]
                let job = None;

                error.take();

                // Grace period to detect whether connection failed
                for _ in 0..5 {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                    match child.try_wait() {
                        Ok(Some(status)) => {
                            error = Some(Err(anyhow!(
                                "{:?} exited already with status {:?}",
                                cmd,
                                status
                            )));
                            continue;
                        }
                        Ok(None) => {
                            error.take();
                        }
                        Err(err) => {
                            error = Some(
                                Err(err).context(format!("spawning proxy command {:?}", argv)),
                            );
                            continue;
                        }
                    }
                }

                if error.is_none() {
                    // SAFETY: `a.into_raw_socket()` yields an owned, valid socket;
                    // `from_raw_socket` takes sole ownership of it and it is not
                    // used or closed elsewhere.
                    unsafe {
                        use std::os::windows::io::{FromRawSocket, IntoRawSocket};
                        let stream = UnixStream::from_raw_socket(a.into_raw_socket());
                        #[cfg(windows)]
                        return Ok((stream, job));
                        #[cfg(not(windows))]
                        return Ok(stream);
                    }
                }
            }
        }
    }

    error.expect("only get here after at least one connection attempt failed")
}

#[async_trait(?Send)]
pub trait AsyncReadAndWrite: Unpin + AsyncRead + AsyncWrite + std::fmt::Debug + Send {
    #[must_use = "The returned future must be awaited to wait for readable data"]
    async fn wait_for_readable(&self) -> anyhow::Result<()>;
}

#[async_trait(?Send)]
impl<T> AsyncReadAndWrite for Async<T>
where
    T: std::fmt::Debug,
    T: std::io::Write,
    T: std::io::Read,
    T: Send,
    T: async_io::IoSafe,
{
    async fn wait_for_readable(&self) -> anyhow::Result<()> {
        Ok(self.readable().await?)
    }
}

#[derive(Debug)]
pub struct Reconnectable {
    pub config: ClientDomainConfig,
    stream: Option<Box<dyn AsyncReadAndWrite>>,
    #[cfg(windows)]
    /// Job handle for the proxy_command child process, if any.
    /// Keeping this handle alive ensures the child lives; dropping it
    /// (e.g., when the GUI process dies) triggers JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
    /// and the kernel force-kills the child and any descendants.
    proxy_child_job: Option<OwnedHandle>,
}

impl Reconnectable {
    pub fn new(config: ClientDomainConfig, stream: Option<Box<dyn AsyncReadAndWrite>>) -> Self {
        Self {
            config,
            stream,
            #[cfg(windows)]
            proxy_child_job: None,
        }
    }

    pub fn take_stream(&mut self) -> Option<Box<dyn AsyncReadAndWrite>> {
        self.stream.take()
    }

    pub fn is_local(&mut self) -> bool {
        matches!(&self.config, ClientDomainConfig::Unix(_))
    }

    pub fn reconnectable(&mut self) -> bool {
        match &self.config {
            // It doesn't make sense to reconnect to a unix socket; we only
            // get disconnected it it dies, so respawning it would not preserve
            // the set of tabs and we'd have confusing and inconsistent state
            ClientDomainConfig::Unix(_) => false,
        }
    }

    pub(super) fn connect(
        &mut self,
        initial: bool,
        ui: &mut ConnectionUI,
        no_auto_start: bool,
    ) -> anyhow::Result<()> {
        match self.config.clone() {
            ClientDomainConfig::Unix(unix_dom) => {
                self.unix_connect(unix_dom, initial, ui, no_auto_start)
            }
        }
    }

    fn unix_connect(
        &mut self,
        unix_dom: UnixDomain,
        initial: bool,
        ui: &mut ConnectionUI,
        no_auto_start: bool,
    ) -> anyhow::Result<()> {
        let target = unix_dom.target();
        ui.output_str(&format!("Connect to {:?}\n", target));
        log::trace!("connect to {:?}", target);

        let max_attempts = if no_auto_start { Some(1) } else { None };

        let (stream, job) = match unix_connect_with_retry(&target, false, max_attempts) {
            #[cfg(windows)]
            Ok((stream, job)) => (stream, job),
            #[cfg(not(windows))]
            Ok(stream) => (stream, None),
            Err(e) => {
                if no_auto_start || unix_dom.no_serve_automatically || !initial {
                    bail!("failed to connect to {:?}: {}", target, e);
                }
                log::warn!(
                    "While connecting to {:?}: {}.  Will try spawning the server.",
                    target,
                    e
                );
                ui.output_str(&format!("Error: {}.  Will try spawning server.\n", e));

                let argv = unix_dom.serve_command()?;

                let mut cmd = std::process::Command::new(&argv[0]);
                cmd.args(&argv[1..]);

                log::warn!("Running: {:?}", cmd);
                ui.output_str(&format!("Running: {:?}\n", cmd));

                let child = cmd
                    .spawn()
                    .with_context(|| format!("while spawning {:?}", cmd))?;
                std::thread::spawn(move || match child.wait_with_output() {
                    Ok(out) => {
                        if let Ok(stdout) = std::str::from_utf8(&out.stdout) {
                            if !stdout.is_empty() {
                                log::warn!("stdout: {}", stdout);
                            }
                        }
                        if let Ok(stderr) = std::str::from_utf8(&out.stderr) {
                            if !stderr.is_empty() {
                                log::warn!("stderr: {}", stderr);
                            }
                        }
                    }
                    Err(err) => {
                        log::error!("spawn: {:#}", err);
                    }
                });

                let (stream, job) =
                    unix_connect_with_retry(&target, true, None).with_context(|| {
                        format!("(after spawning server) failed to connect to {:?}", target)
                    })?;
                #[cfg(windows)]
                let (stream, job) = (stream, job);
                #[cfg(not(windows))]
                let (stream, job) = (stream, None);
                (stream, job)
            }
        };

        // Store the job handle in Reconnectable so it lives as long as the connection.
        #[cfg(windows)]
        {
            self.proxy_child_job = job;
        }

        ui.output_str("Connected!\n");
        stream.set_read_timeout(Some(unix_dom.read_timeout))?;
        stream.set_write_timeout(Some(unix_dom.write_timeout))?;
        let stream: Box<dyn AsyncReadAndWrite> = Box::new(Async::new(stream)?);
        self.stream.replace(stream);
        Ok(())
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use std::collections::HashMap;

    /// The environment of a proxy command holds tokens and credentials (see
    /// `UnixTarget::Proxy`); a failure to start it is reported with its command
    /// line only, never with those values.
    #[test]
    fn a_proxy_that_cannot_start_does_not_report_its_environment() {
        let target = UnixTarget::Proxy {
            argv: vec!["onlyterm-no-such-proxy-program".to_string()],
            env: HashMap::from([("PROXY_TOKEN".to_string(), "hunter2-secret".to_string())]),
        };
        let err = match unix_connect_with_retry(&target, false, Some(1)) {
            Err(err) => err,
            Ok(_) => panic!("a missing program cannot be started"),
        };
        let text = format!("{err:#}");
        assert!(text.contains("onlyterm-no-such-proxy-program"), "{text}");
        assert!(!text.contains("hunter2-secret"), "{text}");
        assert!(!text.contains("PROXY_TOKEN"), "{text}");
    }
}
