use std::future::Future;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

#[derive(Default)]
struct State {
    active: usize,
    exclusive: bool,
}

/// Coordinates telemetry and metadata writes with backups.
#[derive(Default)]
pub struct WriteGate {
    state: Mutex<State>,
    cond: Condvar,
    notify: tokio::sync::Notify,
}

tokio::task_local! {
    static HELD: Vec<usize>;
}

pub struct WriteGuard {
    gate: Arc<WriteGate>,
    exclusive: bool,
}

impl Drop for WriteGuard {
    fn drop(&mut self) {
        {
            let mut s = self.gate.state.lock().unwrap_or_else(|e| e.into_inner());
            if self.exclusive {
                s.exclusive = false;
            } else {
                s.active -= 1;
            }
        }
        self.gate.cond.notify_all();
        self.gate.notify.notify_waiters();
    }
}

impl WriteGate {
    fn id(self: &Arc<Self>) -> usize {
        Arc::as_ptr(self) as usize
    }

    pub fn held(self: &Arc<Self>) -> bool {
        let id = self.id();
        HELD.try_with(|v| v.contains(&id)).unwrap_or(false)
    }

    pub fn paused(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .exclusive
    }

    fn try_enter(self: &Arc<Self>) -> Option<WriteGuard> {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if s.exclusive {
            None
        } else {
            s.active += 1;
            Some(WriteGuard {
                gate: self.clone(),
                exclusive: false,
            })
        }
    }

    pub async fn enter(self: &Arc<Self>) -> Option<WriteGuard> {
        if self.held() {
            return None;
        }
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if let Some(g) = self.try_enter() {
                return Some(g);
            }
            notified.await;
        }
    }

    pub fn try_enter_now(self: &Arc<Self>) -> Result<Option<WriteGuard>, ()> {
        if self.held() {
            return Ok(None);
        }
        self.try_enter().map(Some).ok_or(())
    }

    pub async fn scope<F: Future>(self: &Arc<Self>, f: F) -> F::Output {
        let _guard = self.enter().await;
        self.within(f).await
    }

    pub async fn within<F: Future>(self: &Arc<Self>, f: F) -> F::Output {
        let mut ids = HELD.try_with(|v| v.clone()).unwrap_or_default();
        ids.push(self.id());
        HELD.scope(ids, f).await
    }

    fn wait_sync(self: &Arc<Self>) -> Option<WriteGuard> {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        while s.exclusive {
            s = self
                .cond
                .wait_timeout(s, Duration::from_millis(100))
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        s.active += 1;
        Some(WriteGuard {
            gate: self.clone(),
            exclusive: false,
        })
    }

    pub fn enter_sync(self: &Arc<Self>) -> Option<WriteGuard> {
        if self.held() {
            return None;
        }
        if let Some(g) = self.try_enter() {
            return Some(g);
        }
        match tokio::runtime::Handle::try_current() {
            Ok(h) if h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
                tokio::task::block_in_place(|| self.wait_sync())
            }
            _ => self.wait_sync(),
        }
    }

    /// Stop new writes and wait until all active writes finish.
    pub async fn pause(self: &Arc<Self>, timeout: Duration) -> anyhow::Result<WriteGuard> {
        {
            let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
            anyhow::ensure!(!s.exclusive, "a backup is already in progress");
            s.exclusive = true;
        }
        let guard = WriteGuard {
            gate: self.clone(),
            exclusive: true,
        };
        let wait = async {
            loop {
                let notified = self.notify.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                if self
                    .state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .active
                    == 0
                {
                    break;
                }
                notified.await;
            }
        };
        tokio::time::timeout(timeout, wait)
            .await
            .map_err(|_| anyhow::anyhow!("timed out waiting for active writes"))?;
        Ok(guard)
    }
}
