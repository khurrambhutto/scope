mod failure;
mod package_lock;
pub mod trash;

#[cfg(test)]
mod terminal_tests;

use std::time::Duration;

use tokio::io::AsyncReadExt;
use tokio::process::Command;

pub use failure::preferred_line;

use crate::domain::operations::AuthMethod;
use crate::domain::operations::OperationResult;

const MAX_CAPTURE_BYTES: usize = 2 * 1024 * 1024;
const MAX_LOG_BYTES: usize = 1024 * 1024;
const MAX_LINE_BYTES: usize = 16 * 1024;
const MAX_STREAM_LINES: usize = 2_000;

#[derive(Debug, thiserror::Error)]
pub enum SystemError {
    #[error("failed to spawn {program}: {source}")]
    Spawn {
        program: String,
        #[source]
        source: std::io::Error,
    },
    #[error("{program} timed out after {timeout:?}")]
    Timeout { program: String, timeout: Duration },
    #[error("{program} {stream} exceeded the {limit}-byte capture limit")]
    OutputLimit {
        program: String,
        stream: &'static str,
        limit: usize,
    },
    #[error("Could not read {program} {stream}: {source}")]
    Read {
        program: String,
        stream: &'static str,
        #[source]
        source: std::io::Error,
    },
    #[error("{program} failed (exit {exit_code:?}): {stderr}")]
    NonZero {
        program: String,
        exit_code: Option<i32>,
        stderr: String,
    },
}

#[derive(Debug)]
pub struct ProcessOutput {
    pub success: bool,
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

pub async fn capture_output(
    program: &str,
    args: &[&str],
    timeout: Duration,
) -> Result<ProcessOutput, SystemError> {
    capture_output_env(program, args, &[], timeout).await
}

pub async fn capture_output_env(
    program: &str,
    args: &[&str],
    envs: &[(&str, &str)],
    timeout: Duration,
) -> Result<ProcessOutput, SystemError> {
    capture_output_context(program, args, envs, None, timeout).await
}

pub async fn capture_output_context(
    program: &str,
    args: &[&str],
    envs: &[(&str, &str)],
    directory: Option<&std::path::Path>,
    timeout: Duration,
) -> Result<ProcessOutput, SystemError> {
    let mut command = Command::new(program);
    command
        .process_group(0)
        .args(args)
        .envs(envs.iter().copied())
        .kill_on_drop(true)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    if let Some(directory) = directory {
        command
            .current_dir(directory)
            .env("PIP_NO_INPUT", "1")
            .env("GIT_TERMINAL_PROMPT", "0");
    }
    let mut child = command.spawn().map_err(|source| SystemError::Spawn {
        program: program.to_string(),
        source,
    })?;
    let stdout = child.stdout.take().expect("piped stdout is available");
    let stderr = child.stderr.take().expect("piped stderr is available");
    let process_group = child.id();
    let captured = tokio::time::timeout(timeout, async {
        tokio::join!(
            child.wait(),
            read_limited(stdout, program, "stdout", MAX_CAPTURE_BYTES),
            read_limited(stderr, program, "stderr", MAX_CAPTURE_BYTES)
        )
    })
    .await;
    let (status, stdout, stderr) = match captured {
        Ok((status, stdout, stderr)) => (
            status.map_err(|source| SystemError::Spawn {
                program: program.to_string(),
                source,
            })?,
            stdout?,
            stderr?,
        ),
        Err(_) => {
            kill_process_group(process_group).await;
            let _ = child.kill().await;
            let _ = child.wait().await;
            return Err(SystemError::Timeout {
                program: program.to_string(),
                timeout,
            });
        }
    };
    Ok(ProcessOutput {
        success: status.success(),
        exit_code: status.code(),
        stdout,
        stderr,
    })
}

async fn kill_process_group(process_group: Option<u32>) {
    if let Some(pid) = process_group {
        let mut command = Command::new("/bin/kill");
        command
            .args(["-KILL", "--", &format!("-{pid}")])
            .kill_on_drop(true)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        let _ = tokio::time::timeout(Duration::from_secs(1), command.status()).await;
    }
}

async fn read_limited<R>(
    mut reader: R,
    program: &str,
    stream: &'static str,
    limit: usize,
) -> Result<String, SystemError>
where
    R: tokio::io::AsyncRead + Unpin,
{
    let mut kept = Vec::new();
    let mut truncated = false;
    let mut buffer = [0_u8; 8192];
    // Drain even after reaching the cap so the child can finish within its timeout.
    loop {
        let read = reader
            .read(&mut buffer)
            .await
            .map_err(|source| SystemError::Read {
                program: program.to_owned(),
                stream,
                source,
            })?;
        if read == 0 {
            break;
        }
        let remaining = limit.saturating_sub(kept.len());
        kept.extend_from_slice(&buffer[..read.min(remaining)]);
        truncated |= read > remaining;
    }
    if truncated {
        return Err(SystemError::OutputLimit {
            program: program.to_owned(),
            stream,
            limit,
        });
    }
    Ok(String::from_utf8(kept)
        .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned()))
}

