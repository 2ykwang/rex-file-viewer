//! Requests to other threads.

use std::sync::{Condvar, Mutex, PoisonError};
use std::time::Duration;

/// How long after a key a draw waits for the answers, so that quick ones don't come a moment after
/// everything else.
pub const PATIENCE: Duration = Duration::from_millis(30);

/// The one request that a thread should answer next. A newer one takes its place, so moving quickly
/// past many files draws only the one that the keys stop on.
pub struct Wanted<T> {
    request: Mutex<Option<T>>,
    is_there: Condvar,
}

impl<T> Wanted<T> {
    pub fn new() -> Self {
        Self {
            request: Mutex::new(None),
            is_there: Condvar::new(),
        }
    }

    pub fn put(&self, request: T) {
        *self.request.lock().unwrap_or_else(PoisonError::into_inner) = Some(request);
        self.is_there.notify_one();
    }

    /// Waits until there is one.
    pub fn take(&self) -> T {
        let mut waiting = self.request.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            if let Some(request) = waiting.take() {
                return request;
            }
            let woken = self.is_there.wait(waiting);
            waiting = woken.unwrap_or_else(PoisonError::into_inner);
        }
    }
}
