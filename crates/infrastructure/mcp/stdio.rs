use core::pin::pin;

use rmcp::service::{QuitReason, ServerInitializeError, serve_server_with_ct};
use rmcp::transport::io::stdio_pipes;

use crate::server::Server;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum TransportError {
    #[error("could not open the MCP transport")]
    Initialize(#[source] Box<ServerInitializeError>),
    #[error("the MCP transport task ended")]
    Serve(#[from] tokio::task::JoinError),
    #[error("the MCP transport stopped unexpectedly")]
    Stopped,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Server {
    pub async fn serve_stdio(self, shutdown: impl Future<Output = ()>) -> Result<(), TransportError> {
        let (stopped, server) = (self.stopped(), self.clone());
        let listening = async {
            match serve_server_with_ct(server, stdio_pipes(), stopped.clone()).await {
                Ok(service) => match service.waiting().await? {
                    QuitReason::JoinError(error) => Err(error.into()),
                    QuitReason::Cancelled | QuitReason::Closed => Ok(()),
                    _ => Err(TransportError::Stopped),
                },
                Err(ServerInitializeError::Cancelled | ServerInitializeError::ConnectionClosed(_)) => Ok(()),
                Err(error) => Err(TransportError::Initialize(Box::new(error))),
            }
        };
        let mut listening = pin!(listening);
        let result = tokio::select! {
            result = &mut listening => result,
            () = shutdown => {
                stopped.cancel();
                listening.await
            }
        };
        self.close().await;
        result
    }
}
