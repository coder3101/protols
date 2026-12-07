use async_lsp::lsp_types::notification::{Notification, Progress};
use async_lsp::lsp_types::{
    ProgressToken, WorkspaceDiagnosticReportPartialResult, WorkspaceDocumentDiagnosticReport,
};
use serde::{Deserialize, Serialize};

use super::DiagnosticRegistryInner;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PartialDiagnosticParams {
    token: ProgressToken,
    value: WorkspaceDiagnosticReportPartialResult,
}

enum WorkspaceDiagnosticPartialProgress {}

impl Notification for WorkspaceDiagnosticPartialProgress {
    type Params = PartialDiagnosticParams;
    const METHOD: &'static str = Progress::METHOD;
}

impl DiagnosticRegistryInner {
    #[inline]
    pub(super) fn send_partial_report(
        &self,
        token: ProgressToken,
        items: Vec<WorkspaceDocumentDiagnosticReport>,
    ) {
        let params = PartialDiagnosticParams {
            token,
            value: WorkspaceDiagnosticReportPartialResult { items },
        };

        if let Err(error) = self
            .client
            .notify::<WorkspaceDiagnosticPartialProgress>(params)
        {
            tracing::error!(?error, "Failed to send partial workspace diagnostic report");
        }
    }
}
