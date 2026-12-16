use std::collections::HashSet;
use std::collections::hash_map::Entry;

use async_lsp::lsp_types::{
    DiagnosticServerCancellationData, DocumentDiagnosticReport, DocumentDiagnosticReportResult,
    FullDocumentDiagnosticReport, PreviousResultId, ProgressToken,
    RelatedFullDocumentDiagnosticReport, Url, WorkspaceDiagnosticReport,
    WorkspaceDiagnosticReportResult, WorkspaceDocumentDiagnosticReport,
    WorkspaceFullDocumentDiagnosticReport,
};
use async_lsp::{ErrorCode, ResponseError};
use tokio::sync::RwLock;

use super::DiagnosticRegistryInner;
use super::cache::{CachedDiagnostics, GrammarDiagnostics, ProtocDiagnostics};
use super::protoc;
use crate::config::WorkspaceProtoConfigs;
use crate::server::progress;
use crate::server::state::DocumentVersion;
use crate::server::state::cache::ParsingResult;
use crate::server::state::error::CoreError;

const WORKSPACE_DIAGNOSTIC_CHUNK_SIZE: usize = 64;
const WORKSPACE_DIAGNOSTIC_STREAM_THRESHOLD: usize = 128;

impl DiagnosticRegistryInner {
    pub async fn evaluate_document_report(
        &self,
        uri: &Url,
        previous_result_id: Option<&str>,
        configs: &RwLock<WorkspaceProtoConfigs>,
    ) -> Result<DocumentDiagnosticReportResult, ResponseError> {
        self.state.flush_mutations().await;
        let target_disk_epoch = self.clean_open_uris.read().await.get(uri).copied();

        let (cached_grammar_version, cached_protoc_epoch) =
            self.cache.read().await.get(uri).map_or((None, 0), |entry| {
                (
                    Some(entry.grammar.version),
                    entry.protoc.evaluated_disk_epoch,
                )
            });

        let should_run_protoc = target_disk_epoch.is_some_and(|epoch| epoch > cached_protoc_epoch);

        let grammar_fut = async {
            let doc = self.state.get_document(uri).await?;

            if cached_grammar_version == Some(doc.version) && doc.version != DocumentVersion::DISK {
                return Ok::<_, CoreError>((None, doc.version));
            }

            let items = doc.collect_parse_diagnostics();
            Ok((Some(items), doc.version))
        };

        let protoc_fut: futures::future::OptionFuture<_> = target_disk_epoch
            .filter(|_| should_run_protoc)
            .map(|epoch| async move { protoc::run(configs, uri).await.map(|items| (items, epoch)) })
            .into();

        let (grammar_res, protoc_res) = futures::future::join(grammar_fut, protoc_fut).await;
        let mut protoc_res = protoc_res.flatten();

        // Discard `protoc` output if the document was edited or re-saved mid-flight.
        if let Some((_, epoch)) = protoc_res
            && self.clean_open_uris.read().await.get(uri) != Some(&epoch)
        {
            protoc_res = None;
        }

        let mut cache = self.cache.write().await;

        let cached = match cache.entry(uri.clone()) {
            Entry::Occupied(mut occupied) => {
                match grammar_res {
                    Ok((new_grammar, version)) => {
                        let entry = occupied.get_mut();
                        if let Some(items) = new_grammar {
                            entry.update_grammar(items, version);
                        }
                        if let Some((items, epoch)) = protoc_res {
                            entry.update_protoc(items, epoch);
                        }
                        occupied.into_mut()
                    }
                    Err(CoreError::RequestCancelled { .. }) => {
                        // Keep stale diagnostics during mid-flight typing; only apply valid protoc if any.
                        let entry = occupied.get_mut();
                        if let Some((items, epoch)) = protoc_res {
                            entry.update_protoc(items, epoch);
                        }
                        occupied.into_mut()
                    }
                    Err(err) => {
                        // File disappeared, became unreadable, or exceeds size limits: evict stale entry.
                        occupied.remove();
                        return map_parse_error_to_report(&err);
                    }
                }
            }
            Entry::Vacant(vacant) => {
                let (items, version) = match grammar_res {
                    Ok((Some(items), version)) => (items, version),
                    Ok((None, _)) => {
                        return map_parse_error_to_report(&CoreError::InternalError {
                            uri: uri.clone(),
                        });
                    }
                    Err(err) => return map_parse_error_to_report(&err),
                };

                let protoc = protoc_res.map_or_else(
                    ProtocDiagnostics::default,
                    |(items, evaluated_disk_epoch)| ProtocDiagnostics {
                        items,
                        evaluated_disk_epoch,
                    },
                );

                vacant.insert(CachedDiagnostics::new(
                    GrammarDiagnostics { items, version },
                    protoc,
                    self.next_disk_epoch(),
                ))
            }
        };

        Ok(cached.to_document_report(previous_result_id))
    }

