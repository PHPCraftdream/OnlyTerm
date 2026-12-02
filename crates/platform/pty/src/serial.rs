//! This module implements a serial port based tty.
//! This is a bit different from the other implementations in that
//! we cannot explicitly spawn a process into the serial connection,
//! so we can only use a `CommandBuilder::new_default_prog` with the
//! `openpty` method.
//! On most (all?) systems, attempting to open multiple instances of
//! the same serial port will fail.
use crate::{
    Child, ChildKiller, CommandBuilder, ExitStatus, MasterPty, PtyPair, PtySize, PtySystem,
    SlavePty,
};
use anyhow::{ensure, Context};
use filedescriptor::FileDescriptor;
use serial2::{CharSize, FlowControl, Parity, SerialPort, StopBits};
use std::cell::RefCell;
use std::ffi::{OsStr, OsString};
use std::io::{Read, Result as IoResult, Write};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;

type Handle = Arc<SerialPort>;

/// How often `SerialChild::wait` checks that the device is still there.
const DEVICE_CHECK_INTERVAL: Duration = Duration::from_secs(5);

/// How the pane's use of the port ended, once it has: the pane was closed (exit
/// code 0) or the device went away (1). Whichever comes first is kept, and is
/// the one answer for `SerialChild::wait`, `try_wait` and the reader. It wakes
/// them, so they let go of the port and the same device can be opened again.
#[derive(Default)]
struct Closed {
    exit: Mutex<Option<u32>>,
    wake: Condvar,
    /// Threads that are blocked in `wait` (tests wait for this to be sure).
    #[cfg(test)]
    waiting: std::sync::atomic::AtomicUsize,
}

impl Closed {
    /// Ends the use of the port with `code`, unless it has ended already.
    /// Returns the exit code that stands.
    fn finish(&self, code: u32) -> u32 {
        let mut exit = self.exit.lock().unwrap_or_else(PoisonError::into_inner);
        let code = *exit.get_or_insert(code);
        drop(exit);
        self.wake.notify_all();
        code
    }

    fn close(&self) {
        self.finish(0);
    }

    fn status(&self) -> Option<u32> {
        *self.exit.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn is_closed(&self) -> bool {
        self.status().is_some()
    }

    /// Waits up to `timeout` for the end; returns its exit code if it came.
    fn wait(&self, timeout: Duration) -> Option<u32> {
        let exit = self.exit.lock().unwrap_or_else(PoisonError::into_inner);
        // Counted while the mutex is held: whoever sees the count, and then
        // takes the mutex, finds this thread blocked in the wait below.
        #[cfg(test)]
        self.waiting
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let (exit, _) = self
            .wake
            .wait_timeout_while(exit, timeout, |exit| exit.is_none())
            .unwrap_or_else(PoisonError::into_inner);
        *exit
    }
}

/// Reads with `read` until data arrives. A timeout (0 bytes) or `WouldBlock`
/// tries again. A closed pane reads as end of file, and is checked before every
/// attempt, so a device that keeps sending (or keeps timing out) cannot hold
/// the port after the pane is closed.
fn read_until_closed(
    closed: &Closed,
    buf: &mut [u8],
    mut read: impl FnMut(&mut [u8]) -> IoResult<usize>,
) -> IoResult<usize> {
    if buf.is_empty() {
        return Ok(0);
    }
    loop {
        if closed.is_closed() {
            return Ok(0);
        }
        match read(buf) {
            Ok(0) => {}
            Ok(size) => return Ok(size),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(e) => {
                log::error!("serial read error: {}", e);
                return Err(e);
            }
        }
    }
}

/// What `SerialChild::wait` asks of the device: an error means it has gone away.
trait CarrierDetect: Send + Sync + 'static {
    fn check(&self) -> IoResult<()>;
}

impl CarrierDetect for SerialPort {
    fn check(&self) -> IoResult<()> {
        // The carrier detect value itself is discarded; only an error counts.
        self.read_cd().map(drop)
    }
}

