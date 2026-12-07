use std::sync::Arc;

use async_lsp::ClientSocket;
use async_lsp::lsp_types::ProgressToken;
use tokio::sync::RwLock;
use tokio_util::future::FutureExt;
use tokio_util::sync::CancellationToken;

use super::Notification;
use crate::config::WorkspaceProtoConfigs;
use crate::log::LogReloadHandle;
use crate::server::diagnostic::DiagnosticRegistry;
use crate::server::progress::LspProgressChannel;
use crate::server::state::ProtoLanguageState;
use crate::server::state::finalizer::FinalizerToken;
use crate::utils::OutermostPaths;

mod change_document;
mod change_watched_files;
mod change_workspace_folders;
mod close_document;
mod create_files;
mod delete_files;
mod exit;
mod file_watchers;
mod initialized;
mod open_document;
mod rename_files;
mod save_document;
mod set_trace;

struct Indexing {
    cancel_token: CancellationToken,
    finalized: FinalizerToken,
}

pub struct Worker {
    state: ProtoLanguageState,
    configs: Arc<RwLock<WorkspaceProtoConfigs>>,
    diagnostic_registry: DiagnosticRegistry,
    client: ClientSocket,
    log_handle: LogReloadHandle,
    shutdown_token: CancellationToken,
    indexing: Indexing,
}

pub(super) const WORKER_MESSAGE_BUFFER: usize = 256;

impl Worker {
    pub fn start(
        state: ProtoLanguageState,
        configs: Arc<RwLock<WorkspaceProtoConfigs>>,
        diagnostic_registry: DiagnosticRegistry,
        client: ClientSocket,
        log_handle: LogReloadHandle,
        shutdown_token: CancellationToken,
    ) -> tokio::sync::mpsc::Sender<Notification> {
        let (tx, mut rx) = tokio::sync::mpsc::channel(WORKER_MESSAGE_BUFFER);

        let indexing = Indexing {
            cancel_token: shutdown_token.child_token(),
            finalized: FinalizerToken::default(),
        };

        let mut worker = Self {
            state,
            configs,
            diagnostic_registry,
            client,
            log_handle,
            shutdown_token,
            indexing,
        };

        let state = worker.state.clone();

        tokio::spawn(async move {
            while let Some(event) = rx.recv().await {
                let _processed_guard = std::mem::DropGuard::new(&state, |state| {
                    state.notify_processed();
                });

                if worker.shutdown_token.is_cancelled() && !matches!(event, Notification::Exit) {
                    tracing::info!(
                        event = event.method_name(),
                        "Skipping notification handling because shutdown is in progress."
                    );
                    continue;
                }

                match event {
                    Notification::Initialized { params } => worker.initialized(params).await,
                    Notification::OpenDocument { params } => worker.open_document(params).await,
                    Notification::ChangeDocument { params } => worker.change_document(params).await,
                    Notification::SaveDocument { params } => worker.save_document(params).await,
                    Notification::CloseDocument { params } => worker.close_document(params).await,
                    Notification::CreateFiles { params } => worker.create_files(params).await,
                    Notification::RenameFiles { params } => worker.rename_files(params).await,
                    Notification::DeleteFiles { params } => worker.delete_files(params).await,
                    Notification::ChangeWorkspaceFolders { params } => {
                        worker.change_workspace_folders(params).await;
                    }
                    Notification::ChangeWatchedFiles { params } => {
                        worker.change_watched_files(params).await;
                    }
                    Notification::SetTrace { params } => worker.set_trace(&params),
                    Notification::Exit => {
                        worker.exit();
                        break;
                    }
                }
            }
        });

        tx
    }

    async fn run_indexing_pipeline(&mut self, paths: OutermostPaths) {
        self.indexing.cancel().await;

        self.indexing.cancel_token = self.shutdown_token.child_token();
        self.state.set_indexing(true);

        let state = self.state.clone();
        let client = self.client.clone();
        let cancel_token_clone = self.indexing.cancel_token.clone();
        let progress_token = ProgressToken::String("protobuf-workspace-indexing".to_owned());

        let task_handle = tokio::spawn(async move {
            use crate::server::progress::OptionChannelExt as _;

            let capabilities = state.client_capabilities();
            let channel =
                LspProgressChannel::try_create(capabilities, client, progress_token, false).await;

            channel.begin("Indexing workspace");

            state
                .index_folders(paths, channel.reporter())
                .with_cancellation_token(&cancel_token_clone)
                .await;

            channel.end();

            state.set_indexing(false);
        });

        self.indexing.finalized = FinalizerToken::from(task_handle);
    }
}

impl Indexing {
    async fn cancel(&mut self) {
        self.cancel_token.cancel();
        let _ = std::mem::take(&mut self.finalized).await;
    }
}
