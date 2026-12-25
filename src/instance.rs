use std::io::{Read as _, Write as _};
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

use futures::channel::mpsc;

const MAX_MESSAGE: u64 = 4096;

pub type Request = Option<PathBuf>;

fn socket_path() -> Option<PathBuf> {
    let runtime = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?);
    runtime
        .is_absolute()
        .then(|| runtime.join("scope-gpui.sock"))
}

pub fn requested_file() -> Option<PathBuf> {
    std::env::args_os()
        .skip(1)
        .find(|arg| !arg.as_bytes().starts_with(b"-"))
        .map(PathBuf::from)
        .and_then(|path| std::path::absolute(path).ok())
}

/// How this launch proceeds: hand the request to a running Scope, or become
/// the instance that receives later launches.
pub enum Startup {
    Forwarded,
    Primary(Option<mpsc::UnboundedReceiver<Request>>),
}

/// Binds the instance socket first, so two launches that start together
/// cannot both become primary: the loser sees the address in use and
/// forwards its request to the winner. A stale socket left by a crash is
/// removed only after nothing answers on it.
pub fn start(request: &Request) -> Startup {
    let Some(socket) = socket_path() else {
        return Startup::Primary(None);
    };
    match UnixListener::bind(&socket) {
        Ok(listener) => return Startup::Primary(Some(serve(listener))),
        Err(error) if error.kind() != std::io::ErrorKind::AddrInUse => {
            return Startup::Primary(None)
        }
        Err(_) => {}
    }
    if forward(&socket, request) {
        return Startup::Forwarded;
    }
    if UnixStream::connect(&socket).is_ok() {
        return Startup::Primary(None);
    }
    let _ = std::fs::remove_file(&socket);
    match UnixListener::bind(&socket) {
        Ok(listener) => Startup::Primary(Some(serve(listener))),
        Err(_) if forward(&socket, request) => Startup::Forwarded,
        Err(_) => Startup::Primary(None),
    }
}

fn forward(socket: &Path, request: &Request) -> bool {
    let Ok(mut stream) = UnixStream::connect(socket) else {
        return false;
    };
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
    let bytes = request
        .as_deref()
        .map(|path| path.as_os_str().as_bytes().to_vec())
        .unwrap_or_default();
    stream.write_all(&bytes).is_ok()
}

fn serve(listener: UnixListener) -> mpsc::UnboundedReceiver<Request> {
    let (tx, rx) = mpsc::unbounded();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            if let Some(request) = read_request(stream) {
                if tx.unbounded_send(request).is_err() {
                    break;
                }
            }
        }
    });
    rx
}

fn read_request(stream: UnixStream) -> Option<Request> {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let mut bytes = Vec::new();
    stream.take(MAX_MESSAGE + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > MAX_MESSAGE {
        return None;
    }
    if bytes.is_empty() {
        return Some(None);
    }
    let path = PathBuf::from(std::ffi::OsString::from_vec(bytes));
    Path::new(&path).is_absolute().then_some(Some(path))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_round_trip_and_relative_paths_are_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("s.sock");
        let listener = UnixListener::bind(&socket).unwrap();

        for (sent, expected) in [
            (
                b"/home/u/Downloads/App.AppImage".to_vec(),
                Some(Some(PathBuf::from("/home/u/Downloads/App.AppImage"))),
            ),
            (Vec::new(), Some(None)),
            (b"relative/App.AppImage".to_vec(), None),
        ] {
            let mut client = UnixStream::connect(&socket).unwrap();
            client.write_all(&sent).unwrap();
            drop(client);
            let (stream, _) = listener.accept().unwrap();
            assert_eq!(read_request(stream), expected);
        }
    }

    #[test]
    fn a_second_launch_forwards_to_the_bound_instance() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("s.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let mut requests = serve(listener);

        assert!(UnixListener::bind(&socket).is_err());
        let path = PathBuf::from("/home/u/Downloads/app.deb");
        assert!(forward(&socket, &Some(path.clone())));
        let received = futures::executor::block_on(futures::StreamExt::next(&mut requests));
        assert_eq!(received, Some(Some(path)));
    }
}