/// Ends with 0 when the pane is closed, with 1 when `check` reports that the
/// device has gone away (eg. an unplugged USB serial adapter). The end is kept
/// in `closed`, so that `try_wait` and the reader see it too.
fn wait_for_close(
    closed: &Closed,
    interval: Duration,
    mut check: impl FnMut() -> IoResult<()>,
) -> ExitStatus {
    loop {
        if let Some(code) = closed.wait(interval) {
            return ExitStatus::with_exit_code(code);
        }
        if let Err(err) = check() {
            log::error!("Error reading carrier detect: {:#}", err);
            return ExitStatus::with_exit_code(closed.finish(1));
        }
    }
}

pub struct SerialTty {
    port: OsString,
    baud: u32,
    char_size: CharSize,
    parity: Parity,
    stop_bits: StopBits,
    flow_control: FlowControl,
}

impl SerialTty {
    pub fn new<T: AsRef<OsStr> + ?Sized>(port: &T) -> Self {
        Self {
            port: port.as_ref().to_owned(),
            baud: 9600,
            char_size: CharSize::Bits8,
            parity: Parity::None,
            stop_bits: StopBits::One,
            flow_control: FlowControl::XonXoff,
        }
    }

    pub fn set_baud_rate(&mut self, baud: u32) {
        self.baud = baud;
    }

    pub fn set_char_size(&mut self, char_size: CharSize) {
        self.char_size = char_size;
    }

    pub fn set_parity(&mut self, parity: Parity) {
        self.parity = parity;
    }

    pub fn set_stop_bits(&mut self, stop_bits: StopBits) {
        self.stop_bits = stop_bits;
    }

    pub fn set_flow_control(&mut self, flow_control: FlowControl) {
        self.flow_control = flow_control;
    }
}

impl PtySystem for SerialTty {
    fn openpty(&self, _size: PtySize) -> anyhow::Result<PtyPair> {
        let mut port = SerialPort::open(&self.port, self.baud)
            .with_context(|| format!("openpty on serial port {:?}", self.port))?;

        let mut settings = port.get_configuration()?;
        settings.set_raw();
        settings.set_baud_rate(self.baud)?;
        settings.set_char_size(self.char_size);
        settings.set_flow_control(self.flow_control);
        settings.set_parity(self.parity);
        settings.set_stop_bits(self.stop_bits);
        log::debug!("serial settings: {:#?}", port.get_configuration());
        port.set_configuration(&settings)?;

        // The timeout needs to be rather short because, at least on Windows,
        // a read with a long timeout will block a concurrent write from
        // happening.  In onlyterm we tend to have a thread looping on read
        // while writes happen occasionally from the gui thread, and if we
        // make this timeout too long we can block the gui thread.
        port.set_read_timeout(Duration::from_millis(50))?;
        port.set_write_timeout(Duration::from_millis(50))?;

        let port: Handle = Arc::new(port);
        let closed = Arc::new(Closed::default());

        Ok(PtyPair {
            slave: Box::new(Slave {
                port: Arc::clone(&port),
                closed: Arc::clone(&closed),
            }),
            master: Box::new(Master {
                port,
                closed,
                took_writer: RefCell::new(false),
            }),
        })
    }
}

struct Slave {
    port: Handle,
    closed: Arc<Closed>,
}

impl SlavePty for Slave {
    fn spawn_command(&self, cmd: CommandBuilder) -> anyhow::Result<Box<dyn Child + Send + Sync>> {
        ensure!(
            cmd.is_default_prog(),
            "can only use default prog commands with serial tty implementations"
        );
        Ok(Box::new(SerialChild {
            port: Arc::clone(&self.port),
            closed: Arc::clone(&self.closed),
            poll_interval: DEVICE_CHECK_INTERVAL,
        }))
    }
}

/// There isn't really a child process on the end of the serial connection:
/// killing it closes the pane's use of the port.
struct SerialChild<D: CarrierDetect = SerialPort> {
    port: Arc<D>,
    closed: Arc<Closed>,
    /// How often `wait` checks that the device is still there.
    poll_interval: Duration,
}

