use std::ops::ControlFlow;

use async_lsp::lsp_types::notification;
use async_lsp::{Result, lsp_types};
use tokio::sync::mpsc::error::TrySendError;

use self::worker::WORKER_MESSAGE_BUFFER;
use super::ProtoLanguageServer;

pub(super) mod worker;

#[derive(Debug)]
pub(super) enum Notification {
    Initialized {
        params: lsp_types::InitializedParams,
    },
    OpenDocument {
        params: lsp_types::DidOpenTextDocumentParams,
    },
    ChangeDocument {
        params: lsp_types::DidChangeTextDocumentParams,
    },
    SaveDocument {
        params: lsp_types::DidSaveTextDocumentParams,
    },
    CloseDocument {
        params: lsp_types::DidCloseTextDocumentParams,
    },
    CreateFiles {
        params: lsp_types::CreateFilesParams,
    },
    RenameFiles {
        params: lsp_types::RenameFilesParams,
    },
    DeleteFiles {
        params: lsp_types::DeleteFilesParams,
    },
    ChangeWorkspaceFolders {
        params: lsp_types::DidChangeWorkspaceFoldersParams,
    },
    ChangeWatchedFiles {
        params: lsp_types::DidChangeWatchedFilesParams,
    },
    SetTrace {
        params: lsp_types::SetTraceParams,
    },
    Exit,
}

impl ProtoLanguageServer {
    pub(super) fn handle_notification(
        &mut self,
        params: impl Into<Notification>,
    ) -> ControlFlow<Result<()>> {
        self.state.notify_enqueued();

        let notification = params.into();
        let is_exit = matches!(notification, Notification::Exit);

        let Err(error) = self.notification_tx.try_send(notification) else {
            if !is_exit {
                return ControlFlow::Continue(());
            }

            if self.shutdown_token.is_cancelled() {
                return ControlFlow::Break(Ok(()));
            }

            return ControlFlow::Break(Err(async_lsp::Error::Protocol(
                "Received 'exit' notification without a prior 'shutdown' request".to_owned(),
            )));
        };

        match error {
            TrySendError::Full(notification) => {
                tracing::error!(
                    WORKER_MESSAGE_BUFFER,
                    "CRITICAL: Notification worker channel is FULL"
                );

                ControlFlow::Break(Err(async_lsp::Error::Io(std::io::Error::new(
                    std::io::ErrorKind::WouldBlock,
                    format!(
                        "Notification channel overflowed on method: {}",
                        notification.method_name()
                    ),
                ))))
            }
            TrySendError::Closed(notification) => {
                tracing::error!(
                    method = notification.method_name(),
                    "CRITICAL: Notification worker actor crashed or dropped its receiver!"
                );

                ControlFlow::Break(Err(async_lsp::Error::Io(std::io::Error::new(
                    std::io::ErrorKind::BrokenPipe,
                    "Notification worker crashed unexpectedly",
                ))))
            }
        }
    }
}

impl Notification {
    pub fn method_name(&self) -> &'static str {
        use async_lsp::lsp_types::notification::Notification as _;

        match self {
            Self::ChangeDocument { .. } => notification::DidChangeTextDocument::METHOD,
            Self::ChangeWatchedFiles { .. } => notification::DidChangeWatchedFiles::METHOD,
            Self::ChangeWorkspaceFolders { .. } => notification::DidChangeWorkspaceFolders::METHOD,
            Self::CloseDocument { .. } => notification::DidCloseTextDocument::METHOD,
            Self::CreateFiles { .. } => notification::DidCreateFiles::METHOD,
            Self::DeleteFiles { .. } => notification::DidDeleteFiles::METHOD,
            Self::Exit => notification::Exit::METHOD,
            Self::Initialized { .. } => notification::Initialized::METHOD,
            Self::OpenDocument { .. } => notification::DidOpenTextDocument::METHOD,
            Self::RenameFiles { .. } => notification::DidRenameFiles::METHOD,
            Self::SaveDocument { .. } => notification::DidSaveTextDocument::METHOD,
            Self::SetTrace { .. } => notification::SetTrace::METHOD,
        }
    }
}