pub async fn capture_stdout(
    program: &str,
    args: &[&str],
    timeout: Duration,
) -> Result<String, SystemError> {
    capture_stdout_env(program, args, &[], timeout).await
}

pub async fn capture_stdout_env(
    program: &str,
    args: &[&str],
    envs: &[(&str, &str)],
    timeout: Duration,
) -> Result<String, SystemError> {
    let out = capture_output_env(program, args, envs, timeout).await?;
    if out.success {
        Ok(out.stdout)
    } else {
        Err(SystemError::NonZero {
            program: program.to_string(),
            exit_code: out.exit_code,
            stderr: out.stderr.trim().to_string(),
        })
    }
}

pub fn xdg_base_dir(home: &std::path::Path, variable: &str, fallback: &str) -> std::path::PathBuf {
    std::env::var_os(variable)
        .map(std::path::PathBuf::from)
        .filter(|path| path.is_absolute())
        .unwrap_or_else(|| home.join(fallback))
}

pub fn decode_mount_point(field: &str) -> String {
    field
        .replace("\\040", " ")
        .replace("\\011", "\t")
        .replace("\\012", "\n")
        .replace("\\134", "\\")
}

pub fn which(program: &str) -> bool {
    resolve(program).is_some()
}

pub fn resolve(program: &str) -> Option<std::path::PathBuf> {
    if let Some(home) = std::env::var_os("HOME") {
        let candidate = std::path::Path::new(&home).join(".local/bin").join(program);
        if candidate.is_file() {
            return std::path::absolute(candidate).ok();
        }
        let cargo_bin = std::env::var_os("CARGO_HOME")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::Path::new(&home).join(".cargo"))
            .join("bin")
            .join(program);
        if cargo_bin.is_file() {
            return std::path::absolute(cargo_bin).ok();
        }
        let mise_shim = std::path::Path::new(&home)
            .join(".local/share/mise/shims")
            .join(program);
        if mise_shim.is_file() {
            return std::path::absolute(mise_shim).ok();
        }
    }
    for dir in ["/usr/local/bin", "/usr/bin", "/bin", "/usr/sbin", "/sbin"] {
        let candidate = std::path::Path::new(dir).join(program);
        if candidate.is_file() {
            return std::path::absolute(candidate).ok();
        }
    }
    std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths).find_map(|dir| {
            let candidate = dir.join(program);
            candidate
                .is_file()
                .then(|| std::path::absolute(candidate).ok())
                .flatten()
        })
    })
}

pub const SCAN_TIMEOUT: Duration = Duration::from_secs(30);

pub fn abs(bin: &str) -> String {
    for dir in ["/usr/bin", "/bin", "/usr/local/bin", "/usr/sbin", "/sbin"] {
        let p = format!("{dir}/{bin}");
        if std::path::Path::new(&p).is_file() {
            return p;
        }
    }
    bin.to_string()
}

