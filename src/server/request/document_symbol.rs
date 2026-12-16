use async_lsp::lsp_types::{DocumentSymbolParams, DocumentSymbolResponse};
use async_lsp::{ErrorCode, ResponseError};
use futures::future::BoxFuture;

use crate::ProtoLanguageServer;

impl ProtoLanguageServer {
    pub(in crate::server) fn document_symbol(
        &mut self,
        params: DocumentSymbolParams,
    ) -> BoxFuture<'static, Result<Option<DocumentSymbolResponse>, ResponseError>> {
        use futures::FutureExt as _;

        let state = self.state.clone();
        let uri = params.text_document.uri;
        let guard = self.new_request_guard();

        async move {
            use tokio_util::future::FutureExt as _;

            let symbols = state
                .get_document(&uri)
                .with_cancellation_token(guard.token())
                .await
                .ok_or_else(|| {
                    ResponseError::new(
                        ErrorCode::REQUEST_CANCELLED,
                        "Document symbol request cancelled",
                    )
                })??
                .document_symbols();

            let response = DocumentSymbolResponse::Nested(symbols);

            Ok(Some(response))
        }
        .boxed()
    }
}
