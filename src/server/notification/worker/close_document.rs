use async_lsp::lsp_types::DidCloseTextDocumentParams;
use async_lsp::lsp_types::notification::DidCloseTextDocument;

use super::{Notification, Worker};

impl Worker {
    pub(super) async fn close_document(&mut self, params: DidCloseTextDocumentParams) {
        use async_lsp::lsp_types::notification::Notification as _;

        use crate::server::state::cache::DocumentsGuardExt as _;

        let uri = params.text_document.uri;

        self.diagnostic_registry.mark_closed(&uri).await;

        {
            let (mut documents, mut sources) = self.state.write_lock_all().await;

            if !documents.set_dirty(&uri) {
                tracing::warn!(
                    method = DidCloseTextDocument::METHOD,
                    %uri,
                    "Cache anomaly: received close notification for a document that is missing"
                );
            }

            if sources.remove(&uri).is_none() {
                tracing::error!(
                    method = DidCloseTextDocument::METHOD,
                    %uri,
                    "Cache anomaly: received close notification for a document that was missing from sources"
                );
            }
        }
    }
}

impl From<DidCloseTextDocumentParams> for Notification {
    fn from(params: DidCloseTextDocumentParams) -> Self {
        Notification::CloseDocument { params }
    }
}
