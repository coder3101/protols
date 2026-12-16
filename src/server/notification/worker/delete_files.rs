use std::str::FromStr;

use async_lsp::lsp_types::notification::DidDeleteFiles;
use async_lsp::lsp_types::{DeleteFilesParams, Url};

use super::{Notification, Worker};

impl Worker {
    pub(super) async fn delete_files(&mut self, params: DeleteFilesParams) {
        use async_lsp::lsp_types::notification::Notification as _;

        let uris: Vec<_> = params
            .files
            .iter()
            .filter_map(|f| Url::from_str(f.uri.as_str()).ok())
            .collect();

        if uris.is_empty() {
            tracing::info!(
                method = DidDeleteFiles::METHOD,
                "Received delete notification with empty files list"
            );

            return;
        }

        self.diagnostic_registry.remove_uris(&uris).await;

        self.state.delete_paths(&uris).await;
    }
}

impl From<DeleteFilesParams> for Notification {
    fn from(params: DeleteFilesParams) -> Self {
        Notification::DeleteFiles { params }
    }
}
