//! Single-flight background loading for expensive plugin state.
//!
//! The process plugin loop is call-serial: one slow `enrich` blocks every
//! later call (sibling processors, polls) behind it in the host queue,
//! where their budgets expire and escalate host-side backoff. Loading the
//! moderation model used to happen lazily inside the first analyze call
//! (~10s cold: tokenizer + ONNX session + first inference), producing
//! exactly that storm. [`BackgroundLoader`] moves the load to a side
//! thread: callers that cannot wait get an immediate pass-through, and
//! the one blocking path (the explicit classify action, whose manifest
//! timeout is 15s) waits on a condition variable instead.
//!
//! Invariants: at most one load runs at a time (`Loading` is claimed
//! under the lock before the thread spawns), a failed load keeps its
//! error for the blocking path and is retried by the next trigger, and a
//! ready value is shared by cloning the (already `Arc`-wrapped) payload.

use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

enum LoadState<T> {
    NotStarted,
    Loading,
    Ready(T),
    Failed(String),
}

/// Observable loader state for callers deciding whether to spawn a load
/// (e.g. only when model files exist) without consuming the value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoaderSnapshot {
    NotStarted,
    Loading,
    Ready,
    Failed(String),
}

/// One-shot-per-success background loader. `T` is the loaded payload;
/// cloning it must be cheap (the plugin loads an `Arc`).
pub struct BackgroundLoader<T> {
    state: Mutex<LoadState<T>>,
    settled: Condvar,
}

impl<T> BackgroundLoader<T> {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(LoadState::NotStarted),
            settled: Condvar::new(),
        }
    }

    fn lock_state(&self) -> MutexGuard<'_, LoadState<T>> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn snapshot(&self) -> LoaderSnapshot {
        match &*self.lock_state() {
            LoadState::NotStarted => LoaderSnapshot::NotStarted,
            LoadState::Loading => LoaderSnapshot::Loading,
            LoadState::Ready(_) => LoaderSnapshot::Ready,
            LoadState::Failed(error) => LoaderSnapshot::Failed(error.clone()),
        }
    }

    /// Claims the single `Loading` slot when idle or previously failed.
    /// Returns `true` when the caller owns the spawn.
    fn claim_load(&self) -> bool {
        let mut guard = self.lock_state();
        match &*guard {
            LoadState::NotStarted | LoadState::Failed(_) => {
                *guard = LoadState::Loading;
                true
            }
            LoadState::Loading | LoadState::Ready(_) => false,
        }
    }

    fn spawn_load(self: &Arc<Self>, load: impl FnOnce() -> Result<T, String> + Send + 'static)
    where
        T: Send + 'static,
    {
        let this = Arc::clone(self);
        std::thread::spawn(move || {
            let outcome = load();
            let mut guard = this.lock_state();
            *guard = match outcome {
                Ok(value) => LoadState::Ready(value),
                Err(error) => LoadState::Failed(error),
            };
            drop(guard);
            this.settled.notify_all();
        });
    }

    /// Returns the ready value without blocking. When no load is running
    /// or ready, starts one (single-flight) and returns `None`; callers
    /// pass the event through and try again on the next event.
    pub fn try_get_or_start(
        self: &Arc<Self>,
        load: impl FnOnce() -> Result<T, String> + Send + 'static,
    ) -> Option<T>
    where
        T: Clone + Send + 'static,
    {
        if let LoadState::Ready(value) = &*self.lock_state() {
            return Some(value.clone());
        }
        if self.claim_load() {
            self.spawn_load(load);
        }
        None
    }

    /// Returns the ready value if present, without starting a load.
    pub fn get_ready(&self) -> Option<T>
    where
        T: Clone,
    {
        match &*self.lock_state() {
            LoadState::Ready(value) => Some(value.clone()),
            _ => None,
        }
    }

    /// Waits until a load settles (starting one if idle, or retrying
    /// once if failed) and returns its value or its error. Bounded by
    /// `timeout`; a timeout leaves the load running for the next caller,
    /// never a second one.
    pub fn get_blocking(
        self: &Arc<Self>,
        load: impl FnOnce() -> Result<T, String> + Send + 'static,
        timeout: Duration,
    ) -> Result<T, String>
    where
        T: Clone + Send + 'static,
    {
        let deadline = Instant::now() + timeout;
        let mut load = Some(load);
        let mut spawned = false;
        let mut guard = self.lock_state();
        loop {
            match &*guard {
                LoadState::Ready(value) => return Ok(value.clone()),
                // A failure from the load this caller spawned (or waited
                // on) is reported as-is; the retry below runs at most
                // once per `get_blocking` call.
                LoadState::Failed(error) if spawned => return Err(error.clone()),
                LoadState::Failed(_) => {
                    drop(guard);
                    if self.claim_load() {
                        let pending = load
                            .take()
                            .expect("load closure is available until first spawn");
                        self.spawn_load(pending);
                        spawned = true;
                    }
                    guard = self.lock_state();
                    continue;
                }
                LoadState::NotStarted => {
                    drop(guard);
                    if self.claim_load() {
                        let pending = load
                            .take()
                            .expect("load closure is available until first spawn");
                        self.spawn_load(pending);
                        spawned = true;
                    }
                    guard = self.lock_state();
                    continue;
                }
                LoadState::Loading => {}
            }
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return Err("timed out waiting for the background load".to_owned());
            };
            guard = self
                .settled
                .wait_timeout(guard, remaining)
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .0;
        }
    }
}

