//! Run an external command and collect its output, with an optional hard timeout.

use std::io::Read;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Output {
    /// `None` when the command could not start, or was killed at the timeout.
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl Output {
    pub fn success(&self) -> bool {
        self.code == Some(0)
    }
}

/// Runs `program args` in `cwd`. A spawn failure (such as a missing binary) is
/// `code: None` with the error in `stderr`, never an `Err`.
///
/// With a timeout the child leads its own process group, and the whole group is
/// killed at expiry. A wrapper script (such as `orca`) execs its real binary as a
/// grandchild that keeps the pipes open, so waiting for the pipes would outlive the
/// bound: the result is returned from the timer instead.
pub fn run(program: &str, args: &[&str], cwd: Option<&Path>, timeout: Option<Duration>) -> Output {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    if timeout.is_some() {
        cmd.process_group(0);
    }
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return Output {
                code: None,
                stdout: String::new(),
                stderr: e.to_string(),
            };
        }
    };

    let out = Arc::new(Mutex::new(Vec::new()));
    let err = Arc::new(Mutex::new(Vec::new()));
    let readers = [
        pump(
            child
                .stdout
                .take()
                .map(|s| Box::new(s) as Box<dyn Read + Send>),
            &out,
        ),
        pump(
            child
                .stderr
                .take()
                .map(|s| Box::new(s) as Box<dyn Read + Send>),
            &err,
        ),
    ];
    let collect = |buf: &Arc<Mutex<Vec<u8>>>| {
        buf.lock()
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .unwrap_or_default()
    };

    let Some(limit) = timeout else {
        let status = child.wait();
        for r in readers.into_iter().flatten() {
            let _ = r.join();
        }
        return Output {
            code: status.ok().and_then(|s| s.code()),
            stdout: collect(&out),
            stderr: collect(&err),
        };
    };

    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                for r in readers.into_iter().flatten() {
                    let _ = r.join();
                }
                return Output {
                    code: status.code(),
                    stdout: collect(&out),
                    stderr: collect(&err),
                };
            }
            Ok(None) if started.elapsed() < limit => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = Command::new("kill")
                    .args(["-KILL", &format!("-{}", child.id())])
                    .stderr(Stdio::null())
                    .status();
                let _ = child.kill();
                let _ = child.try_wait();
                return Output {
                    code: None,
                    stdout: collect(&out),
                    stderr: collect(&err),
                };
            }
        }
    }
}

fn pump(
    src: Option<Box<dyn Read + Send>>,
    buf: &Arc<Mutex<Vec<u8>>>,
) -> Option<std::thread::JoinHandle<()>> {
    let mut src = src?;
    let buf = Arc::clone(buf);
    Some(std::thread::spawn(move || {
        let mut chunk = [0u8; 8192];
        while let Ok(n) = src.read(&mut chunk) {
            if n == 0 {
                break;
            }
            if let Ok(mut b) = buf.lock() {
                b.extend_from_slice(&chunk[..n]);
            }
        }
    }))
}

/// Run a shell command with the terminal attached (setup and teardown commands).
/// Returns the exit code, `None` when it could not start or died from a signal.
pub fn run_shell_inherit(command: &str, cwd: &Path) -> Option<i32> {
    Command::new("sh")
        .arg("-c")
        .arg(command)
        .current_dir(cwd)
        .status()
        .ok()
        .and_then(|s| s.code())
}

/// Run a shell command and capture its output (setup and teardown from the TUI,
/// where an inherited terminal would draw over the screen).
pub fn run_shell_captured(command: &str, cwd: &Path) -> Output {
    run("sh", &["-c", command], Some(cwd), None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collects_stdout_and_code() {
        let o = run("sh", &["-c", "echo hi; echo err >&2; exit 3"], None, None);
        assert_eq!(o.code, Some(3));
        assert_eq!(o.stdout, "hi\n");
        assert_eq!(o.stderr, "err\n");
    }

    #[test]
    fn missing_binary_is_code_none() {
        let o = run("definitely-not-a-binary-xyz", &[], None, None);
        assert_eq!(o.code, None);
        assert_ne!(o.stderr, "");
    }

    #[test]
    fn timeout_kills_the_group_and_returns_in_time() {
        let started = Instant::now();
        // The grandchild keeps the pipe open, as `orca`'s wrapper does.
        let o = run(
            "sh",
            &["-c", "sleep 30 & echo started; wait"],
            None,
            Some(Duration::from_millis(300)),
        );
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_eq!(o.code, None);
    }
}