fn elevated_command(
    program: &str,
    args: &[&str],
    auth: AuthMethod,
) -> (Command, String, Vec<String>) {
    let program_abs = abs(program);
    let mut argv: Vec<String> = Vec::new();
    let display_program = match auth {
        AuthMethod::Pkexec if matches!(program, "dnf5" | "rpm") => {
            argv.push(program_abs.clone());
            format!("pkexec {program_abs}")
        }
        AuthMethod::Pkexec => {
            argv.push("env".into());
            argv.push("DEBIAN_FRONTEND=noninteractive".into());
            argv.push(program_abs.clone());
            format!("pkexec env DEBIAN_FRONTEND=noninteractive {program_abs}")
        }
        AuthMethod::None => program_abs.clone(),
    };
    for a in args {
        argv.push((*a).to_string());
    }

    let cmd = {
        let argv_refs: Vec<&str> = argv.iter().map(String::as_str).collect();
        match auth {
            AuthMethod::Pkexec => {
                let mut c = Command::new("pkexec");
                c.args(&argv_refs);
                c
            }
            AuthMethod::None => {
                let mut c = Command::new(&program_abs);
                c.args(&argv_refs);
                c
            }
        }
    };
    (cmd, display_program, argv)
}

async fn pump<R>(mut reader: R, is_stderr: bool, tx: tokio::sync::mpsc::Sender<(bool, String)>)
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
{
    let mut buf = [0u8; 4096];
    let mut pending: Vec<u8> = Vec::new();
    loop {
        match reader.read(&mut buf).await {
            Ok(0) => break,
            Ok(n) => {
                for &byte in &buf[..n] {
                    if byte == b'\n' || byte == b'\r' {
                        if !pending.is_empty() {
                            let line = String::from_utf8_lossy(&pending).to_string();
                            if tx.send((is_stderr, line)).await.is_err() {
                                return;
                            }
                            pending.clear();
                        }
                    } else if pending.len() < MAX_LINE_BYTES {
                        pending.push(byte);
                    }
                }
            }
            Err(_) => break,
        }
    }
    if !pending.is_empty() {
        let line = String::from_utf8_lossy(&pending).to_string();
        let _ = tx.send((is_stderr, line)).await;
    }
}

/// Consumes a streamed output line before it reaches `on_line`. Returns true
/// when the line was handled (for example, a machine-readable status line).
pub type LineFilter<'a> = &'a (dyn Fn(&str) -> bool + Send + Sync);

pub async fn run_elevated(
    program: &str,
    args: &[&str],
    auth: AuthMethod,
    timeout: Duration,
    on_line: &(dyn Fn(&str) + Send + Sync),
) -> OperationResult {
    run_elevated_filtered(program, args, auth, timeout, on_line, &|_| false).await
}

/// Like [`run_elevated`], but lets `filter` consume lines first. Consumed
/// lines are neither streamed nor logged and do not count against the
/// streamed-line limit.
pub async fn run_elevated_filtered(
    program: &str,
    args: &[&str],
    auth: AuthMethod,
    timeout: Duration,
    on_line: &(dyn Fn(&str) + Send + Sync),
    filter: LineFilter<'_>,
) -> OperationResult {
    let (cmd, display_program, _) = elevated_command(program, args, auth);
    let elevated = matches!(auth, AuthMethod::Pkexec);
    run_command(
        cmd,
        &display_program,
        args,
        timeout,
        on_line,
        filter,
        elevated,
    )
    .await
}

pub async fn run_prepared(
    cmd: Command,
    display_program: &str,
    args: &[&str],
    timeout: Duration,
    on_line: &(dyn Fn(&str) + Send + Sync),
) -> OperationResult {
    run_command(
        cmd,
        display_program,
        args,
        timeout,
        on_line,
        &|_| false,
        false,
    )
    .await
}

