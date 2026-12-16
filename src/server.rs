use std::ops::ControlFlow;
use std::path::PathBuf;
use std::sync::Arc;

use async_lsp::ClientSocket;
use async_lsp::lsp_types::notification::{
    DidChangeTextDocument, DidChangeWatchedFiles, DidChangeWorkspaceFolders, DidCloseTextDocument,
    DidCreateFiles, DidDeleteFiles, DidOpenTextDocument, DidRenameFiles, DidSaveTextDocument, Exit,
    Initialized, SetTrace,
};
use async_lsp::lsp_types::request::{
    Completion, DocumentDiagnosticRequest, DocumentSymbolRequest, Formatting, GotoDefinition,
    HoverRequest, Initialize, PrepareRenameRequest, RangeFormatting, References, Rename, Shutdown,
    WorkspaceDiagnosticRequest, WorkspaceSymbolRequest,
};
use async_lsp::router::Router;
use tokio::sync::RwLock;
use tokio::sync::mpsc::Sender;
use tokio_util::sync::CancellationToken;

use self::diagnostic::DiagnosticRegistry;
use self::notification::Notification;
use self::state::ProtoLanguageState;
use crate::config::WorkspaceProtoConfigs;
use crate::log;

mod diagnostic;
mod notification;
mod progress;
mod request;
pub(super) mod state;

pub struct ProtoLanguageServer {
    pub client: ClientSocket,
    pub state: ProtoLanguageState,
    pub configs: Arc<tokio::sync::RwLock<WorkspaceProtoConfigs>>,
    pub shutdown_token: CancellationToken,
    notification_tx: Sender<Notification>,
    diagnostic_registry: DiagnosticRegistry,
}

impl ProtoLanguageServer {
    pub fn new(
        client: ClientSocket,
        log_handle: log::LogReloadHandle,
        cli_include_paths: Vec<PathBuf>,
        fallback_include_path: Option<PathBuf>,
        shutdown_token: CancellationToken,
    ) -> Self {
        let configs = Arc::new(RwLock::new(WorkspaceProtoConfigs::new(
            cli_include_paths,
            fallback_include_path,
        )));
        let state = ProtoLanguageState::new();

        let diagnostic_registry = DiagnosticRegistry::new(state.clone(), client.clone());

        let notification_tx = self::notification::worker::Worker::start(
            state.clone(),
            configs.clone(),
            diagnostic_registry.clone(),
            client.clone(),
            log_handle,
            shutdown_token.child_token(),
        );

        Self {
            client,
            state,
            configs,
            shutdown_token,
            notification_tx,
            diagnostic_registry,
        }
    }

    pub fn new_router(
        client: ClientSocket,
        log_handle: log::LogReloadHandle,
        cli_include_paths: Vec<PathBuf>,
        fallback_include_path: Option<PathBuf>,
        shutdown_token: CancellationToken,
    ) -> Router<Self> {
        let mut router = Router::new(Self::new(
            client,
            log_handle,
            cli_include_paths,
            fallback_include_path,
            shutdown_token,
        ));

        // Ignore any unknown notification.
        router.unhandled_notification(|_, notif| {
            tracing::info!(notif.method, "ignored unknown notification");
            ControlFlow::Continue(())
        });

        // Handling request
        router
            .request::<Initialize, _>(Self::initialize)
            .request::<Shutdown, _>(Self::shutdown)
            // .request::<HoverRequest, _>(Self::hover)
            // .request::<Completion, _>(Self::completion)
            // .request::<PrepareRenameRequest, _>(Self::prepare_rename)
            // .request::<Rename, _>(Self::rename)
            // .request::<References, _>(Self::references)
            // .request::<GotoDefinition, _>(Self::definition)
            .request::<DocumentSymbolRequest, _>(Self::document_symbol)
            .request::<WorkspaceSymbolRequest, _>(Self::workspace_symbol)
            .request::<Formatting, _>(Self::formatting)
            .request::<RangeFormatting, _>(Self::range_formatting)
            .request::<DocumentDiagnosticRequest, _>(Self::document_diagnostic)
            .request::<WorkspaceDiagnosticRequest, _>(Self::workspace_diagnostic);

        // Handling notification
        router
            .notification::<Initialized>(Self::handle_notification)
            .notification::<SetTrace>(Self::handle_notification)
            .notification::<DidSaveTextDocument>(Self::handle_notification)
            .notification::<DidOpenTextDocument>(Self::handle_notification)
            .notification::<DidChangeTextDocument>(Self::handle_notification)
            .notification::<DidCloseTextDocument>(Self::handle_notification)
            .notification::<DidCreateFiles>(Self::handle_notification)
            .notification::<DidRenameFiles>(Self::handle_notification)
            .notification::<DidDeleteFiles>(Self::handle_notification)
            .notification::<DidChangeWorkspaceFolders>(Self::handle_notification)
            .notification::<DidChangeWatchedFiles>(Self::handle_notification)
            .notification::<Exit>(Self::handle_notification);

        router
    }

    pub fn new_request_guard(&self) -> tokio_util::sync::DropGuard {
        self.shutdown_token.child_token().drop_guard()
    }
}
