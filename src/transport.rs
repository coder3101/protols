use std::error::Error;
use std::pin::Pin;

use futures::io::{AsyncRead, AsyncWrite};

use crate::cli::Cli;

pub type TransportError = Box<dyn Error + Send + Sync>;
pub type TransportResult<T> = Result<T, TransportError>;

pub type LspReader = Pin<Box<dyn AsyncRead>>;
pub type LspWriter = Pin<Box<dyn AsyncWrite>>;

/// Establishes the communication channel for the LSP server based on CLI arguments.
///
/// This function acts as a factory that selects and initializes the appropriate
/// transport layer. It checks the following options in order of priority:
/// 1. **TCP Port**: Listens on `127.0.0.1` with a specific port.
/// 2. **TCP Socket**: Listens on a custom IP/Port string.
/// 3. **Pipe**: Creates a Unix Domain Socket (POSIX) or a Named Pipe (Windows).
/// 4. **Stdio**: Uses optimized standard input/output streams (Default).
///
/// # Errors
///
/// Returns a [`TransportError`] if:
/// * The specified TCP port or socket address is already in use.
/// * A Unix socket cannot be created (e.g., due to file permissions or path conflicts).
/// * Windows Named Pipe creation fails due to access rights or naming violations.
pub async fn create_transport(cli: &Cli) -> TransportResult<(LspReader, LspWriter)> {
    if let Some(port) = cli.port {
        let addr = format!("127.0.0.1:{port}");
        return create_tcp_transport(&addr).await;
    }

    if let Some(addr) = &cli.socket {
        return create_tcp_transport(addr).await;
    }

    if let Some(path) = &cli.pipe {
        return create_pipe_transport(path).await;
    }

    create_stdio_transport()
}

async fn create_tcp_transport(address: &str) -> TransportResult<(LspReader, LspWriter)> {
    let listener = tokio::net::TcpListener::bind(address)
        .await
        .inspect_err(|e| eprintln!("Error: Could not bind to {address}: {e}"))?;

    eprintln!("LSP server listening on TCP: {address}. Waiting for client...");

    let (stream, _) = listener
        .accept()
        .await
        .inspect_err(|e| eprintln!("Error: Failed to accept connection: {e}"))?;

    eprintln!("Client connected");
    tracing::info!("Using TCP: {address}");

    Ok(wrap_stream(stream))
}

async fn create_pipe_transport(path: &str) -> TransportResult<(LspReader, LspWriter)> {
    #[cfg(unix)]
    {
        let listener = bind_unix_listener(path)
            .await
            .inspect_err(|e| eprintln!("Failed to bind Unix domain socket {path}: {e}"))?;

        // Safe to unlink after accept: connected streams keep working (unix(7) NOTES).
        // https://man7.org/linux/man-pages/man7/unix.7.html#NOTES
        let _socket_guard = std::mem::DropGuard::new(std::path::PathBuf::from(path), |path| {
            if let Err(error) = std::fs::remove_file(&path) {
                tracing::warn!(?error, path = %path.display(), "Failed to remove Unix domain socket");
            }
        });

        eprintln!("Listening on Unix domain socket: {path}. Waiting for client...");

        let (stream, _) = listener
            .accept()
            .await
            .inspect_err(|e| eprintln!("Error: Failed to accept connection: {e}"))?;

        eprintln!("Client connected");
        tracing::info!("Using Unix domain socket: {path}");

        Ok(wrap_stream(stream))
    }

    #[cfg(windows)]
    {
        use tokio::net::windows::named_pipe::ServerOptions;

        let full_path = normalize_windows_pipe(path)?;

        let server = ServerOptions::new()
            .first_pipe_instance(true)
            .create(&full_path)
            .inspect_err(|e| eprintln!("Failed to create Named Pipe {full_path}: {e}"))?;

        eprintln!("LSP server listening on Named Pipe: {full_path}");

        server
            .connect()
            .await
            .inspect_err(|e| eprintln!("Error: Failed to accept connection: {e}"))?;

        eprintln!("Client connected");
        tracing::info!("Using Windows named pipe: {path}");

        Ok(wrap_stream(server))
    }

    #[cfg(not(any(unix, windows)))]
    Err("Pipes are not supported on this platform".into())
}

fn wrap_stream<S>(stream: S) -> (LspReader, LspWriter)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + 'static,
{
    use tokio_util::compat::{TokioAsyncReadCompatExt as _, TokioAsyncWriteCompatExt as _};

    let (reader, writer) = tokio::io::split(stream);
    (Box::pin(reader.compat()), Box::pin(writer.compat_write()))
}

#[cfg(unix)]
async fn bind_unix_listener(path: &str) -> TransportResult<tokio::net::UnixListener> {
    use std::io::ErrorKind;
    use std::os::unix::fs::FileTypeExt as _;

    let err = match tokio::net::UnixListener::bind(path) {
        Ok(listener) => return Ok(listener),
        Err(err) => err,
    };

    if err.kind() != ErrorKind::AddrInUse {
        return Err(err.into());
    }

    if !std::fs::symlink_metadata(path)?.file_type().is_socket() {
        return Err(
            format!("Path '{path}' exists and is not a socket. Refusing to overwrite.").into(),
        );
    }

    match tokio::net::UnixStream::connect(path).await {
        Ok(_) => Err(format!("Unix domain socket '{path}' is already in use.").into()),
        Err(err) if err.kind() == ErrorKind::ConnectionRefused => {
            // Remove a stale socket left by a crashed process;
            // EADDRINUSE alone does not tell if it is dead.
            std::fs::remove_file(path)?;
            Ok(tokio::net::UnixListener::bind(path)?)
        }
        Err(err) => Err(err.into()),
    }
}