/// Runs a command, streaming its output lines. Unprivileged commands are
/// stopped with their process group on timeout. Scope cannot signal an
/// elevated (root) process, so on timeout its output keeps draining in a
/// detached task until it exits: closing the pipes would let APT or dpkg die
/// of SIGPIPE in the middle of unpacking.
async fn run_command(
    mut cmd: Command,
    display_program: &str,
    args: &[&str],
    timeout: Duration,
    on_line: &(dyn Fn(&str) + Send + Sync),
    filter: LineFilter<'_>,
    elevated: bool,
) -> OperationResult {
    cmd.process_group(0);
    cmd.kill_on_drop(!elevated)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());

    let started = std::time::Instant::now();
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return OperationResult {
                cleanup: Vec::new(),
                success: false,
                message: format!("Failed to start command: {e}"),
                logs: format!("spawn error: {e}\n[scope] ran: {display_program} {args:?}"),
                exit_code: None,
                warnings: Vec::new(),
            };
        }
    };
    let process_group = child.id();

    if args.is_empty() {
        on_line(&format!("[scope] Running: {display_program}"));
    } else {
        on_line(&format!(
            "[scope] Running: {display_program} {}",
            args.join(" ")
        ));
    }

    let (tx, mut rx) = tokio::sync::mpsc::channel::<(bool, String)>(512);
    let mut readers = Vec::with_capacity(2);
    if let Some(stdout) = child.stdout.take() {
        let tx = tx.clone();
        readers.push(tokio::spawn(pump(stdout, false, tx)));
    }
    if let Some(stderr) = child.stderr.take() {
        let tx = tx.clone();
        readers.push(tokio::spawn(pump(stderr, true, tx)));
    }
    drop(tx);

    let mut stdout_log = String::new();
    let mut stderr_log = String::new();
    let mut status: Option<std::io::Result<std::process::ExitStatus>> = None;
    let mut readers_done = false;
    let mut streamed_lines = 0_usize;

    let drain = async {
        loop {
            tokio::select! {
                maybe = rx.recv(), if !readers_done => {
                    match maybe {
                        Some((is_stderr, line)) => {
                            if filter(&line) {
                                continue;
                            }
                            if streamed_lines < MAX_STREAM_LINES {
                                on_line(&line);
                                streamed_lines += 1;
                            }
                            let buf = if is_stderr { &mut stderr_log } else { &mut stdout_log };
                            if buf.len() < MAX_LOG_BYTES {
                                let remaining = MAX_LOG_BYTES - buf.len();
                                buf.push_str(&String::from_utf8_lossy(
                                    &line.as_bytes()[..line.len().min(remaining)],
                                ));
                                buf.push('\n');
                            }
                        }
                        None => readers_done = true,
                    }
                }
                res = child.wait(), if status.is_none() => {
                    status = Some(res);
                }
                else => break,
            }
        }
    };

    let timed_out = tokio::time::timeout(timeout, drain).await.is_err();
    let elapsed = started.elapsed();
    let logs_suffix = format!(
        "\n[scope] ran: {} {:?} ({}ms)",
        display_program,
        args,
        elapsed.as_millis()
    );

    if timed_out {
        let message = if elevated {
            keep_draining(rx, child, status.is_some());
            format!(
                "Operation timed out after {timeout:?}. It may still be running; wait for it to finish before trying again."
            )
        } else {
            kill_process_group(process_group).await;
            for reader in readers {
                reader.abort();
            }
            let _ = child.kill().await;
            let _ = child.wait().await;
            format!("Operation timed out after {timeout:?}.")
        };
        return OperationResult {
            cleanup: Vec::new(),
            success: false,
            message,
            logs: format!(
                "timed out after {timeout:?}\n--- stdout ---\n{stdout_log}--- stderr ---\n{stderr_log}{logs_suffix}"
            ),
            exit_code: None,
            warnings: Vec::new(),
        };
    }
    if status.is_none() {
        status = Some(child.wait().await);
    }

    let logs = format!("--- stdout ---\n{stdout_log}--- stderr ---\n{stderr_log}{logs_suffix}");
    match status {
        Some(Ok(out)) => {
            let success = out.success();
            let exit_code = out.code();
            let message = if success {
                "Operation completed successfully.".to_string()
            } else {
                failure::summary(exit_code, &stderr_log, elevated)
            };
            OperationResult {
                cleanup: Vec::new(),
                success,
                message,
                logs,
                exit_code,
                warnings: Vec::new(),
            }
        }
        Some(Err(e)) => OperationResult {
            cleanup: Vec::new(),
            success: false,
            message: format!("Command failed: {e}"),
            logs: format!("wait error: {e}{logs_suffix}"),
            exit_code: None,
            warnings: Vec::new(),
        },
        None => OperationResult {
            cleanup: Vec::new(),
            success: false,
            message: "Command did not run.".into(),
            logs: logs_suffix,
            exit_code: None,
            warnings: Vec::new(),
        },
    }
}

