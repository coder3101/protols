use std::collections::HashMap;
use std::sync::Arc;

use async_lsp::lsp_types::Url;
use futures::future::Either;
use futures::stream::{FuturesUnordered, StreamExt as _};
use tokio_util::sync::CancellationToken;

use super::cache::{self, ParsingResult, SharedParsingFuture};
use super::error::CoreError;
use super::finalizer::FinalizerToken;
use super::unique_uris::UniqueUris;
use super::{CacheEntry, DocumentVersion, ProtoLanguageState, ProtoLanguageStateInner};
use crate::document::ProtoDocument;
use crate::server::progress::LspProgressReporter;

const WRITE_CHUNK_SIZE: usize = 16;
const MAX_PROTO_FILE_SIZE_BYTES: u64 = 1024 * 1024;

enum TaskSource {
    FromMemory {
        version: DocumentVersion,
        content: Arc<str>,
    },
    FromDisk,
}

type ParsingTask = (
    Url,
    TaskSource,
    tokio::sync::oneshot::Sender<ParsingResult>,
    CancellationToken,
);

impl ProtoLanguageState {
    /// Processes a batch of documents.
    ///
    /// # Cancellation safety
    ///
    /// Dropping the future before acquiring the cache write lock leaves the cache
    /// unchanged and starts no background work. Once the lock is acquired,
    /// scheduling and returning (`FinalizerToken`, `Stream`) complete without further
    /// .await points; dropping the returned stream afterwards does not stop
    /// scheduled parsing tasks or cache finalization.
    pub async fn query_documents_batch(
        &self,
        uris: UniqueUris,
        batch_cancel_token: CancellationToken,
        progress_reporter: Option<LspProgressReporter>,
        need_results: bool,
    ) -> (FinalizerToken, impl futures::Stream<Item = ParsingResult>) {
        use futures::FutureExt as _;

        self.flush_mutations().await;

        if let Some((cache_hits, client_futures)) = self
            .with_documents(|ds| {
                ProtoLanguageStateInner::probe_cache_fast_path(&uris, need_results, ds)
            })
            .await
        {
            return (
                FinalizerToken::default(),
                Either::Left(futures::stream::iter(cache_hits).chain(client_futures)),
            );
        }

        let mut cache_hits = Vec::new();
        let mut client_futures = FuturesUnordered::new();
        let finalizer_futures = FuturesUnordered::new();
        let mut tasks = Vec::new();

        {
            let mut documents = self.documents.write().await;
            let sources = self.sources.read().await;

            for uri in uris {
                let entry = documents.get(&uri);

                match entry {
                    Some(CacheEntry::Ready(result))
                        if !result.as_ref().is_err_and(CoreError::is_transient) =>
                    {
                        cache_hits.extend(need_results.then(|| result.clone()));
                        continue;
                    }
                    Some(CacheEntry::Pending { future, .. }) => {
                        client_futures.extend(need_results.then(|| future.clone()));
                        continue;
                    }
                    _ => {}
                }

                let source = sources.get(&uri);

                if source.is_none()
                    && matches!(entry, Some(CacheEntry::Dirty | CacheEntry::Ready(_)))
                {
                    let result = Err(CoreError::SourceNotFound { uri: uri.clone() });

                    cache_hits.extend(need_results.then(|| result.clone()));
                    documents.insert(uri, CacheEntry::Ready(result));

                    continue;
                }

                let task_source =
                    source.map_or(TaskSource::FromDisk, |se| TaskSource::FromMemory {
                        version: se.version,
                        content: se.content.clone(),
                    });
                let expected_version = match task_source {
                    TaskSource::FromDisk => DocumentVersion::DISK,
                    TaskSource::FromMemory { version, .. } => version,
                };

                let (tx, rx) = tokio::sync::oneshot::channel();
                let cancel_token = batch_cancel_token.child_token();
                let cancel_token_clone = cancel_token.clone();
                let uri_clone = uri.clone();

                let future = async move {
                    use tokio_util::future::FutureExt as _;

                    rx.with_cancellation_token(&cancel_token_clone)
                        .await
                        .and_then(Result::ok)
                        .unwrap_or_else(|| Err(CoreError::RequestCancelled { uri: uri_clone }))
                }
                .boxed()
                .shared();

                finalizer_futures
                    .push(future.clone().map(move |result| (expected_version, result)));

                client_futures.extend(need_results.then(|| future.clone()));

                documents.insert(
                    uri.clone(),
                    CacheEntry::Pending {
                        version: expected_version,
                        future,
                        cancel_token: cancel_token.clone(),
                    },
                );

                tasks.push((uri, task_source, tx, cancel_token));
            }
        }

        self.run_blocking_parser(tasks);

        (
            self.run_cache_finalizer(finalizer_futures, progress_reporter),
            Either::Right(futures::stream::iter(cache_hits).chain(client_futures)),
        )
    }

    fn run_blocking_parser(&self, tasks: Vec<ParsingTask>) {
        if tasks.is_empty() {
            return;
        }

        let state = self.clone();
        tokio::task::spawn_blocking(move || {
            let mut parser = tree_sitter::Parser::new();

            let trace_error = |error: &tree_sitter::LanguageError| {
                tracing::error!(
                    ?error,
                    "Critical initialization failure: Failed to set Tree-sitter Protobuf language parser"
                );
            };

            parser
                .set_language(&tree_sitter_proto::LANGUAGE.into())
                .inspect_err(trace_error)
                .expect("Tree-sitter parser: setting language failed");

            for (uri, task_source, tx, cancel_token) in tasks {
                if cancel_token.is_cancelled() {
                    let _ = tx.send(Err(CoreError::RequestCancelled { uri }));
                    continue;
                }

                let (bytes, version) = match &task_source {
                    TaskSource::FromMemory { version, content } => {
                        (std::borrow::Cow::Borrowed(content.as_bytes()), *version)
                    }
                    TaskSource::FromDisk => match read_proto_from_disk(&uri) {
                        Ok(bytes) => (std::borrow::Cow::Owned(bytes), DocumentVersion::DISK),
                        Err(err) => {
                            let _ = tx.send(Err(err));
                            continue;
                        }
                    },
                };

                if cancel_token.is_cancelled() {
                    let _ = tx.send(Err(CoreError::RequestCancelled { uri }));
                    continue;
                }

                let result = ProtoDocument::try_from_input(
                    uri.clone(),
                    &bytes,
                    version,
                    &state.metamodel_query,
                    &mut parser,
                )
                .map(Arc::new)
                .ok_or(CoreError::ParserError { uri });

                let _ = tx.send(result);
            }
        });
    }

