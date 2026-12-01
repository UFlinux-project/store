//! A thread-to-main-context queue that wakes the main context up by itself.
//!
//! `glib::idle_add` cannot carry the store's replies: its closure has to be `Send`, and
//! everything a reply is used for — the list store, the toast overlay, the job strip — is a
//! GTK widget, which is neither `Send` nor `Sync`. The usual answer is a self-pipe: the
//! worker writes one byte, a `glib::unix_fd_add_local` handler on the main thread drains a
//! mutex-guarded deque, and the widgets are only ever touched by the thread that owns them.
//!
//! The pipe is non-blocking and never read by the sender, so a burst of replies costs bytes
//! in a kernel buffer and one pass over the deque. A pipe that filled up would only mean the
//! handler is behind, never that anything was lost: the answers are in the deque, and the
//! byte is only a doorbell.

use std::collections::VecDeque;
use std::fs;
use std::io::Write as _;
use std::os::fd::AsRawFd;
use std::os::fd::FromRawFd;
use std::os::fd::OwnedFd;
use std::sync::Arc;
use std::sync::Mutex;

use glib::ControlFlow;
use glib::IOCondition;
use glib::source::SourceId;
use glib::source::unix_fd_add_local;

/// Makes a queue. Both ends are cheap to move; the queue is the shared part.
pub fn queue<T: 'static>() -> (Sender<T>, Receiver<T>) {
    let (read, write) = pipe();
    let items = Arc::new(Mutex::new(VecDeque::new()));
    (
        Sender {
            items: Arc::clone(&items),
            write: fs::File::from(write),
        },
        Receiver { items, read },
    )
}

/// The worker's end: push an answer, ring the bell.
pub struct Sender<T: 'static> {
    items: Arc<Mutex<VecDeque<T>>>,
    write: fs::File,
}

impl<T: 'static> Sender<T> {
    pub fn send(&mut self, item: T) {
        self.items
            .lock()
            .expect("the reply deque is never poisoned")
            .push_back(item);
        // A failed write means the pipe is full, which means a byte is already in there and
        // the handler will come and look anyway.
        let _ = self.write.write(b"r");
    }
}

impl<T> Clone for Sender<T> {
    fn clone(&self) -> Self {
        Self {
            items: Arc::clone(&self.items),
            // A second descriptor for the same pipe, so two threads can answer without
            // sharing the file handle. The queue is only ever drained once, so the extra
            // bytes are harmless.
            write: self
                .write
                .try_clone()
                .expect("a pipe handle can always be duplicated"),
        }
    }
}

/// The main thread's end.
pub struct Receiver<T: 'static> {
    items: Arc<Mutex<VecDeque<T>>>,
    read: OwnedFd,
}

impl<T: 'static> Receiver<T> {
    /// Delivers every item as it arrives, on the main thread. The returned id keeps the
    /// source alive; dropping it stops delivery but does not lose anything already queued.
    pub fn watch<F>(&self, mut on_item: F) -> SourceId
    where
        F: FnMut(T) + 'static,
    {
        let items = Arc::clone(&self.items);
        let descriptor = self.read.try_clone().expect("duplicate wake-up descriptor");
        let fd = descriptor.as_raw_fd();
        // The closure owns the duplicate until its GLib source is removed.
        unix_fd_add_local(fd, IOCondition::IN, move |fd, _condition| {
            let _keep_alive = &descriptor;
            let mut buffer = [0_u8; 256];
            // SAFETY: GLib supplies the open descriptor and the buffer is writable.
            while unsafe { libc::read(fd, buffer.as_mut_ptr().cast(), buffer.len()) } > 0 {}

            loop {
                let next = {
                    let mut items = items.lock().expect("the reply deque is never poisoned");
                    items.pop_front()
                };
                let Some(item) = next else {
                    return ControlFlow::Continue;
                };
                on_item(item);
            }
        })
    }
}

/// A non-blocking pipe, both ends owned.
fn pipe() -> (OwnedFd, OwnedFd) {
    let mut fds = [0; 2];
    // SAFETY: `fds` is two C ints and `pipe2` writes both on success.
    let ok = unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_NONBLOCK | libc::O_CLOEXEC) };
    assert_eq!(
        ok, 0,
        "a store with no wake-up pipe cannot be told anything"
    );
    // SAFETY: both descriptors were created on the line above and nothing else owns them.
    unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) }
}
