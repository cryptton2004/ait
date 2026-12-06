//! Handler threads for the servers' accept loops: a cap on how many run at
//! once, and starting them without `std::thread::spawn`, which panics (and so
//! took the whole dashboard down) when the OS cannot start a thread.
//!
//! On Windows such a failure even reports "The operation completed
//! successfully" (code 0): the standard library frees its own data before it
//! reads the error code, which clears it. The usual real cause is a
//! temporary lack of memory (the commit limit), for example while many
//! agents and builds run. A server must ride that out: the one connection
//! is closed, a warning is printed, and the next connection is tried again.

use std::io;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

/// A cap on the handler threads of one listener.
pub(crate) struct Limit {
    busy: AtomicUsize,
    max: usize,
}

/// One running handler; frees its place in the `Limit` when dropped.
pub(crate) struct Slot(&'static Limit);

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.busy.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Limit {
    pub(crate) const fn new(max: usize) -> Self {
        Limit {
            busy: AtomicUsize::new(0),
            max,
        }
    }

    /// A place for one more handler, or `None` when all are taken.
    pub(crate) fn try_take(&'static self) -> Option<Slot> {
        if self.busy.fetch_add(1, Ordering::SeqCst) >= self.max {
            self.busy.fetch_sub(1, Ordering::SeqCst);
            return None;
        }
        Some(Slot(self))
    }

    #[cfg(test)]
    pub(crate) fn busy(&self) -> usize {
        self.busy.load(Ordering::SeqCst)
    }
}

/// Starts `f` on a named thread that holds `slot` until it ends. When the
/// thread cannot be started, `f` and `slot` are dropped (closing whatever
/// connection `f` owned) and the error is returned; nothing panics.
pub(crate) fn spawn(name: &str, slot: Slot, f: impl FnOnce() + Send + 'static) -> io::Result<()> {
    spawn_with(std::thread::Builder::new().name(name.to_string()), slot, f)
}

fn spawn_with(
    builder: std::thread::Builder,
    slot: Slot,
    f: impl FnOnce() + Send + 'static,
) -> io::Result<()> {
    builder
        .spawn(move || {
            let _slot = slot;
            f();
        })
        .map(|_| ())
}

/// Starts a long-lived background thread (no slot). Same failure rules as
/// `spawn`.
pub(crate) fn spawn_background(name: &str, f: impl FnOnce() + Send + 'static) -> io::Result<()> {
    std::thread::Builder::new()
        .name(name.to_string())
        .spawn(f)
        .map(|_| ())
}

static LAST_WARNING: Mutex<Option<Instant>> = Mutex::new(None);

/// Prints a warning to stderr, at most once every 10 seconds (a server
/// under pressure would otherwise flood the console).
pub(crate) fn warn(what: &str, e: &io::Error) {
    let now = Instant::now();
    let mut last = match LAST_WARNING.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    if last.is_some_and(|t| now.duration_since(t) < Duration::from_secs(10)) {
        return;
    }
    *last = Some(now);
    drop(last);
    use std::io::Write;
    let mut err = io::stderr().lock();
    let _ = writeln!(err, "ait serve: {what}: {e} (the server keeps running)");
    let _ = err.flush();
}

/// After a failed accept or thread start: wait a moment, so a lasting
/// failure (no memory, no free sockets) does not spin the accept loop.
pub(crate) fn back_off() {
    std::thread::sleep(Duration::from_millis(50));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn the_limit_refuses_past_its_cap_and_frees_on_drop() {
        static L: Limit = Limit::new(2);
        let a = L.try_take().expect("first");
        let b = L.try_take().expect("second");
        assert!(L.try_take().is_none());
        assert_eq!(L.busy(), 2);
        drop(a);
        let c = L.try_take().expect("freed place");
        drop((b, c));
        assert_eq!(L.busy(), 0);
    }

    #[test]
    fn a_handler_holds_its_slot_until_it_ends() {
        static L: Limit = Limit::new(1);
        let (go_tx, go_rx) = mpsc::channel::<()>();
        let (done_tx, done_rx) = mpsc::channel::<()>();
        spawn("test-handler", L.try_take().expect("slot"), move || {
            let _ = go_rx.recv_timeout(Duration::from_secs(10));
            let _ = done_tx.send(());
        })
        .expect("thread starts");
        assert!(L.try_take().is_none(), "the running handler keeps its slot");
        go_tx.send(()).expect("handler waits");
        done_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("handler ends");
        let start = Instant::now();
        while L.busy() != 0 {
            assert!(start.elapsed() < Duration::from_secs(10), "slot not freed");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn a_thread_that_cannot_start_is_an_error_not_a_panic() {
        static L: Limit = Limit::new(1);
        // Dropped with the closure when the thread does not start.
        struct Flag(mpsc::Sender<()>);
        impl Drop for Flag {
            fn drop(&mut self) {
                let _ = self.0.send(());
            }
        }
        let (tx, rx) = mpsc::channel();
        let flag = Flag(tx);
        // No OS can reserve a stack this large, so the start fails.
        let huge = std::thread::Builder::new().stack_size(usize::MAX / 2);
        let r = spawn_with(huge, L.try_take().expect("slot"), move || {
            let _f = flag;
            unreachable!("must not run");
        });
        assert!(r.is_err(), "the start must fail");
        assert!(
            rx.recv_timeout(Duration::from_secs(1)).is_ok(),
            "the work (and the connection it owns) is dropped"
        );
        assert_eq!(L.busy(), 0, "the slot is given back");
        // Warnings are rate limited and never panic.
        let e = r.unwrap_err();
        warn("test", &e);
        warn("test", &e);
    }
}
