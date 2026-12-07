use async_lsp::ResponseError;

use crate::ProtoLanguageServer;

impl ProtoLanguageServer {
    pub(in crate::server) fn shutdown(
        &mut self,
        _params: (),
    ) -> futures::future::Ready<Result<(), ResponseError>> {
        tracing::info!("Received shutdown request");

        self.shutdown_token.cancel();

        futures::future::ready(Ok(()))
    }
}
