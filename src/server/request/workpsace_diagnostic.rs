use async_lsp::lsp_types::{WorkspaceDiagnosticParams, WorkspaceDiagnosticReportResult};
use async_lsp::{ErrorCode, ResponseError};
use futures::future::BoxFuture;

use crate::ProtoLanguageServer;

impl ProtoLanguageServer {
    pub(in crate::server) fn workspace_diagnostic(
        &mut self,
        params: WorkspaceDiagnosticParams,
    ) -> BoxFuture<'static, Result<WorkspaceDiagnosticReportResult, ResponseError>> {
        use futures::FutureExt as _;

        let registry = self.diagnostic_registry.clone();
        let guard = self.new_request_guard();

        let previous_results = params.previous_result_ids;
        let partial_result_token = params.partial_result_params.partial_result_token;

        async move {
            use tokio_util::future::FutureExt as _;

            registry
                .evaluate_workspace_report(previous_results, partial_result_token)
                .with_cancellation_token(guard.token())
                .await
                .ok_or_else(|| {
                    ResponseError::new(
                        ErrorCode::REQUEST_CANCELLED,
                        "Workspace diagnostic request was cancelled",
                    )
                })
        }
        .boxed()
    }
}