// An anemic impl of Debug to satisfy some indirect trait bounds
impl<D: CarrierDetect> std::fmt::Debug for SerialChild<D> {
    fn fmt(&self, fmt: &mut std::fmt::Formatter) -> Result<(), std::fmt::Error> {
        fmt.debug_struct("SerialChild").finish()
    }
}

impl<D: CarrierDetect> Child for SerialChild<D> {
    fn try_wait(&mut self) -> IoResult<Option<ExitStatus>> {
        Ok(self.closed.status().map(ExitStatus::with_exit_code))
    }

    fn wait(&mut self) -> IoResult<ExitStatus> {
        // There isn't really a child process to wait for,
        // as the serial connection never really "dies",
        // however, for something like a USB serial port,
        // if it is unplugged then it logically is terminated.
        // We read the CD (carrier detect) signal periodically
        // to see if the device has gone away: we actually discard
        // the CD value itself and just look for an error state.
        // We could potentially also decide to call CD==false the
        // same thing as the "child" completing.
        let port = &self.port;
        Ok(wait_for_close(&self.closed, self.poll_interval, || {
            port.check()
        }))
    }

    fn process_id(&self) -> Option<u32> {
        None
    }

    #[cfg(windows)]
    fn as_raw_handle(&self) -> Option<std::os::windows::io::RawHandle> {
        None
    }
}

impl<D: CarrierDetect> ChildKiller for SerialChild<D> {
    fn kill(&mut self) -> IoResult<()> {
        self.closed.close();
        Ok(())
    }

    fn clone_killer(&self) -> Box<dyn ChildKiller + Send + Sync> {
        Box::new(SerialChildKiller {
            closed: Arc::clone(&self.closed),
        })
    }
}

struct SerialChildKiller {
    closed: Arc<Closed>,
}

impl std::fmt::Debug for SerialChildKiller {
    fn fmt(&self, fmt: &mut std::fmt::Formatter) -> Result<(), std::fmt::Error> {
        fmt.debug_struct("SerialChildKiller").finish()
    }
}

impl ChildKiller for SerialChildKiller {
    fn kill(&mut self) -> IoResult<()> {
        self.closed.close();
        Ok(())
    }

    fn clone_killer(&self) -> Box<dyn ChildKiller + Send + Sync> {
        Box::new(SerialChildKiller {
            closed: Arc::clone(&self.closed),
        })
    }
}

struct Master {
    port: Handle,
    closed: Arc<Closed>,
    took_writer: RefCell<bool>,
}

struct MasterWriter {
    port: Handle,
}

impl Write for MasterWriter {
    fn write(&mut self, buf: &[u8]) -> Result<usize, std::io::Error> {
        self.port.write(buf)
    }

    fn flush(&mut self) -> Result<(), std::io::Error> {
        self.port.flush()
    }
}

impl MasterPty for Master {
    fn resize(&self, _size: PtySize) -> anyhow::Result<()> {
        // Serial ports have no concept of size
        Ok(())
    }

    fn get_size(&self) -> anyhow::Result<PtySize> {
        // Serial ports have no concept of size
        Ok(PtySize::default())
    }

    fn try_clone_reader(&self) -> anyhow::Result<Box<dyn std::io::Read + Send>> {
        // We rely on the fact that SystemPort implements the traits
        // that expose the underlying file descriptor, and that direct
        // reads from that return the raw data that we want
        let fd = FileDescriptor::dup(&*self.port)?;
        Ok(Box::new(Reader {
            fd,
            closed: Arc::clone(&self.closed),
        }))
    }

    fn interrupts_on_close(&self) -> bool {
        false
    }

    fn take_writer(&self) -> anyhow::Result<Box<dyn std::io::Write + Send>> {
        if *self.took_writer.borrow() {
            anyhow::bail!("cannot take writer more than once");
        }
        *self.took_writer.borrow_mut() = true;
        let port = Arc::clone(&self.port);
        Ok(Box::new(MasterWriter { port }))
    }
}

struct Reader {
    fd: FileDescriptor,
    closed: Arc<Closed>,
}

