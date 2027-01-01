//! Platform-neutral async task spawning, async locking, and timers shared
//! between native Tokio builds and single-threaded `wasm32` browser builds.

use std::{future::Future, time::Duration};

/// Spawns detached background tasks on Tokio (native) or `wasm_bindgen_futures::spawn_local` (wasm32).
#[derive(Clone)]
pub struct TaskSpawner {
    #[cfg(not(target_arch = "wasm32"))]
    handle: tokio::runtime::Handle,
}

impl TaskSpawner {
    #[cfg(not(target_arch = "wasm32"))]
    #[must_use]
    pub fn from_handle(handle: tokio::runtime::Handle) -> Self {
        Self { handle }
    }

    #[cfg(target_arch = "wasm32")]
    #[must_use]
    pub fn new_wasm() -> Self {
        Self {}
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn spawn<F>(&self, fut: F)
    where
        F: Future<Output = ()> + Send + 'static,
    {
        self.handle.spawn(fut);
    }

    #[cfg(target_arch = "wasm32")]
    pub fn spawn<F>(&self, fut: F)
    where
        F: Future<Output = ()> + 'static,
    {
        wasm_bindgen_futures::spawn_local(fut);
    }
}

/// Lightweight async mutual exclusion guard working on both Tokio and `wasm32`.
pub struct AsyncGate {
    tx: async_channel::Sender<()>,
    rx: async_channel::Receiver<()>,
}

pub struct AsyncGateGuard<'a> {
    tx: &'a async_channel::Sender<()>,
}

impl Drop for AsyncGateGuard<'_> {
    fn drop(&mut self) {
        let _ = self.tx.try_send(());
    }
}

impl Default for AsyncGate {
    fn default() -> Self {
        Self::new()
    }
}

impl AsyncGate {
    #[must_use]
    pub fn new() -> Self {
        let (tx, rx) = async_channel::bounded(1);
        let _ = tx.try_send(());
        Self { tx, rx }
    }

    pub async fn lock(&self) -> AsyncGateGuard<'_> {
        let _ = self.rx.recv().await;
        AsyncGateGuard { tx: &self.tx }
    }
}

/// Sleeps asynchronously for `duration` on both native Tokio and `wasm32` browsers.
#[cfg(not(target_arch = "wasm32"))]
pub async fn sleep(duration: Duration) {
    tokio::time::sleep(duration).await;
}

/// Sleeps asynchronously for `duration` using the browser's `window.setTimeout`.
#[cfg(target_arch = "wasm32")]
pub async fn sleep(duration: Duration) {
    use wasm_bindgen::JsCast as _;

    let millis = duration.as_millis().min(i32::MAX as u128) as i32;
    let promise = js_sys::Promise::new(&mut |resolve, _reject| {
        if let Some(window) = web_sys::window() {
            let _ = window.set_timeout_with_callback_and_timeout_and_arguments_0(
                resolve.unchecked_ref(),
                millis,
            );
        } else {
            let _ = resolve.call0(&wasm_bindgen::JsValue::UNDEFINED);
        }
    });
    let _ = wasm_bindgen_futures::JsFuture::from(promise).await;
}
