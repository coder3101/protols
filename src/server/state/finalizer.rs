use std::pin::Pin;
use std::task::{Context, Poll};

use tokio::task::JoinHandle;

#[derive(Default)]
pub(crate) struct FinalizerToken(futures::future::OptionFuture<JoinHandle<()>>);

impl From<JoinHandle<()>> for FinalizerToken {
    fn from(task_handle: JoinHandle<()>) -> Self {
        Self(Some(task_handle).into())
    }
}

impl Future for FinalizerToken {
    type Output = Result<(), tokio::task::JoinError>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        Pin::new(&mut self.0)
            .poll(cx)
            .map(|res| res.unwrap_or(Ok(())))
    }
}
