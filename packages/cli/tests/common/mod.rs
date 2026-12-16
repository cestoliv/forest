//! An isolated world for end-to-end tests: a temp HOME, XDG dirs, git config that
//! cannot read the developer's, and fake `orca`/`gh`/`glab` on PATH that log their argv.

#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::Command;

use tempfile::TempDir;

pub struct World {
    pub dir: TempDir,
}

impl World {
    pub fn new() -> Self {
        let w = Self {
            dir: tempfile::tempdir().expect("tempdir"),
        };
        for d in ["home", "config", "state", "bin", "remotes", "dev"] {
            std::fs::create_dir_all(w.root().join(d)).expect("mkdir");
        }
        w
    }

    pub fn root(&self) -> PathBuf {
        self.dir.path().canonicalize().expect("canonical tempdir")
    }

    pub fn home(&self) -> PathBuf {
        self.root().join("home")
    }

    pub fn dev(&self) -> PathBuf {
        self.root().join("dev")
    }

    pub fn config_file(&self) -> PathBuf {
        self.root().join("config/wt/config.toml")
    }

    pub fn write_config(&self, text: &str) {
        let f = self.config_file();
        std::fs::create_dir_all(f.parent().expect("parent")).expect("mkdir");
        std::fs::write(f, text).expect("write config");
    }

    fn envs(&self) -> Vec<(String, String)> {
        let path = format!(
            "{}:{}",
            self.root().join("bin").display(),
            std::env::var("PATH").unwrap_or_default()
        );
        vec![
            ("HOME".into(), self.home().display().to_string()),
            (
                "XDG_CONFIG_HOME".into(),
                self.root().join("config").display().to_string(),
            ),
            (
                "XDG_STATE_HOME".into(),
                self.root().join("state").display().to_string(),
            ),
            (
                "XDG_DATA_HOME".into(),
                self.root().join("state").display().to_string(),
            ),
            ("PATH".into(), path),
            ("GIT_CONFIG_GLOBAL".into(), "/dev/null".into()),
            ("GIT_CONFIG_NOSYSTEM".into(), "1".into()),
            ("GIT_AUTHOR_NAME".into(), "Test".into()),
            ("GIT_AUTHOR_EMAIL".into(), "test@example.com".into()),
            ("GIT_COMMITTER_NAME".into(), "Test".into()),
            ("GIT_COMMITTER_EMAIL".into(), "test@example.com".into()),
            ("GIT_AUTHOR_DATE".into(), "2026-01-01T00:00:00Z".into()),
            ("GIT_COMMITTER_DATE".into(), "2026-01-01T00:00:00Z".into()),
            ("WT_NO_UPDATE_CHECK".into(), "1".into()),
            ("NO_COLOR".into(), "1".into()),
            ("EDITOR".into(), "true".into()),
        ]
    }

    pub fn wt(&self) -> assert_cmd::Command {
        let mut c = assert_cmd::Command::cargo_bin("wt").expect("wt binary");
        c.env_clear();
        for (k, v) in self.envs() {
            c.env(k, v);
        }
        c.current_dir(self.home());
        c
    }

    pub fn git(&self, cwd: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .args(args)
            .current_dir(cwd)
            .env_clear()
            .envs(self.envs())
            .output()
            .expect("run git");
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    /// A repo under `dev/<name>` with one commit on `main`, pushed to a bare `origin`.
    pub fn repo(&self, name: &str) -> PathBuf {
        let remote = self.root().join("remotes").join(format!("{name}.git"));
        let repo = self.dev().join(name);
        std::fs::create_dir_all(&repo).expect("mkdir repo");
        self.git(
            &self.root(),
            &[
                "init",
                "-q",
                "--bare",
                "-b",
                "main",
                &remote.display().to_string(),
            ],
        );
        self.git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("README.md"), "hello\n").expect("write");
        self.git(&repo, &["add", "."]);
        self.git(&repo, &["commit", "-q", "-m", "init"]);
        self.git(
            &repo,
            &["remote", "add", "origin", &remote.display().to_string()],
        );
        self.git(&repo, &["push", "-q", "-u", "origin", "main"]);
        repo
    }

    /// Commit a file on the current branch of `dir`.
    pub fn commit(&self, dir: &Path, file: &str, msg: &str) {
        std::fs::write(dir.join(file), msg).expect("write");
        self.git(dir, &["add", "."]);
        self.git(dir, &["commit", "-q", "-m", msg]);
    }

    /// A fake tool on PATH. It appends its argv to `<root>/<name>.log`, prints
    /// `stdout` and exits with `code`.
    pub fn fake_tool(&self, name: &str, stdout: &str, code: i32) {
        let log = self.root().join(format!("{name}.log"));
        let script = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\ncat <<'EOF'\n{stdout}\nEOF\nexit {code}\n",
            log.display()
        );
        let p = self.root().join("bin").join(name);
        std::fs::write(&p, script).expect("write fake");
        Command::new("chmod")
            .arg("+x")
            .arg(&p)
            .status()
            .expect("chmod");
    }

    /// A fake tool whose body is a shell `case "$1" in … esac`. Its argv is logged too.
    pub fn fake_script(&self, name: &str, case_body: &str) {
        let log = self.root().join(format!("{name}.log"));
        let script = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\ncase \"$1\" in\n{case_body}\nesac\n",
            log.display()
        );
        let p = self.root().join("bin").join(name);
        std::fs::write(&p, script).expect("write fake");
        Command::new("chmod")
            .arg("+x")
            .arg(&p)
            .status()
            .expect("chmod");
    }

    /// A fake `orca` whose runtime is up and whose every command succeeds.
    pub fn fake_orca(&self) {
        self.fake_script(
            "orca",
            r#"status) echo '{"ok":true,"result":{"runtime":{"reachable":true}}}' ;;
*) echo '{"ok":true,"result":{"terminal":{"handle":"t1"}}}' ;;"#,
        );
    }

    pub fn tool_log(&self, name: &str) -> String {
        std::fs::read_to_string(self.root().join(format!("{name}.log"))).unwrap_or_default()
    }
}
