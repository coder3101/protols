use async_lsp::lsp_types::{
    Diagnostic, DocumentDiagnosticReport, DocumentDiagnosticReportResult,
    FullDocumentDiagnosticReport, PreviousResultId, RelatedFullDocumentDiagnosticReport,
    RelatedUnchangedDocumentDiagnosticReport, UnchangedDocumentDiagnosticReport, Url,
    WorkspaceDocumentDiagnosticReport, WorkspaceFullDocumentDiagnosticReport,
    WorkspaceUnchangedDocumentDiagnosticReport,
};

use crate::server::state::DocumentVersion;

#[derive(Clone, Debug)]
pub(super) struct CachedDiagnostics {
    pub(super) grammar: GrammarDiagnostics,
    pub(super) protoc: ProtocDiagnostics,
    pub(super) report_version: u32,
}

#[derive(Clone, Default, Debug, PartialEq)]
pub(super) struct GrammarDiagnostics {
    pub(super) items: Vec<Diagnostic>,
    pub(super) version: DocumentVersion,
}

#[derive(Clone, Default, Debug, PartialEq)]
pub(super) struct ProtocDiagnostics {
    pub(super) items: Vec<Diagnostic>,
    pub(super) evaluated_disk_epoch: u32,
}

impl CachedDiagnostics {
    pub(super) fn new(
        grammar: GrammarDiagnostics,
        protoc: ProtocDiagnostics,
        initial_seq: u32,
    ) -> Self {
        Self {
            grammar,
            protoc,
            report_version: initial_seq,
        }
    }

    pub(super) fn to_document_report(
        &self,
        previous_result_id: Option<&str>,
    ) -> DocumentDiagnosticReportResult {
        let current_result_id = self.generate_result_id();

        if previous_result_id.is_some_and(|id| id == current_result_id) {
            return DocumentDiagnosticReportResult::Report(DocumentDiagnosticReport::Unchanged(
                RelatedUnchangedDocumentDiagnosticReport {
                    unchanged_document_diagnostic_report: UnchangedDocumentDiagnosticReport {
                        result_id: current_result_id,
                    },
                    related_documents: None,
                },
            ));
        }

        DocumentDiagnosticReportResult::Report(DocumentDiagnosticReport::Full(
            RelatedFullDocumentDiagnosticReport {
                full_document_diagnostic_report: FullDocumentDiagnosticReport {
                    result_id: Some(current_result_id),
                    items: self.flattened(),
                },
                related_documents: None,
            },
        ))
    }

    pub(super) fn to_workspace_report(
        &self,
        uri: &Url,
        previous: Option<PreviousResultId>,
    ) -> WorkspaceDocumentDiagnosticReport {
        let version = self.get_version().map(i64::from);
        let current_result_id = self.generate_result_id();

        match previous {
            Some(PreviousResultId { uri, value }) if value == current_result_id => {
                WorkspaceDocumentDiagnosticReport::Unchanged(
                    WorkspaceUnchangedDocumentDiagnosticReport {
                        uri,
                        unchanged_document_diagnostic_report: UnchangedDocumentDiagnosticReport {
                            result_id: current_result_id,
                        },
                        version,
                    },
                )
            }
            other => {
                WorkspaceDocumentDiagnosticReport::Full(WorkspaceFullDocumentDiagnosticReport {
                    uri: other.map_or_else(|| uri.clone(), |prev| prev.uri),
                    version,
                    full_document_diagnostic_report: FullDocumentDiagnosticReport {
                        result_id: Some(current_result_id),
                        items: self.flattened(),
                    },
                })
            }
        }
    }

    pub(super) fn update_protoc(&mut self, diagnostics: Vec<Diagnostic>, epoch: u32) -> bool {
        if epoch < self.protoc.evaluated_disk_epoch {
            return false;
        }

        let items_changed = self.protoc.items != diagnostics;
        self.protoc.evaluated_disk_epoch = epoch;

        if items_changed {
            self.protoc.items = diagnostics;
            self.report_version = self.report_version.wrapping_add(1);
        }

        items_changed
    }

    pub(super) fn update_grammar(
        &mut self,
        diagnostics: Vec<Diagnostic>,
        version: DocumentVersion,
    ) -> bool {
        if version < self.grammar.version && version != DocumentVersion::DISK {
            return false;
        }

        if self.grammar.items == diagnostics && self.grammar.version == version {
            return false;
        }

        self.grammar.items = diagnostics;
        self.grammar.version = version;
        self.report_version = self.report_version.wrapping_add(1);
        true
    }

    pub fn generate_result_id(&self) -> String {
        self.report_version.to_string()
    }

    pub fn get_version(&self) -> Option<i32> {
        if self.grammar.version != DocumentVersion::DISK {
            return Some(self.grammar.version.value());
        }

        None
    }

    pub fn flattened(&self) -> Vec<Diagnostic> {
        self.grammar
            .items
            .iter()
            .chain(&self.protoc.items)
            .cloned()
            .collect()
    }

    pub(super) fn empty_result_id() -> String {
        String::from("empty")
    }
}
