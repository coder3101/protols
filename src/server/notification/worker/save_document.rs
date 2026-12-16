use async_lsp::lsp_types::DidSaveTextDocumentParams;

use super::{Notification, Worker};

impl Worker {
    pub(super) async fn save_document(&mut self, params: DidSaveTextDocumentParams) {
        let uri = params.text_document.uri;

        self.diagnostic_registry.mark_clean_open(uri).await;
    }
}

impl From<DidSaveTextDocumentParams> for Notification {
    fn from(params: DidSaveTextDocumentParams) -> Self {
        Notification::SaveDocument { params }
    }
}