    fn run_cache_finalizer<Fut>(
        &self,
        futures: FuturesUnordered<Fut>,
        progress_reporter: Option<LspProgressReporter>,
    ) -> FinalizerToken
    where
        Fut: Future<Output = (DocumentVersion, ParsingResult)> + Send + 'static,
    {
        if futures.is_empty() {
            tracing::warn!(
                "Document cache finalizer called with 0 tasks. This might indicate lost futures."
            );

            return FinalizerToken::default();
        }

        let total = u32::try_from(futures.len()).unwrap_or(u32::MAX);
        let mut completed: u32 = 0;
        let mut chunks = futures.ready_chunks(WRITE_CHUNK_SIZE);
        let state = self.clone();

        let handle = tokio::spawn(async move {
            use crate::server::progress::OptionReporterExt as _;

            while let Some(chunk) = chunks.next().await {
                {
                    let mut documents = state.documents.write().await;

                    for (expected_version, result) in chunk {
                        if let Some(document) = documents.get_mut(cache::result_uri(&result)) {
                            document.finalize(expected_version, result);
                        }

                        completed += 1;
                    }
                }

                let percentage = completed.saturating_mul(100) / total;
                progress_reporter.report(percentage, &format!("Parsing [{completed}/{total}]"));

                tokio::task::yield_now().await;
            }
        });

        FinalizerToken::from(handle)
    }

    pub async fn get_document(&self, uri: &Url) -> ParsingResult {
        let uris = UniqueUris::new(uri.clone());
        let guard = CancellationToken::new().drop_guard();

        let (_, mut stream) = self
            .query_documents_batch(uris, guard.token().clone(), None, true)
            .await;

        match stream.next().await {
            Some(result) if cache::result_uri(&result) == uri => result,

            Some(result) => {
                let returned_uri = cache::result_uri(&result);
                tracing::error!(
                    ?returned_uri,
                    expected_uri = ?uri,
                    "Bug: query_documents_batch returned a mismatched URL"
                );
                Err(CoreError::InternalError { uri: uri.clone() })
            }

            None => Err(CoreError::DocumentNotFound { uri: uri.clone() }),
        }
    }

    #[must_use = "dropping the returned DropGuard cancels the batch before the stream is polled"]
    pub async fn query_workspace_documents(
        &self,
    ) -> (
        usize,
        tokio_util::sync::DropGuard,
        FinalizerToken,
        impl futures::Stream<Item = ParsingResult>,
    ) {
        self.flush_mutations().await;

        let uris = self
            .with_documents(|docs| UniqueUris::new(docs.keys()))
            .await;
        let total_docs = uris.len();

        let guard = CancellationToken::new().drop_guard();
        let (finalizer, stream) = self
            .query_documents_batch(uris, guard.token().clone(), None, true)
            .await;

        (total_docs, guard, finalizer, stream)
    }
}

impl ProtoLanguageStateInner {
    fn probe_cache_fast_path(
        uris: &UniqueUris,
        need_results: bool,
        documents: &HashMap<Url, CacheEntry>,
    ) -> Option<(Vec<ParsingResult>, FuturesUnordered<SharedParsingFuture>)> {
        let mut cache_hits = Vec::new();
        let mut client_futures = FuturesUnordered::new();

        for uri in uris {
            match documents.get(uri) {
                Some(CacheEntry::Ready(result))
                    if !result.as_ref().is_err_and(CoreError::is_transient) =>
                {
                    cache_hits.extend(need_results.then(|| result.clone()));
                }
                Some(CacheEntry::Pending { future, .. }) => {
                    client_futures.extend(need_results.then(|| future.clone()));
                }
                _ => {
                    return None;
                }
            }
        }

        Some((cache_hits, client_futures))
    }
}

fn read_proto_from_disk(uri: &Url) -> Result<Vec<u8>, CoreError> {
    let path = uri
        .to_file_path()
        .map_err(|()| CoreError::InvalidPath { uri: uri.clone() })?;

    if path.extension().is_none_or(|ext| ext != "proto") {
        return Err(CoreError::InvalidExtension { uri: uri.clone() });
    }

    let metadata = std::fs::metadata(&path).map_err(|error| CoreError::DiskIoError {
        uri: uri.clone(),
        details: error.to_string(),
    })?;

    if !metadata.is_file() {
        return Err(CoreError::InvalidPath { uri: uri.clone() });
    }

    let size = metadata.len();
    if size > MAX_PROTO_FILE_SIZE_BYTES {
        tracing::warn!(
            %uri,
            size,
            "Refusing to parse file: size exceeds maximum limit of {MAX_PROTO_FILE_SIZE_BYTES} bytes",
        );
        return Err(CoreError::FileTooLarge {
            uri: uri.clone(),
            size,
        });
    }

    std::fs::read(&path).map_err(|error| CoreError::DiskIoError {
        uri: uri.clone(),
        details: error.to_string(),
    })
}
