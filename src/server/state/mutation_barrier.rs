use std::sync::atomic::{AtomicU64, Ordering};

use super::ProtoLanguageStateInner;

/// A sequencing barrier that tracks asynchronous state mutations from enqueue to completion.
///
/// Captures a point-in-time watermark of enqueued mutations so readers can await only the
/// updates received prior to the barrier check, without stalling on subsequent traffic.
#[derive(Default)]
pub(super) struct MutationBarrier {
    enqueued: AtomicU64,
    processed: AtomicU64,
    notify: tokio::sync::Notify,
}

impl MutationBarrier {
    /// Records that a state-mutating notification has been accepted for processing.
    fn notify_enqueued(&self) {
        self.enqueued.fetch_add(1, Ordering::Release);
    }

    /// Marks a previously enqueued mutation as applied and wakes any waiting readers.
    fn notify_processed(&self) {
        self.processed.fetch_add(1, Ordering::Release);
        self.notify.notify_waiters();
    }

    /// Suspends until all mutations enqueued prior to this call have been processed.
    async fn flush(&self) {
        let target = self.enqueued.load(Ordering::Acquire);
        while self.processed.load(Ordering::Acquire) < target {
            let notified = self.notify.notified();
            if self.processed.load(Ordering::Acquire) >= target {
                break;
            }
            notified.await;
        }
    }
}

impl ProtoLanguageStateInner {
    /// Registers a state-mutating notification on the ingress path before worker dispatch.
    pub fn notify_enqueued(&self) {
        self.barrier.notify_enqueued();
    }

    /// Signals that a worker has finished applying a state-mutating notification.
    pub fn notify_processed(&self) {
        self.barrier.notify_processed();
    }

    /// Awaits completion of all state mutations enqueued before this call.
    ///
    /// Mutations arriving after the call is initiated are not waited on.
    pub async fn flush_mutations(&self) {
        self.barrier.flush().await;
    }
}
