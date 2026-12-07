use std::collections::HashMap;
use std::sync::Arc;

use async_lsp::lsp_types::Url;
use futures::future::{BoxFuture, Shared};
use tokio_util::sync::CancellationToken;

use super::DocumentVersion;
use super::error::CoreError;
use crate::document::ProtoDocument;

pub(crate) type ParsingResult = Result<Arc<ProtoDocument>, CoreError>;

pub(super) type SharedParsingFuture = Shared<BoxFuture<'static, ParsingResult>>;

#[derive(Clone)]
pub enum CacheEntry {
    Ready(ParsingResult),
    Pending {
        version: DocumentVersion,
        future: SharedParsingFuture,
        cancel_token: CancellationToken,
    },
    Dirty,
}

impl CacheEntry {
    pub(super) fn finalize(
        &mut self,
        expected_version: DocumentVersion,
        parse_result: ParsingResult,
    ) {
        if let Self::Pending { version, .. } = self
            && expected_version == *version
        {
            *self = Self::Ready(parse_result);
        }
    }

    pub fn cancel(&self) {
        if let Self::Pending { cancel_token, .. } = self {
            cancel_token.cancel();
        }
    }
}

pub trait DocumentsGuardExt {
    /// Forces the document state to `Dirty`, cancels any pending background tasks,
    /// and returns `true` if the document already existed in the cache.
    fn set_dirty(&mut self, uri: &Url) -> bool;

    /// Completely removes the document from the cache, triggers `cancel()` if it was `Pending`,
    /// and returns `Some(CacheEntry)` if the document existed.
    fn cancel_and_remove(&mut self, uri: &Url) -> Option<CacheEntry>;
}

impl DocumentsGuardExt for tokio::sync::RwLockWriteGuard<'_, HashMap<Url, CacheEntry>> {
    fn set_dirty(&mut self, uri: &Url) -> bool {
        if let Some(entry) = self.get_mut(uri) {
            entry.cancel();
            *entry = CacheEntry::Dirty;

            return true;
        }

        self.insert(uri.clone(), CacheEntry::Dirty);
        false
    }

    fn cancel_and_remove(&mut self, uri: &Url) -> Option<CacheEntry> {
        let entry = self.remove(uri)?;

        entry.cancel();

        Some(entry)
    }
}

pub(crate) fn result_uri(result: &ParsingResult) -> &Url {
    match result {
        Ok(d) => &d.uri,
        Err(err) => err.uri(),
    }
}
