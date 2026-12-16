use async_lsp::lsp_types::{DocumentDiagnosticParams, DocumentDiagnosticReportResult};
use async_lsp::{ErrorCode, ResponseError};
use futures::future::BoxFuture;

use crate::ProtoLanguageServer;

impl ProtoLanguageServer {
    pub(in crate::server) fn document_diagnostic(
        &mut self,
        params: DocumentDiagnosticParams,
    ) -> BoxFuture<'static, Result<DocumentDiagnosticReportResult, ResponseError>> {
        use futures::FutureExt as _;

        let uri = params.text_document.uri;
        let previous_result_id = params.previous_result_id;

        let registry = self.diagnostic_registry.clone();
        let configs = self.configs.clone();
        let guard = self.new_request_guard();

        async move {
            use tokio_util::future::FutureExt as _;

            registry
                .evaluate_document_report(&uri, previous_result_id.as_deref(), &configs)
                .with_cancellation_token(guard.token())
                .await
                .unwrap_or_else(|| {
                    Err(ResponseError::new(
                        ErrorCode::REQUEST_CANCELLED,
                        format!("LSP request was aborted or superseded for URI {uri}"),
                    ))
                })
        }
        .boxed()
    }
}