impl Read for Reader {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, std::io::Error> {
        // On windows, this self.fd.read will block for up to the time we set
        // as the timeout when we set up the port, but on unix it will
        // never block.
        let fd = &mut self.fd;
        read_until_closed(&self.closed, buf, |buf| fd.read(buf))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Blocks until `count` threads are waiting in `closed.wait`, so a test
    /// that closes next is sure to wake them rather than be seen on arrival.
    fn wait_until_waiting(closed: &Closed, count: usize) {
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while closed.waiting.load(std::sync::atomic::Ordering::SeqCst) < count {
            assert!(
                std::time::Instant::now() < deadline,
                "nobody started waiting"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn closing_wakes_a_wait_that_is_already_blocked() {
        let closed = Arc::new(Closed::default());
        let (done, finished) = std::sync::mpsc::channel();
        {
            let closed = Arc::clone(&closed);
            std::thread::spawn(move || {
                let status = wait_for_close(&closed, Duration::from_secs(3600), || Ok(()));
                done.send(status.exit_code()).ok();
            });
        }
        wait_until_waiting(&closed, 1);
        closed.close();
        // Bounded: without the wake-up this fails instead of hanging. The poll
        // interval is an hour, so a poll cannot stand in for the wake-up.
        assert_eq!(finished.recv_timeout(Duration::from_secs(30)), Ok(0));
    }

    #[test]
    fn a_failing_device_check_ends_the_wait_with_an_error() {
        let closed = Closed::default();
        let status = wait_for_close(&closed, Duration::from_millis(1), || {
            Err(std::io::Error::other("gone"))
        });
        assert!(!status.success());
    }

    struct Device {
        gone: std::sync::atomic::AtomicBool,
    }

    impl Device {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                gone: std::sync::atomic::AtomicBool::new(false),
            })
        }
    }

    impl CarrierDetect for Device {
        fn check(&self) -> IoResult<()> {
            if self.gone.load(std::sync::atomic::Ordering::SeqCst) {
                Err(std::io::Error::other("unplugged"))
            } else {
                Ok(())
            }
        }
    }

    fn child(device: &Arc<Device>) -> SerialChild<Device> {
        SerialChild {
            port: Arc::clone(device),
            closed: Arc::new(Closed::default()),
            // A poll must not be what ends a wait in these tests.
            poll_interval: Duration::from_secs(3600),
        }
    }

    #[test]
    fn a_new_child_has_not_exited() {
        let mut child = child(&Device::new());
        assert!(child.try_wait().unwrap().is_none());
    }

    #[test]
    fn killing_the_child_marks_it_exited() {
        let mut child = child(&Device::new());
        child.kill().unwrap();
        let status = child.try_wait().unwrap().expect("exited");
        assert!(status.success());
    }