/// Normalizes a string into a valid Windows Named Pipe path format.
///
/// If the input is a simple name, it prefixes it with `\\.\pipe\`.
/// It also validates that UNC paths contain the required `\pipe\` segment.
///
/// # Errors
///
/// Returns an error if the path contains a drive letter (indicating a file path)
/// or if a UNC path is malformed.
#[cfg(any(windows, test))]
fn normalize_windows_pipe(path: &str) -> TransportResult<String> {
    let full_path = match path {
        local if local.starts_with(r"\\.\pipe\") => local.to_owned(),

        unc if unc.starts_with(r"\\") => {
            let mut components = unc.split('\\').skip(2);
            let _server = components.next();
            let pipe_segment = components.next();

            if pipe_segment == Some("pipe") {
                unc.to_owned()
            } else {
                return Err(format!(
                    "Invalid UNC pipe path: '{unc}'. Missing or misplaced '\\pipe\\'."
                )
                .into());
            }
        }

        file if file.contains(':') => {
            return Err(format!("Named pipes cannot be files (like '{file}').").into());
        }

        suffix => format!(r"\\.\pipe\{suffix}"),
    };

    Ok(full_path)
}

fn create_stdio_transport() -> TransportResult<(LspReader, LspWriter)> {
    // Prefer truly asynchronous piped stdin/stdout without blocking tasks.
    #[cfg(unix)]
    {
        let stdin = async_lsp::stdio::PipeStdin::lock_tokio()
            .map_err(|e| format!("Failed to lock stdin: {e}"))?;
        let stdout = async_lsp::stdio::PipeStdout::lock_tokio()
            .map_err(|e| format!("Failed to lock stdout: {e}"))?;

        eprintln!("Using Stdio");
        tracing::info!("Using Stdio");

        Ok((Box::pin(stdin), Box::pin(stdout)))
    }

    // Fallback to spawn blocking read/write otherwise.
    #[cfg(not(unix))]
    {
        use tokio_util::compat::{TokioAsyncReadCompatExt as _, TokioAsyncWriteCompatExt as _};

        let stdin = tokio::io::stdin();
        let stdout = tokio::io::stdout();

        eprintln!("Using Stdio");
        tracing::info!("Using Stdio");

        Ok((Box::pin(stdin.compat()), Box::pin(stdout.compat_write())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn unix_socket_wont_delete_regular_file() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let path = file.path().to_str().unwrap();

        let cli = Cli {
            pipe: Some(path.to_owned()),
            ..Default::default()
        };

        let result = create_transport(&cli).await;
        assert!(result.is_err());
        assert!(std::path::Path::new(path).exists());
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn unix_socket_replaces_stale_socket() {
        let dir = tempfile::tempdir().unwrap();
        let socket_path = dir.path().join("stale.sock");
        let path = socket_path.to_str().unwrap();

        let old_listener = tokio::net::UnixListener::bind(path).unwrap();
        drop(old_listener);
        assert!(socket_path.exists());

        let _new_listener = bind_unix_listener(path).await.unwrap();
        assert!(socket_path.exists());
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn unix_socket_rejects_active_socket() {
        let dir = tempfile::tempdir().unwrap();
        let socket_path = dir.path().join("active.sock");
        let path = socket_path.to_str().unwrap();

        let _active_listener = tokio::net::UnixListener::bind(path).unwrap();

        let result = bind_unix_listener(path).await;
        assert!(result.is_err());
        assert!(socket_path.exists());
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn unix_socket_removed_after_accept() {
        let dir = tempfile::tempdir().unwrap();
        let socket_path = dir.path().join("cleanup.sock");
        let path = socket_path.to_str().unwrap();

        let cli = Cli {
            pipe: Some(path.to_owned()),
            ..Default::default()
        };

        let client = async {
            while !socket_path.exists() {
                tokio::task::yield_now().await;
            }
            tokio::net::UnixStream::connect(path).await.unwrap()
        };

        let (transport, _stream) = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            futures::future::join(create_transport(&cli), client),
        )
        .await
        .unwrap();
        let (_reader, _writer) = transport.unwrap();

        assert!(!socket_path.exists());
    }

    #[test]
    fn windows_pipe_normalization() {
        assert_eq!(
            normalize_windows_pipe(r"lsp\protols").unwrap(),
            r"\\.\pipe\lsp\protols"
        );
        assert_eq!(
            normalize_windows_pipe(r"\\.\pipe\some\test").unwrap(),
            r"\\.\pipe\some\test"
        );

        assert!(normalize_windows_pipe(r"C:\test.proto").is_err());

        assert!(normalize_windows_pipe(r"\\server\share").is_err());

        assert!(normalize_windows_pipe(r"\\server\share\pipe").is_err());
    }
}
