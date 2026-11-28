//! A shared tokio runtime for network / process / file work. gpui tasks await
//! the returned handles, so UI code never blocks on IO.

use std::{future::Future, sync::OnceLock};

use tokio::runtime::Runtime;

static RT: OnceLock<Runtime> = OnceLock::new();

pub fn rt() -> &'static Runtime {
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("singboard-io")
            .enable_all()
            .build()
            .expect("tokio runtime")
    })
}

/// Run `fut` on the IO runtime; the result can be awaited from a gpui task.
pub fn io<F, T>(fut: F) -> impl Future<Output = T> + Send + 'static
where
    F: Future<Output = T> + Send + 'static,
    T: Send + 'static,
{
    let handle = rt().spawn(fut);
    async move {
        match handle.await {
            Ok(v) => v,
            Err(e) => std::panic::resume_unwind(e.into_panic()),
        }
    }
}

/// Run blocking work (registry, SCM, file hashing) off the UI thread.
pub fn blocking<F, T>(f: F) -> impl Future<Output = T> + Send + 'static
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    let handle = rt().spawn_blocking(f);
    async move {
        match handle.await {
            Ok(v) => v,
            Err(e) => std::panic::resume_unwind(e.into_panic()),
        }
    }
}