impl<T> Default for BackgroundLoader<T> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc,
    };

    type TestLoader = BackgroundLoader<Arc<String>>;

    fn counting_value(v: &str) -> Arc<String> {
        Arc::new(v.to_owned())
    }

    #[test]
    fn try_get_passes_through_while_loading_and_never_duplicates() {
        let loader = Arc::new(TestLoader::new());
        let calls = Arc::new(AtomicUsize::new(0));
        let (entered_tx, entered_rx) = mpsc::channel::<()>();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let entered_calls = Arc::clone(&calls);
        let first = loader.clone();
        let got = first.try_get_or_start(move || {
            entered_calls.fetch_add(1, Ordering::SeqCst);
            let _ = entered_tx.send(());
            let _ = release_rx.recv();
            Ok(counting_value("ready"))
        });
        assert!(got.is_none(), "loading must pass through, not block");
        entered_rx.recv().expect("loader thread entered");

        // Further triggers (including ones that would panic if run) must
        // not spawn a second load.
        for _ in 0..3 {
            let duplicate_calls = Arc::clone(&calls);
            let got = loader.try_get_or_start(move || {
                duplicate_calls.fetch_add(1, Ordering::SeqCst);
                panic!("duplicate load ran");
            });
            assert!(got.is_none());
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1, "exactly one load ran");

        release_tx.send(()).expect("release loader");
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let extra_calls = Arc::clone(&calls);
            if let Some(value) = loader.try_get_or_start(move || {
                extra_calls.fetch_add(1, Ordering::SeqCst);
                Ok(counting_value("again"))
            }) {
                assert_eq!(&*value, "ready");
                break;
            }
            assert!(Instant::now() < deadline, "load never became ready");
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1, "ready value is reused");
        assert_eq!(loader.snapshot(), LoaderSnapshot::Ready);
    }

    #[test]
    fn failure_passes_through_then_blocking_reports_and_retries_once() {
        let loader = Arc::new(TestLoader::new());
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&calls);
        let got = loader.try_get_or_start(move || {
            counted.fetch_add(1, Ordering::SeqCst);
            Err("boom".to_owned())
        });
        assert!(got.is_none());

        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if matches!(loader.snapshot(), LoaderSnapshot::Failed(_)) {
                break;
            }
            assert!(Instant::now() < deadline, "failure never settled");
            std::thread::sleep(Duration::from_millis(2));
        }

        // Blocking path on a failed loader retries exactly one fresh load
        // and surfaces its error.
        let retry_calls = Arc::clone(&calls);
        let error = loader
            .get_blocking(
                move || {
                    retry_calls.fetch_add(1, Ordering::SeqCst);
                    Err("boom again".to_owned())
                },
                Duration::from_secs(5),
            )
            .expect_err("failed load must error");
        assert_eq!(error, "boom again");
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn blocking_waits_for_inflight_load_without_starting_another() {
        let loader = Arc::new(TestLoader::new());
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let got = loader.try_get_or_start(move || {
            let _ = release_rx.recv();
            Ok(counting_value("warmed"))
        });
        assert!(got.is_none());

        let blocking_loader = Arc::clone(&loader);
        let (done_tx, done_rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = done_tx.send(
                blocking_loader
                    .get_blocking(|| panic!("duplicate load ran"), Duration::from_secs(5)),
            );
        });
        // Still loading: the blocking caller must wait, not return early.
        assert_eq!(
            done_rx.recv_timeout(Duration::from_millis(30)),
            Err(mpsc::RecvTimeoutError::Timeout)
        );
        release_tx.send(()).expect("release loader");
        let value = done_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("blocking caller settled")
            .expect("blocking caller succeeds");
        assert_eq!(&*value, "warmed");
    }
}
