// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

//! Bridges blocking SSH/file work to the GTK main loop, the role Swift's `async`/actors play
//! in the macOS build: models live on the UI thread and await work run on a thread pool.

use gtk::gio;

/// Runs `work` on a worker thread and resolves on the calling (UI) thread's main context.
/// A panic in `work` is re-raised here, as it would be in a synchronous call.
pub async fn blocking<T, F>(work: F) -> T
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    match gio::spawn_blocking(work).await {
        Ok(value) => value,
        Err(panic) => std::panic::resume_unwind(panic),
    }
}

/// Monotonic request ids for superseding stale work (Swift uses fresh `UUID`s).
#[derive(Default)]
pub struct RequestIds(std::cell::Cell<u64>);

impl RequestIds {
    pub fn next(&self) -> u64 {
        let value = self.0.get() + 1;
        self.0.set(value);
        value
    }
}

/// Runs a future to completion on a private main context, for tests.
#[cfg(test)]
pub fn run_local<F: std::future::Future>(future: F) -> F::Output {
    let context = gtk::glib::MainContext::new();
    context.with_thread_default(|| context.block_on(future)).expect("acquire test main context")
}
