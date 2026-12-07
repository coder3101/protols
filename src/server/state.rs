use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use async_lsp::lsp_types::Url;
use tokio::sync::RwLock;
use tree_sitter::{Query, QueryError};

use self::cache::CacheEntry;
use self::mutation_barrier::MutationBarrier;
use self::source::SourceEntry;
use crate::config::client::ClientCapabilitiesSummary;
use crate::model;

pub(super) mod cache;
pub(super) mod error;
pub(super) mod finalizer;
// mod hover;
mod index;
mod mutation_barrier;
mod query;
// mod resolve;
pub(super) mod source;
mod unique_uris;

pub struct ProtoLanguageStateInner {
    client_capabilities: OnceLock<ClientCapabilitiesSummary>,
    barrier: MutationBarrier,
    sources: tokio::sync::RwLock<HashMap<Url, SourceEntry>>,
    documents: tokio::sync::RwLock<HashMap<Url, CacheEntry>>,
    metamodel_query: Query,
    is_indexing: AtomicBool,
}

#[derive(Clone)]
pub struct ProtoLanguageState(pub Arc<ProtoLanguageStateInner>);

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct DocumentVersion(pub i32);

impl ProtoLanguageState {
    pub fn new() -> Self {
        Self(Arc::new(ProtoLanguageStateInner::new()))
    }
}

impl std::ops::Deref for ProtoLanguageState {
    type Target = ProtoLanguageStateInner;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl DocumentVersion {
    pub const DISK: Self = DocumentVersion(-1);

    pub const fn value(self) -> i32 {
        self.0
    }
}

impl ProtoLanguageStateInner {
    pub fn new() -> Self {
        let language: tree_sitter::Language = tree_sitter_proto::LANGUAGE.into();
        let trace_error = |e: &QueryError| {
            tracing::error!(
                "Critical SCM error: Failed to compile embedded Tree-sitter query for metadata extraction. Details: {:?}",
                e
            );
        };

        let metamodel_query = Query::new(&language, &model::generate_metamodel_query())
            .inspect_err(trace_error)
            .expect("Tree-sitter query compilation failed");

        Self {
            client_capabilities: OnceLock::default(),
            barrier: MutationBarrier::default(),
            sources: RwLock::default(),
            documents: RwLock::default(),
            metamodel_query,
            is_indexing: AtomicBool::default(),
        }
    }

    pub async fn with_documents<R>(&self, f: impl FnOnce(&HashMap<Url, CacheEntry>) -> R) -> R {
        let documents = &self.documents.read().await;

        f(documents)
    }

    pub async fn with_sources<R>(&self, f: impl FnOnce(&HashMap<Url, SourceEntry>) -> R) -> R {
        let sources = &self.sources.read().await;

        f(sources)
    }

    pub async fn get_document_text(&self, uri: &Url) -> Option<Arc<str>> {
        self.with_sources(|s| s.get(uri).map(|se| se.content.clone()))
            .await
    }

    pub async fn write_lock_all(
        &self,
    ) -> (
        tokio::sync::RwLockWriteGuard<'_, HashMap<Url, CacheEntry>>,
        tokio::sync::RwLockWriteGuard<'_, HashMap<Url, SourceEntry>>,
    ) {
        let documents_guard = self.documents.write().await;
        let sources_guard = self.sources.write().await;

        (documents_guard, sources_guard)
    }

    pub async fn delete_paths(&self, targets: &[Url]) {
        if targets.is_empty() {
            return;
        }

        let target_paths: Vec<_> = targets
            .iter()
            .filter_map(|u| u.to_file_path().ok())
            .collect();

        let matches_target = |uri: &Url| {
            targets.contains(uri)
                || uri
                    .to_file_path()
                    .is_ok_and(|fp| target_paths.iter().any(|base| fp.starts_with(base)))
        };

        let cancelable: Vec<_> = {
            let (mut documents, mut sources) = self.write_lock_all().await;

            sources.retain(|uri, _| !matches_target(uri));

            documents.extract_if(|k, _| matches_target(k)).collect()
        };

        for (_, entry) in cancelable {
            entry.cancel();
        }
    }

    pub async fn rename_paths(&self, renames: &[(Url, Url)]) {
        use crate::server::state::cache::DocumentsGuardExt;

        if renames.is_empty() {
            return;
        }

        let mut cancelable = Vec::new();

        {
            let (mut documents, mut sources) = self.write_lock_all().await;

            for (old_uri, new_uri) in renames {
                let old_base = old_uri.to_file_path().ok();
                let new_base = new_uri.to_file_path().ok();

                let is_affected = |uri: &Url| {
                    uri == old_uri
                        || old_base.as_ref().is_some_and(|base| {
                            uri.to_file_path().is_ok_and(|p| p.starts_with(base))
                        })
                };

                let extracted: Vec<(Url, SourceEntry)> =
                    sources.extract_if(|uri, _| is_affected(uri)).collect();

                cancelable.extend(documents.extract_if(|uri, _| is_affected(uri)));

                for (old_file_uri, src) in extracted {
                    let remapped = if &old_file_uri == old_uri {
                        Some(new_uri.clone())
                    } else if let (Ok(path), Some(ob), Some(nb)) =
                        (old_file_uri.to_file_path(), &old_base, &new_base)
                    {
                        path.strip_prefix(ob)
                            .ok()
                            .and_then(|rel| Url::from_file_path(nb.join(rel)).ok())
                    } else {
                        None
                    };

                    if let Some(new_file_uri) = remapped {
                        documents.set_dirty(&new_file_uri);
                        sources.insert(new_file_uri, src);
                    }
                }

                documents.set_dirty(new_uri);
            }
        }

        for (_, entry) in cancelable {
            entry.cancel();
        }
    }

    pub fn set_client_capabilities(&self, capabilities: ClientCapabilitiesSummary) {
        self.client_capabilities
            .set(capabilities)
            .expect("Attempted to initialize client capabilities more than once per session!");
    }

    pub fn client_capabilities(&self) -> ClientCapabilitiesSummary {
        self.client_capabilities.get().copied().unwrap_or_default()
    }

    pub fn set_indexing(&self, value: bool) {
        self.is_indexing.store(value, Ordering::Relaxed);
    }

    pub fn is_indexing(&self) -> bool {
        self.is_indexing.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    pub async fn add_dirty_file_for_test(
        &self,
        uri: &Url,
        content: &str,
        version: DocumentVersion,
    ) {
        let content = Arc::from(content);

        {
            use self::cache::DocumentsGuardExt as _;

            let (mut documents, mut sources) = self.write_lock_all().await;

            documents.set_dirty(uri);
            sources.insert(uri.clone(), SourceEntry { version, content });
        }
    }
}