/// Keeps reading a timed-out elevated command's output until EOF and reaps
/// it, without signalling it.
fn keep_draining(
    mut rx: tokio::sync::mpsc::Receiver<(bool, String)>,
    mut child: tokio::process::Child,
    exited: bool,
) {
    tokio::spawn(async move {
        while rx.recv().await.is_some() {}
        if !exited {
            let _ = child.wait().await;
        }
    });
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    #[tokio::test]
    async fn streams_lines_and_captures_logs() {
        let seen = Mutex::new(Vec::new());
        let sink = |line: &str| seen.lock().unwrap().push(line.to_string());

        let out = run_elevated(
            "echo",
            &["hello", "world"],
            AuthMethod::None,
            Duration::from_secs(5),
            &sink,
        )
        .await;

        assert!(out.success, "echo should succeed: {}", out.message);
        assert!(out.logs.contains("hello world"));
        let seen = seen.into_inner().unwrap();
        assert!(
            seen.iter().any(|l| l == "hello world"),
            "streamed lines: {seen:?}"
        );
    }

    #[tokio::test]
    async fn streams_carriage_return_progress() {
        let seen = Mutex::new(Vec::new());
        let sink = |line: &str| seen.lock().unwrap().push(line.to_string());

        let out = run_elevated(
            "printf",
            &["a\\rb\\n"],
            AuthMethod::None,
            Duration::from_secs(5),
            &sink,
        )
        .await;

        assert!(out.success, "printf should succeed: {}", out.message);
        let seen = seen.into_inner().unwrap();
        assert!(seen.iter().any(|l| l == "a"), "streamed lines: {seen:?}");
        assert!(seen.iter().any(|l| l == "b"), "streamed lines: {seen:?}");
    }

    #[tokio::test]
    async fn times_out_long_running_commands() {
        let out = run_elevated(
            "sleep",
            &["5"],
            AuthMethod::None,
            Duration::from_millis(200),
            &|_| {},
        )
        .await;

        assert!(!out.success);
        assert!(
            out.message.contains("timed out"),
            "message: {}",
            out.message
        );
    }

    #[tokio::test]
    async fn capture_stdout_reports_a_nonzero_exit() {
        let err = capture_stdout("false", &[], Duration::from_secs(5))
            .await
            .unwrap_err();
        assert!(matches!(err, SystemError::NonZero { .. }), "got {err}");
    }

    #[tokio::test]
    async fn capture_output_reports_a_spawn_failure() {
        let err = capture_output("scope-no-such-binary", &[], Duration::from_secs(5))
            .await
            .unwrap_err();
        assert!(matches!(err, SystemError::Spawn { .. }), "got {err}");
    }

    #[tokio::test]
    async fn capture_output_reports_a_timeout() {
        let err = capture_output("sleep", &["5"], Duration::from_millis(100))
            .await
            .unwrap_err();
        assert!(matches!(err, SystemError::Timeout { .. }), "got {err}");
    }

    #[tokio::test]
    async fn capture_timeout_includes_output_held_open_after_parent_exit() {
        let directory = tempfile::tempdir().unwrap();
        let marker = directory.path().join("descendant-finished");
        let result = capture_output(
            "sh",
            &[
                "-c",
                "(sleep 0.4; touch \"$1\") & exit 0",
                "scope-test",
                marker.to_str().unwrap(),
            ],
            Duration::from_millis(100),
        )
        .await;
        assert!(
            matches!(result, Err(SystemError::Timeout { .. })),
            "Inherited output pipes must obey the command timeout: {result:?}"
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(
            !marker.exists(),
            "A captured command descendant outlived its timeout"
        );
    }

    #[tokio::test]
    async fn incomplete_output_never_reaches_a_parser_even_on_success() {
        let error = capture_output("seq", &["1", "1000000"], Duration::from_secs(5))
            .await
            .unwrap_err();
        assert!(matches!(
            error,
            SystemError::OutputLimit {
                stream: "stdout",
                ..
            }
        ));
        let error = capture_stdout("sh", &["-c", "seq 1 1000000 >&2"], Duration::from_secs(5))
            .await
            .unwrap_err();
        assert!(matches!(
            error,
            SystemError::OutputLimit {
                stream: "stderr",
                ..
            }
        ));
    }

    #[tokio::test]
    async fn exact_capture_limit_and_literal_marker_are_valid() {
        let bytes = b"[scope] output truncated";
        assert_eq!(
            read_limited(&bytes[..], "test", "stdout", bytes.len())
                .await
                .unwrap()
                .as_bytes(),
            bytes
        );
    }

    #[tokio::test]
    async fn timeout_kills_and_reaps_the_child() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("pid");
        let script = format!("echo $$ > {}; exec sleep 30", pid_file.display());
        let error = capture_output("sh", &["-c", &script], Duration::from_millis(200))
            .await
            .unwrap_err();
        assert!(matches!(error, SystemError::Timeout { .. }));
        let pid = std::fs::read_to_string(pid_file).unwrap();
        let status = std::process::Command::new("kill")
            .args(["-0", pid.trim()])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(!status.success(), "timed-out child {pid} is still alive");
    }
    #[tokio::test]
    async fn prepared_timeout_stops_build_descendants() {
        let directory = tempfile::tempdir().unwrap();
        let marker = directory.path().join("descendant-finished");
        let mut command = Command::new("sh");
        command
            .args(["-c", "(sleep 0.4; touch \"$1\") & wait", "scope-test"])
            .arg(&marker);
        let result =
            run_prepared(command, "fixture", &[], Duration::from_millis(100), &|_| {}).await;
        assert!(!result.success);
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(
            !marker.exists(),
            "A timed-out build descendant kept running"
        );
    }

    #[tokio::test]
    async fn prepared_timeout_stops_descendants_after_parent_exit() {
        let directory = tempfile::tempdir().unwrap();
        let marker = directory.path().join("descendant-finished");
        let mut command = Command::new("sh");
        command
            .args(["-c", "(sleep 0.4; touch \"$1\") & exit 0", "scope-test"])
            .arg(&marker);
        let result =
            run_prepared(command, "fixture", &[], Duration::from_millis(100), &|_| {}).await;
        assert!(!result.success);
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(
            !marker.exists(),
            "A descendant outlived the operation timeout"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn elevated_timeout_keeps_draining_output_until_the_command_exits() {
        let directory = tempfile::tempdir().unwrap();
        let marker = directory.path().join("finished");
        let mut command = Command::new("sh");
        command
            .args(["-c", "sleep 0.3; seq 1 200000; touch \"$1\"", "scope-test"])
            .arg(&marker);
        let result = run_command(
            command,
            "fixture",
            &[],
            Duration::from_millis(100),
            &|_| {},
            &|_| false,
            true,
        )
        .await;
        assert!(!result.success);
        assert!(
            result.message.contains("may still be running"),
            "{}",
            result.message
        );
        for _ in 0..50 {
            if marker.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(
            marker.exists(),
            "A timed-out elevated command must not be stopped or lose its output pipes"
        );
    }

    #[tokio::test]
    async fn filtered_lines_are_neither_streamed_nor_logged() {
        let seen = Mutex::new(Vec::new());
        let consumed = Mutex::new(Vec::new());
        let sink = |line: &str| seen.lock().unwrap().push(line.to_string());
        let filter = |line: &str| {
            let status = line.starts_with("pmstatus:");
            if status {
                consumed.lock().unwrap().push(line.to_string());
            }
            status
        };
        let out = run_elevated_filtered(
            "printf",
            &["pmstatus:demo:10:Installing demo\\nplain\\n"],
            AuthMethod::None,
            Duration::from_secs(5),
            &sink,
            &filter,
        )
        .await;
        assert!(out.success, "{}", out.message);
        assert_eq!(
            consumed.into_inner().unwrap(),
            ["pmstatus:demo:10:Installing demo"]
        );
        let seen = seen.into_inner().unwrap();
        assert!(seen.iter().any(|line| line == "plain"));
        assert!(!seen.iter().any(|line| line.starts_with("pmstatus")));
        assert!(
            out.logs.contains("--- stdout ---\nplain\n--- stderr ---"),
            "{}",
            out.logs
        );
    }

    #[tokio::test]
    async fn unprivileged_failures_summarize_the_preferred_error_line() {
        let out = run_elevated(
            "sh",
            &[
                "-c",
                "echo 'N: notice' >&2; echo 'E: real problem' >&2; exit 100",
            ],
            AuthMethod::None,
            Duration::from_secs(5),
            &|_| {},
        )
        .await;
        assert!(!out.success);
        assert_eq!(
            out.message,
            "Operation failed (exit Some(100)): E: real problem"
        );
    }
}
