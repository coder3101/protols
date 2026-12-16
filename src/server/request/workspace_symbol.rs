use async_lsp::lsp_types::{
    Location, OneOf, SymbolTag, WorkspaceSymbol, WorkspaceSymbolParams, WorkspaceSymbolResponse,
};
use async_lsp::{ErrorCode, ResponseError};
use futures::future::BoxFuture;

use crate::ProtoLanguageServer;
use crate::document::ProtoDocument;
use crate::model::{ElementKind, ModelElement};
use crate::server::progress;

const WORKSPACE_SYMBOL_CHUNK_SIZE: usize = 64;
const WORKSPACE_SYMBOL_STREAM_THRESHOLD: usize = 128;

impl ProtoLanguageServer {
    pub(in crate::server) fn workspace_symbol(
        &mut self,
        params: WorkspaceSymbolParams,
    ) -> BoxFuture<'static, Result<Option<WorkspaceSymbolResponse>, ResponseError>> {
        use futures::{FutureExt as _, StreamExt as _};

        let state = self.state.clone();
        let client = self.client.clone();
        let query = params.query.to_ascii_lowercase();
        let partial_token = params.partial_result_params.partial_result_token;
        let guard = self.new_request_guard();

        async move {
            use tokio_util::future::FutureExt as _;

            state
                .flush_mutations()
                .with_cancellation_token(guard.token())
                .await
                .ok_or_else(cancelled_error)?;

            let (total_docs, _cancel_guard, _finalizer, stream) =
                state.query_workspace_documents().await;

            let active_token =
                partial_token.filter(|_| total_docs > WORKSPACE_SYMBOL_STREAM_THRESHOLD);

            let mut chunks = stream.ready_chunks(WORKSPACE_SYMBOL_CHUNK_SIZE);
            let mut batch = Vec::new();
            let mut items = Vec::new();

            while let Some(chunk) = chunks
                .next()
                .with_cancellation_token(guard.token())
                .await
                .ok_or_else(cancelled_error)?
            {
                let target = if active_token.is_some() {
                    &mut batch
                } else {
                    &mut items
                };

                for doc in chunk.into_iter().flatten() {
                    collect_document_symbols(&doc, &query, target);
                }

                if let Some(token) = &active_token
                    && !batch.is_empty()
                {
                    progress::send_partial_result(
                        &client,
                        token.clone(),
                        std::mem::take(&mut batch),
                    );
                }
            }

            Ok(Some(WorkspaceSymbolResponse::Nested(items)))
        }
        .boxed()
    }
}

fn collect_document_symbols(
    doc: &ProtoDocument,
    query_lower: &str,
    out: &mut Vec<WorkspaceSymbol>,
) {
    let qualified = query_lower.contains('.');

    for element in &doc.elements {
        if matches!(element.kind, ElementKind::Import { .. }) {
            continue;
        }

        let target = if qualified {
            element.kind.fqn().unwrap_or(element.meta.name.as_str())
        } else {
            element.meta.name.as_str()
        };

        if !query_lower.is_empty() && !target.to_ascii_lowercase().contains(query_lower) {
            continue;
        }

        out.push(build_symbol(doc, element, qualified));
    }
}

fn build_symbol(doc: &ProtoDocument, element: &ModelElement, qualified: bool) -> WorkspaceSymbol {
    let name = element
        .kind
        .fqn()
        .filter(|_| qualified)
        .map_or_else(|| element.meta.name.clone(), str::to_owned);

    let container_name = element
        .parent_id
        .and_then(|idx| doc.elements.get(idx))
        .map(|parent| parent.meta.name.clone());

    let tags = element
        .kind
        .is_deprecated()
        .then(|| vec![SymbolTag::DEPRECATED]);

    let location = OneOf::Left(Location {
        uri: doc.uri.clone(),
        range: element.meta.selection_range,
    });

    WorkspaceSymbol {
        name,
        kind: (&element.kind).into(),
        tags,
        container_name,
        location,
        data: None,
    }
}

fn cancelled_error() -> ResponseError {
    ResponseError::new(
        ErrorCode::REQUEST_CANCELLED,
        "Workspace symbol request cancelled",
    )
}

#[cfg(test)]
mod tests {
    use async_lsp::lsp_types::{OneOf, Url, WorkspaceSymbol};
    use futures::StreamExt as _;

    use crate::server::state::{DocumentVersion, ProtoLanguageState};

    async fn query_sorted_symbols(
        state: &ProtoLanguageState,
        raw_query: &str,
    ) -> Vec<WorkspaceSymbol> {
        let query = raw_query.to_ascii_lowercase();
        let (_total, _guard, finalizer, mut stream) = state.query_workspace_documents().await;
        let mut out = Vec::new();

        while let Some(item) = stream.next().await {
            if let Ok(doc) = item {
                super::collect_document_symbols(&doc, &query, &mut out);
            }
        }

        let _ = finalizer.await;

        out.sort_by(|lhs, rhs| {
            fn uri_of(s: &WorkspaceSymbol) -> &str {
                match &s.location {
                    OneOf::Left(loc) => loc.uri.as_str(),
                    OneOf::Right(loc) => loc.uri.as_str(),
                }
            }

            lhs.name
                .cmp(&rhs.name)
                .then_with(|| uri_of(lhs).cmp(uri_of(rhs)))
        });

        out
    }

    fn redact_uri(base_uri: String) -> insta::internals::Redaction {
        insta::dynamic_redaction(move |content, _| {
            let uri_str = content.as_str().unwrap();
            assert!(
                uri_str.contains(&base_uri),
                "URI {uri_str} should contain {base_uri}"
            );
            let file_name = uri_str.rsplit('/').next().unwrap();
            format!("file://<redacted>/input/{file_name}")
        })
    }

    #[tokio::test(flavor = "current_thread")]
    async fn workspace_symbols() {
        let current_dir = std::env::current_dir().unwrap();
        let base_uri = Url::from_directory_path(&current_dir)
            .unwrap()
            .to_string()
            .trim_end_matches('/')
            .to_owned();

        let state = ProtoLanguageState::new();
        let files = [
            ("a.proto", include_str!("input/a.proto")),
            ("b.proto", include_str!("input/b.proto")),
            ("c.proto", include_str!("input/c.proto")),
        ];

        for (name, content) in files {
            let uri = Url::from_file_path(current_dir.join("src/server/request/input").join(name))
                .unwrap();
            state
                .add_dirty_file_for_test(&uri, content, DocumentVersion(1))
                .await;
        }

        // Test empty query - should return all symbols
        let all_symbols = query_sorted_symbols(&state, "").await;
        insta::assert_yaml_snapshot!(all_symbols, { "[].location.uri" => redact_uri(base_uri.clone()) });

        // Test query for "author" - should match `Author` and `author`
        let author_symbols = query_sorted_symbols(&state, "author").await;
        insta::assert_yaml_snapshot!(author_symbols, { "[].location.uri" => redact_uri(base_uri.clone()) });

        // Test query for "address" - should match `Address`
        let address_symbols = query_sorted_symbols(&state, "address").await;
        insta::assert_yaml_snapshot!(address_symbols, { "[].location.uri" => redact_uri(base_uri) });

        // Test query that should not match anything
        let no_match = query_sorted_symbols(&state, "nonexistent").await;
        assert_eq!(no_match, [] as [async_lsp::lsp_types::WorkspaceSymbol; 0]);
    }
}