    pub async fn evaluate_workspace_report(
        &self,
        mut previous_results: Vec<PreviousResultId>,
        partial_result_token: Option<ProgressToken>,
    ) -> WorkspaceDiagnosticReportResult {
        use futures::StreamExt;

        let (total_docs, _cancel_guard, _finalizer, stream) =
            self.state.query_workspace_documents().await;

        let active_token =
            partial_result_token.filter(|_| total_docs > WORKSPACE_DIAGNOSTIC_STREAM_THRESHOLD);

        let mut chunks = stream.ready_chunks(WORKSPACE_DIAGNOSTIC_CHUNK_SIZE);
        let mut seen_uris = HashSet::with_capacity(total_docs);
        let mut items = Vec::with_capacity(active_token.as_ref().map_or(total_docs, |_| 0));

        while let Some(chunk) = chunks.next().await {
            if let Some(token) = &active_token {
                let mut batch = Vec::with_capacity(chunk.len());
                self.process_workspace_chunk(
                    chunk,
                    &mut previous_results,
                    &mut seen_uris,
                    &mut batch,
                )
                .await;

                if !batch.is_empty() {
                    progress::send_partial_result(&self.client, token.clone(), batch);
                }
            } else {
                self.process_workspace_chunk(
                    chunk,
                    &mut previous_results,
                    &mut seen_uris,
                    &mut items,
                )
                .await;
            }
        }

        // Evict stale cache entries that are no longer present in the workspace.
        self.cache
            .write()
            .await
            .retain(|uri, _| seen_uris.contains(uri));

        // Clear diagnostics on the client for any `previous_results` whose files disappeared.
        let stale_iter = previous_results
            .into_iter()
            .map(|result| Self::empty_workspace_report(result.uri));

        if let Some(token) = active_token {
            let stale_reports: Vec<_> = stale_iter.collect();
            if !stale_reports.is_empty() {
                progress::send_partial_result(&self.client, token, stale_reports);
            }

            return WorkspaceDiagnosticReportResult::Report(WorkspaceDiagnosticReport {
                items: Vec::new(),
            });
        }

        items.extend(stale_iter);
        WorkspaceDiagnosticReportResult::Report(WorkspaceDiagnosticReport { items })
    }

    async fn process_workspace_chunk(
        &self,
        chunk: Vec<ParsingResult>,
        previous_results: &mut Vec<PreviousResultId>,
        seen_uris: &mut HashSet<Url>,
        out: &mut Vec<WorkspaceDocumentDiagnosticReport>,
    ) {
        let mut cache = self.cache.write().await;

        for doc in chunk.into_iter().flatten() {
            let uri = &doc.uri;
            seen_uris.insert(uri.clone());

            let cached = match cache.entry(uri.clone()) {
                Entry::Occupied(mut occupied) => {
                    let entry = occupied.get_mut();
                    if entry.grammar.version != doc.version || doc.version == DocumentVersion::DISK
                    {
                        entry.update_grammar(doc.collect_parse_diagnostics(), doc.version);
                    }
                    occupied.into_mut()
                }
                Entry::Vacant(vacant) => vacant.insert(CachedDiagnostics::new(
                    GrammarDiagnostics {
                        items: doc.collect_parse_diagnostics(),
                        version: doc.version,
                    },
                    ProtocDiagnostics::default(),
                    self.next_disk_epoch(),
                )),
            };

            let previous = previous_results
                .iter()
                .position(|result| result.uri == *uri)
                .map(|idx| previous_results.swap_remove(idx));

            out.push(cached.to_workspace_report(uri, previous));
        }
    }

    fn empty_workspace_report(uri: Url) -> WorkspaceDocumentDiagnosticReport {
        WorkspaceDocumentDiagnosticReport::Full(WorkspaceFullDocumentDiagnosticReport {
            uri,
            version: None,
            full_document_diagnostic_report: FullDocumentDiagnosticReport {
                result_id: Some(CachedDiagnostics::empty_result_id()),
                items: Vec::new(),
            },
        })
    }
}

fn map_parse_error_to_report(
    err: &CoreError,
) -> Result<DocumentDiagnosticReportResult, ResponseError> {
    if matches!(err, CoreError::RequestCancelled { .. }) {
        let data = serde_json::to_value(DiagnosticServerCancellationData {
            retrigger_request: true,
        })
        .unwrap_or_default();

        return Err(ResponseError::new_with_data(
            ErrorCode::SERVER_CANCELLED,
            "Document parsing was cancelled; retry diagnostic request",
            data,
        ));
    }

    Ok(DocumentDiagnosticReportResult::Report(
        DocumentDiagnosticReport::Full(RelatedFullDocumentDiagnosticReport {
            full_document_diagnostic_report: FullDocumentDiagnosticReport {
                result_id: Some(CachedDiagnostics::empty_result_id()),
                items: Vec::new(),
            },
            related_documents: None,
        }),
    ))
}
