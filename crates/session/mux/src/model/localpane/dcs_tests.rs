//! Leaving tmux control mode, which the pane learns while its terminal is
//! locked by the thread that reads the pty.
use super::*;
use crate::test::{MUX_TEST_GUARD, TEST_LOCK};
use crate::window::Window;
use onlyterm_promise::spawn::Runnable;
use onlyterm_term::DeviceControlHandler as _;
use std::time::Instant;

static SCHEDULED: std::sync::Mutex<Vec<Runnable>> = std::sync::Mutex::new(Vec::new());

fn queue_scheduled_work() {
    SCHEDULED.lock().unwrap().clear();
    onlyterm_promise::spawn::set_schedulers(
        Box::new(|runnable| SCHEDULED.lock().unwrap().push(runnable)),
        Box::new(|runnable| SCHEDULED.lock().unwrap().push(runnable)),
    );
}

#[test]
fn leaving_tmux_mode_does_not_wait_for_a_reader_of_the_windows() {
    let _test = TEST_LOCK.lock();
    let _mux_guard = MUX_TEST_GUARD.lock();
    queue_scheduled_work();
    let mux = Arc::new(Mux::new(None));
    Mux::set_mux(&mux);
    let window = Window::new(None, None);
    let window_id = window.window_id();
    mux.insert_window_for_test(window_id, window);

    let domain = TmuxDomain::new(4242);
    let mut handler = LocalPaneDCSHandler {
        pane_id: 4242,
        tmux_domain: Some(Arc::clone(&domain.inner)),
    };

    // The GUI is reading the windows, as it does while it asks the terminals
    // of the panes for something.
    let reader = mux.get_window(window_id).expect("the window");
    let worker = std::thread::spawn(move || handler.handle_device_control(DeviceControlMode::Exit));
    let deadline = Instant::now() + Duration::from_secs(10);
    while !worker.is_finished() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    let finished = worker.is_finished();
    drop(reader);
    assert!(
        finished,
        "leaving tmux mode waited for a reader of the windows"
    );
    worker.join().unwrap();

    // The detach is left for the main thread, and works there.
    let work: Vec<Runnable> = std::mem::take(&mut *SCHEDULED.lock().unwrap());
    assert_eq!(work.len(), 1, "the detach is scheduled");
    for runnable in work {
        runnable.run();
    }
    Mux::shutdown();
}