    #[test]
    fn a_killer_split_off_the_child_ends_a_blocked_wait() {
        let mut child = child(&Device::new());
        let mut killer = child.clone_killer();
        let closed = Arc::clone(&child.closed);
        let (done, finished) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            done.send(child.wait().map(|status| status.success())).ok();
        });
        wait_until_waiting(&closed, 1);
        killer.kill().unwrap();
        let waited = finished.recv_timeout(Duration::from_secs(30));
        assert!(waited.expect("wait ended").unwrap());
    }

    #[test]
    fn a_killer_cloned_from_a_killer_still_closes_the_child() {
        let mut child = child(&Device::new());
        let mut second = child.clone_killer().clone_killer();
        second.kill().unwrap();
        assert!(child.try_wait().unwrap().is_some());
    }

    #[test]
    fn an_unplugged_device_ends_wait_with_an_error_status() {
        let device = Device::new();
        device.gone.store(true, std::sync::atomic::Ordering::SeqCst);
        let closed = Closed::default();
        let status = wait_for_close(&closed, Duration::from_millis(1), || device.check());
        assert!(!status.success());
    }

    /// `wait` and `try_wait` give the same answer: the exit status of an
    /// unplugged device is kept, not lost once `wait` returned it.
    #[test]
    fn an_unplugged_device_is_reported_by_try_wait_after_wait() {
        let device = Device::new();
        let mut child = child(&device);
        child.poll_interval = Duration::from_millis(1);
        assert!(child.try_wait().unwrap().is_none());

        device.gone.store(true, std::sync::atomic::Ordering::SeqCst);
        let waited = child.wait().unwrap();
        assert!(!waited.success());

        let polled = child.try_wait().unwrap().expect("the end is kept");
        assert_eq!(polled.exit_code(), waited.exit_code());
        assert!(!polled.success());
    }

    #[test]
    fn a_close_before_the_device_goes_keeps_the_clean_status() {
        let device = Device::new();
        let mut child = child(&device);
        child.poll_interval = Duration::from_millis(1);
        child.kill().unwrap();
        device.gone.store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(child.wait().unwrap().success());
        assert!(child.try_wait().unwrap().unwrap().success());
    }

    #[test]
    fn a_closed_signal_stays_closed() {
        let closed = Closed::default();
        assert!(!closed.is_closed());
        closed.close();
        assert!(closed.is_closed());
        assert_eq!(closed.wait(Duration::from_secs(3600)), Some(0));
    }

    #[test]
    fn the_first_end_stands() {
        let closed = Closed::default();
        assert_eq!(closed.finish(1), 1);
        assert_eq!(closed.finish(0), 1);
        closed.close();
        assert_eq!(closed.status(), Some(1));

        let closed = Closed::default();
        closed.close();
        assert_eq!(closed.finish(1), 0);
        assert_eq!(closed.status(), Some(0));
    }

    #[test]
    fn reading_into_an_empty_buffer_returns_at_once() {
        let closed = Closed::default();
        let n = read_until_closed(&closed, &mut [], |_| panic!("must not read"));
        assert_eq!(n.unwrap(), 0);
    }

    #[test]
    fn a_read_timeout_is_retried_until_data_arrives() {
        let closed = Closed::default();
        let mut replies = vec![Ok(0), Err(std::io::ErrorKind::WouldBlock.into()), Ok(0)];
        let mut buf = [0u8; 4];
        let n = read_until_closed(&closed, &mut buf, |_| match replies.pop() {
            Some(reply) => reply,
            None => Ok(3),
        });
        assert_eq!(n.unwrap(), 3);
        assert!(replies.is_empty());
    }

    #[test]
    fn a_read_timeout_after_the_pane_closed_is_end_of_file() {
        let closed = Closed::default();
        let mut timeouts = 0;
        let mut buf = [0u8; 4];
        let n = read_until_closed(&closed, &mut buf, |_| {
            timeouts += 1;
            if timeouts == 3 {
                closed.close();
            }
            Ok(0)
        });
        assert_eq!(n.unwrap(), 0);
        assert_eq!(timeouts, 3);
    }

    #[test]
    fn data_then_close_ends_the_next_read_without_reading_again() {
        let closed = Closed::default();
        let mut buf = [0u8; 4];
        let first = read_until_closed(&closed, &mut buf, |_| Ok(2));
        assert_eq!(first.unwrap(), 2);
        closed.close();
        let next = read_until_closed(&closed, &mut buf, |_| panic!("must not read"));
        assert_eq!(next.unwrap(), 0);
    }

    #[test]
    fn a_closed_pane_is_not_read_at_all() {
        let closed = Closed::default();
        closed.close();
        let mut buf = [0u8; 4];
        let n = read_until_closed(&closed, &mut buf, |_| panic!("must not read"));
        assert_eq!(n.unwrap(), 0);
    }

    #[test]
    fn closing_during_a_would_block_read_does_not_try_again() {
        let closed = Closed::default();
        let mut calls = 0;
        let mut buf = [0u8; 4];
        let n = read_until_closed(&closed, &mut buf, |_| {
            calls += 1;
            closed.close();
            Err(std::io::ErrorKind::WouldBlock.into())
        });
        assert_eq!(n.unwrap(), 0);
        assert_eq!(calls, 1);
    }

    #[test]
    fn a_read_error_is_returned() {
        let closed = Closed::default();
        let mut buf = [0u8; 4];
        let n = read_until_closed(&closed, &mut buf, |_| Err(std::io::Error::other("gone")));
        assert!(n.is_err());
    }
}
