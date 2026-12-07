use std::str::FromStr;

use async_lsp::lsp_types::{RenameFilesParams, Url};

use super::{Notification, Worker};

impl Worker {
    pub(super) async fn rename_files(&mut self, params: RenameFilesParams) {
        let renames: Vec<(Url, Url)> = params
            .files
            .iter()
            .filter_map(|r| {
                let old_uri = Url::from_str(&r.old_uri).ok()?;
                let new_uri = Url::from_str(&r.new_uri).ok()?;
                Some((old_uri, new_uri))
            })
            .collect();

        if renames.is_empty() {
            return;
        }

        let old_uris: Vec<&Url> = renames.iter().map(|(old, _)| old).collect();
        self.diagnostic_registry.remove_uris(&old_uris).await;

        self.state.rename_paths(&renames).await;
    }
}

impl From<RenameFilesParams> for Notification {
    fn from(params: RenameFilesParams) -> Self {
        Notification::RenameFiles { params }
    }
}
