use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use async_lsp::ClientSocket;
use async_lsp::lsp_types::Url;
use async_lsp::lsp_types::request::WorkspaceDiagnosticRefresh;
use tokio::sync::RwLock;

use self::cache::CachedDiagnostics;
use super::state::ProtoLanguageState;

mod cache;
mod evaluate;
mod lifecycle;
mod partial;
mod protoc;

#[derive(Clone)]
pub struct DiagnosticRegistry(Arc<DiagnosticRegistryInner>);

pub struct DiagnosticRegistryInner {
    cache: tokio::sync::RwLock<HashMap<Url, CachedDiagnostics>>,
    clean_open_uris: tokio::sync::RwLock<HashMap<Url, u32>>,
    next_disk_epoch: AtomicU32,
    state: ProtoLanguageState,
    client: ClientSocket,
}

impl std::ops::Deref for DiagnosticRegistry {
    type Target = DiagnosticRegistryInner;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl DiagnosticRegistry {
    pub fn new(state: ProtoLanguageState, client: ClientSocket) -> Self {
        Self(Arc::new(DiagnosticRegistryInner {
            cache: RwLock::default(),
            clean_open_uris: RwLock::default(),
            // Start at 1 so `0` can safely represent "never evaluated" in `ProtocDiagnostics`.
            next_disk_epoch: AtomicU32::new(1),
            state,
            client,
        }))
    }
}

impl DiagnosticRegistryInner {
    fn next_disk_epoch(&self) -> u32 {
        self.next_disk_epoch.fetch_add(1, Ordering::Relaxed)
    }

    fn trigger_refresh(&self) {
        if !self
            .state
            .client_capabilities()
            .supports_workspace_diagnostic_refresh
        {
            return;
        }

        let client = self.client.clone();
        tokio::spawn(async move {
            if let Err(error) = client.request::<WorkspaceDiagnosticRefresh>(()).await {
                tracing::debug!(
                    ?error,
                    "Client failed processing workspace/diagnostic/refresh request"
                );
            }
        });
    }
}
