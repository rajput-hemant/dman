//! End-to-end tests of the `dman` binary against a daemon that is not running.

use assert_cmd::Command;
use predicates::prelude::*;
use tempfile::TempDir;

/// A config dir whose local profile listens on a port nobody uses.
fn config_dir() -> TempDir {
    let port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let dir = tempfile::tempdir().unwrap();
    let cfg = format!(
        "default_profile = \"local\"\n\
         [profiles.local]\n\
         download_dir = \"/tmp\"\n\
         [profiles.local.daemon]\n\
         kind = \"local\"\n\
         listen = \"127.0.0.1:{port}\"\n\
         secret_ref = \"daemon\"\n"
    );
    std::fs::write(dir.path().join("config.toml"), cfg).unwrap();
    dir
}

fn dman(dir: &TempDir) -> Command {
    let mut cmd = assert_cmd::cargo_bin_cmd!("dman");
    cmd.env("DMAN_CONFIG_DIR", dir.path())
        .env_remove("DMAN_PROFILE")
        .env_remove("RUST_LOG")
        .write_stdin("");
    cmd
}

#[test]
fn help_works() {
    let dir = config_dir();
    dman(&dir)
        .arg("--help")
        .assert()
        .success()
        .stdout(predicate::str::contains("download"));
}

#[test]
fn completions_mention_dman() {
    let dir = config_dir();
    dman(&dir)
        .args(["completions", "bash"])
        .assert()
        .success()
        .stdout(predicate::str::contains("dman"));
}

#[test]
fn unknown_flag_is_usage_error() {
    let dir = config_dir();
    dman(&dir).arg("--bogus").assert().code(2);
}

#[test]
fn list_without_daemon_exits_3() {
    let dir = config_dir();
    dman(&dir)
        .arg("list")
        .assert()
        .code(3)
        .stderr(predicate::str::contains("not running"));
}

#[test]
fn json_errors_go_to_stderr_as_json() {
    let dir = config_dir();
    dman(&dir)
        .args(["--json", "list"])
        .assert()
        .code(3)
        .stderr(predicate::str::contains("\"error\""));
}

#[test]
fn remove_without_yes_is_refused_before_connecting() {
    let dir = config_dir();
    dman(&dir)
        .args(["remove", "1"])
        .assert()
        .code(6)
        .stderr(predicate::str::contains("without --yes"));
}

#[test]
fn remove_delete_files_without_yes_is_refused_when_not_interactive() {
    let dir = config_dir();
    dman(&dir)
        .args(["remove", "--delete-files", "1"])
        .assert()
        .code(6)
        .stderr(predicate::str::contains("without --yes"));
}

#[test]
fn adding_a_video_without_a_terminal_never_prompts() {
    let dir = config_dir();
    // Piped stdin/stdout, no daemon: a plain connection error, no picker prompt.
    dman(&dir)
        .args(["add", "https://www.youtube.com/watch?v=abc"])
        .assert()
        .code(3)
        .stderr(predicate::str::contains("Video [").not())
        .stdout(predicate::str::contains("Video [").not());
    dman(&dir)
        .args(["--json", "add", "--yes", "https://youtu.be/abc"])
        .assert()
        .code(3);
}

#[test]
fn video_prefs_values_are_validated_before_connecting() {
    let dir = config_dir();
    dman(&dir)
        .args(["video", "prefs", "--quality", "4k"])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("invalid quality"));
    dman(&dir)
        .args(["video", "prefs", "--ask", "maybe"])
        .assert()
        .code(2);
    // A valid request reaches the connection step.
    dman(&dir)
        .args(["video", "prefs", "--ask", "false"])
        .assert()
        .code(3);
    dman(&dir).args(["video", "prefs"]).assert().code(3);
}

#[test]
fn daemon_status_exits_3() {
    let dir = config_dir();
    dman(&dir).args(["daemon", "status"]).assert().code(3);
}

#[test]
#[cfg(feature = "web")]
fn serve_stop_without_daemon_and_bad_bind() {
    let dir = config_dir();
    dman(&dir)
        .args(["serve", "--stop"])
        .assert()
        .success()
        .stdout(predicate::str::contains("not running"));
    dman(&dir)
        .args(["serve", "--bind", "not-an-ip"])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("web.bind"));
}

#[test]
fn gen_config_reports_existing() {
    let dir = config_dir();
    dman(&dir)
        .args(["daemon", "gen-config"])
        .assert()
        .success()
        .stdout(predicate::str::contains("already exists"));
}

#[test]
fn rename_and_preview_need_a_daemon_and_arguments() {
    let dir = config_dir();
    dman(&dir).args(["rename", "1"]).assert().code(2);
    dman(&dir).args(["rename", "1", "new.bin"]).assert().code(3);
    dman(&dir)
        .args(["preview", "magnet:?xt=urn:btih:abc", "--timeout", "5"])
        .assert()
        .code(3);
}

#[test]
#[cfg(feature = "search")]
fn search_commands_need_a_daemon_and_arguments() {
    let dir = config_dir();
    dman(&dir).args(["search"]).assert().code(2);
    dman(&dir).args(["search", "ubuntu"]).assert().code(3);
    dman(&dir).args(["search", "--history"]).assert().code(3);
    dman(&dir)
        .args(["search", "x", "--add", "0"])
        .assert()
        .code(2);
    dman(&dir).args(["providers", "list"]).assert().code(3);
    dman(&dir).args(["providers", "enable"]).assert().code(2);
    // An unreadable file is a usage error before any connection is made.
    dman(&dir)
        .args(["providers", "import", "/nonexistent.toml"])
        .assert()
        .code(2);
    dman(&dir).args(["trackers", "status"]).assert().code(3);
}

#[test]
fn cleanup_and_config_reload_need_a_daemon_and_arguments() {
    let dir = config_dir();
    dman(&dir).args(["cleanup", "1", "--yes"]).assert().code(3);
    dman(&dir).args(["config", "reload"]).assert().code(3);
    dman(&dir).args(["cleanup"]).assert().code(2);
    dman(&dir).args(["config"]).assert().failure();
}

#[tokio::test]
async fn update_check_reads_latest_release_and_changes_nothing() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/repos/rajput-hemant/dman/releases/latest"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({ "tag_name": "v99.0.0", "assets": [] })),
        )
        .mount(&server)
        .await;
    let uri = server.uri();
    let out = tokio::task::spawn_blocking(move || {
        let dir = config_dir();
        dman(&dir)
            .env("DMAN_UPDATE_API", uri)
            .args(["update", "--check", "--json"])
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    assert!(out.status.success());
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["latest"], "99.0.0");
    assert_eq!(v["update_available"], true);
}

// ---- completions, help, broken pipe --------------------------------------------------

/// Run the shell completion protocol of bash for `words` (the last one is being completed).
fn complete(dir: &TempDir, words: &[&str]) -> Vec<String> {
    let out = assert_cmd::cargo_bin_cmd!("dman")
        .env("DMAN_CONFIG_DIR", dir.path())
        .env_remove("DMAN_PROFILE")
        .env("COMPLETE", "bash")
        .env("_CLAP_IFS", "\n")
        .env("_CLAP_COMPLETE_INDEX", (words.len() - 1).to_string())
        .arg("--")
        .args(words)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(out.stderr.is_empty(), "completion must be quiet: {out:?}");
    String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect()
}

#[test]
fn static_values_complete() {
    let dir = config_dir();
    let q = complete(&dir, &["dman", "add", "--quality", ""]);
    assert!(
        q.contains(&"1080p".to_owned()) && q.contains(&"audio:mp3".to_owned()),
        "{q:?}"
    );
    let c = complete(&dir, &["dman", "add", "--container", ""]);
    assert_eq!(c, ["mp4", "mkv", "webm"]);
    let s = complete(&dir, &["dman", "list", "--state", ""]);
    assert!(s.contains(&"seeding".to_owned()), "{s:?}");
    let sh = complete(&dir, &["dman", "completions", ""]);
    assert!(
        sh.contains(&"zsh".to_owned()) && sh.contains(&"install".to_owned()),
        "{sh:?}"
    );
}

#[test]
fn profiles_complete_without_a_daemon() {
    let dir = config_dir();
    assert_eq!(complete(&dir, &["dman", "--profile", ""]), ["local"]);
}

#[test]
fn daemon_values_are_empty_when_the_daemon_is_unreachable() {
    let dir = config_dir();
    for words in [
        &["dman", "pause", ""][..],
        &["dman", "get", ""],
        &["dman", "providers", "enable", ""],
        &["dman", "search", "x", "--provider", ""],
    ] {
        let got = complete(&dir, words);
        assert!(
            got.iter().all(|c| c.starts_with('-')),
            "{words:?} -> {got:?}"
        );
    }
    assert!(
        !dir.path().join("secrets.toml").exists(),
        "completion must not write files"
    );
}

fn install_cmd(home: &TempDir, shell: &str, args: &[&str]) -> Command {
    let mut cmd = assert_cmd::cargo_bin_cmd!("dman");
    cmd.env("HOME", home.path())
        .env("SHELL", shell)
        .env_remove("XDG_DATA_HOME")
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("ZDOTDIR")
        .env_remove("DMAN_PROFILE")
        .args(["completions", "install"])
        .args(args);
    cmd
}

#[test]
fn install_writes_file_and_refuses_to_overwrite_without_force() {
    let home = tempfile::tempdir().unwrap();
    let file = home.path().join(".config/fish/completions/dman.fish");
    install_cmd(&home, "/usr/bin/fish", &[])
        .assert()
        .success()
        .stdout(predicate::str::contains("dman.fish"))
        .stdout(predicate::str::contains("nothing to add"));
    assert!(std::fs::read_to_string(&file).unwrap().contains("COMPLETE"));
    install_cmd(&home, "/usr/bin/fish", &[])
        .assert()
        .success()
        .stdout(predicate::str::contains("already up to date"));
    std::fs::write(&file, "mine").unwrap();
    install_cmd(&home, "/usr/bin/fish", &[])
        .assert()
        .failure()
        .stderr(predicate::str::contains("--force"));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "mine");
    install_cmd(&home, "/usr/bin/fish", &["--force"])
        .assert()
        .success();
    assert_ne!(std::fs::read_to_string(&file).unwrap(), "mine");
}

#[test]
fn install_zsh_prints_rc_lines_and_honours_shell_flag() {
    let home = tempfile::tempdir().unwrap();
    install_cmd(&home, "/bin/sh", &["--shell", "zsh"])
        .assert()
        .success()
        .stdout(predicate::str::contains("fpath=(~/.zfunc $fpath)"))
        .stdout(predicate::str::contains("compinit"));
    assert!(home.path().join(".zfunc/_dman").is_file());
    install_cmd(&home, "/bin/tcsh", &[]).assert().code(2);
}

#[test]
fn help_has_examples() {
    let dir = config_dir();
    for (args, needle) in [
        (&["--help"][..], "dman completions install"),
        (&["add", "--help"], "dman add https://example.org/big.iso"),
        (&["search", "--help"], "dman search ubuntu"),
        (&["list", "--help"], "dman list --state"),
        (&["serve", "--help"], "dman serve --base-path"),
        (&["daemon", "start", "--help"], "dman daemon status"),
    ] {
        dman(&dir)
            .args(args)
            .assert()
            .success()
            .stdout(predicate::str::contains("Examples:"))
            .stdout(predicate::str::contains(needle));
    }
}

#[test]
fn typos_suggest_a_close_match() {
    let dir = config_dir();
    dman(&dir).arg("lisst").assert().code(2).stderr(
        predicate::str::contains("similar subcommand").and(predicate::str::contains("list")),
    );
}

/// Links the engines cannot download are refused before connecting, with the
/// same reasons the TUI and the web UI give.
#[test]
fn add_refuses_unsupported_links_up_front() {
    let dir = config_dir();
    for (link, why) in [
        ("htp://example.org/a.iso", "scheme not supported"),
        ("magnet:?dn=nohash", "magnet without xt=urn:btih"),
        ("https://", "incomplete URL"),
    ] {
        dman(&dir)
            .args(["add", link])
            .assert()
            .code(2)
            .stderr(predicate::str::contains(why));
    }
}

/// Error text can quote outside input; escape sequences in it must not reach
/// the terminal.
#[test]
fn error_messages_print_no_control_characters() {
    let dir = config_dir();
    let out = dman(&dir)
        .args(["--profile", "x\u{1b}[2Jy", "list"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8(out.stderr).unwrap();
    assert!(err.contains("unknown profile"), "{err}");
    assert!(!err.contains('\u{1b}'), "{err:?}");
}

#[test]
fn broken_pipe_is_a_normal_exit() {
    let dir = config_dir();
    let mut child = std::process::Command::new(assert_cmd::cargo::cargo_bin("dman"))
        .env("DMAN_CONFIG_DIR", dir.path())
        .args(["completions", "bash"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    // Close our read end at once: the child's writes fail with EPIPE.
    drop(child.stdout.take());
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{:?}", out.status);
    assert!(!String::from_utf8_lossy(&out.stderr).contains("panicked"));
}

#[test]
fn help_lists_the_exit_codes() {
    let dir = config_dir();
    dman(&dir)
        .arg("--help")
        .assert()
        .success()
        .stdout(predicate::str::contains("Exit codes:"))
        .stdout(predicate::str::contains("8    partial failure"))
        .stdout(predicate::str::contains("130  interrupted"));
}

#[test]
fn usage_errors_are_json_with_json_and_exit_2() {
    let dir = config_dir();
    let out = dman(&dir)
        .args(["--json", "add", "--bogus"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stdout.is_empty());
    let err: serde_json::Value =
        serde_json::from_slice(&out.stderr).expect("stderr is one JSON document");
    assert!(
        err["error"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("--bogus")),
        "{err}"
    );
    // Help is not an error: still plain text on stdout.
    dman(&dir)
        .args(["--json", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Usage:"));
}

#[test]
fn exit_codes_of_representative_paths() {
    let dir = config_dir();
    // usage 2, unreachable 3, refused 6, missing secret/unauthorised is covered in connect.rs.
    dman(&dir).args(["add"]).assert().code(2);
    dman(&dir).args(["pause", "--all", "1"]).assert().code(2);
    dman(&dir).args(["pause", "1"]).assert().code(3);
    dman(&dir).args(["stats"]).assert().code(3);
    dman(&dir).args(["purge"]).assert().code(6);
    dman(&dir)
        .args(["--profile", "nope", "stats"])
        .assert()
        .code(2);
    for (args, code) in [(&["--json", "list"][..], 3), (&["--json", "purge"], 6)] {
        let out = dman(&dir).args(args).output().unwrap();
        assert_eq!(out.status.code(), Some(code), "{args:?}");
        assert!(out.stdout.is_empty(), "{args:?}: errors never go to stdout");
        let v: serde_json::Value = serde_json::from_slice(&out.stderr).unwrap();
        assert!(v["error"]["message"].is_string());
    }
}

#[test]
fn prompts_are_never_shown_without_a_terminal() {
    let dir = config_dir();
    for args in [
        &["remove", "1"][..],
        &["remove", "--delete-files", "1"],
        &["purge"],
        &["purge", "3"],
    ] {
        dman(&dir)
            .args(args)
            .write_stdin("y\n")
            .assert()
            .code(6)
            .stderr(predicate::str::contains("[y/N]").not())
            .stderr(predicate::str::contains("without --yes"));
    }
}

#[test]
#[cfg(feature = "search")]
fn ctrl_c_ends_a_blocked_command_with_130() {
    use std::io::Write as _;
    let dir = config_dir();
    // The first exec of the binary from a fresh process can take most of a second on
    // macOS (code-signing checks) before dman's main even runs. Pay that here, so
    // the pause below only has to cover dman's own few milliseconds of startup.
    dman(&dir).arg("--version").assert().success();
    // Reading the provider file from stdin blocks the main thread.
    let mut child = std::process::Command::new(assert_cmd::cargo::cargo_bin("dman"))
        .env("DMAN_CONFIG_DIR", dir.path())
        .args(["providers", "import", "-"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(b"# still typing\n").unwrap();
    std::thread::sleep(std::time::Duration::from_millis(800));
    let pid = child.id().to_string();
    assert!(
        std::process::Command::new("kill")
            .args(["-INT", &pid])
            .status()
            .unwrap()
            .success()
    );
    let start = std::time::Instant::now();
    let status = loop {
        if let Some(s) = child.try_wait().unwrap() {
            break s;
        }
        assert!(start.elapsed().as_secs() < 5, "still blocked after Ctrl-C");
        std::thread::sleep(std::time::Duration::from_millis(50));
    };
    drop(stdin);
    assert_eq!(status.code(), Some(130));
}

#[test]
#[cfg(not(feature = "web"))]
fn serve_explains_a_build_without_the_web_ui() {
    let dir = config_dir();
    dman(&dir)
        .args(["serve"])
        .assert()
        .code(6)
        .stderr(predicate::str::contains("rebuild with --features web"));
}

#[test]
#[cfg(not(feature = "search"))]
fn search_explains_a_build_without_search() {
    let dir = config_dir();
    for args in [
        ["search", "ubuntu"],
        ["providers", "list"],
        ["trackers", "status"],
    ] {
        dman(&dir)
            .args(args)
            .assert()
            .code(6)
            .stderr(predicate::str::contains("rebuild with --features search"));
    }
}

#[test]
fn list_options_are_validated_before_connecting() {
    let dir = config_dir();
    dman(&dir)
        .args(["list", "--sort", "bogus"])
        .assert()
        .code(2);
    dman(&dir)
        .args(["list", "--columns", "id,nope"])
        .assert()
        .code(2);
    dman(&dir)
        .args(["list", "--engine", "bogus"])
        .assert()
        .code(2);
    // Valid options reach the connection attempt.
    dman(&dir)
        .args([
            "list",
            "--sort",
            "speed",
            "--reverse",
            "--name",
            "x",
            "--engine",
            "aria2",
            "--columns",
            "id,name",
            "--limit",
            "3",
        ])
        .assert()
        .code(3);
}

#[test]
fn wait_needs_ids_a_valid_timeout_and_a_daemon() {
    let dir = config_dir();
    dman(&dir).arg("wait").assert().code(2);
    dman(&dir)
        .args(["wait", "1", "--timeout", "soon"])
        .assert()
        .code(2);
    dman(&dir)
        .args(["wait", "1", "--timeout", "0"])
        .assert()
        .code(2);
    dman(&dir)
        .args(["wait", "1", "--timeout", "5m"])
        .assert()
        .code(3);
}

#[test]
fn add_wait_flags_are_checked() {
    let dir = config_dir();
    dman(&dir)
        .args(["add", "http://x.invalid/a", "--timeout", "5s"])
        .assert()
        .code(2);
    dman(&dir)
        .args(["add", "http://x.invalid/a", "--wait", "--paused"])
        .assert()
        .code(2);
    dman(&dir)
        .args(["add", "http://x.invalid/a", "--wait", "--timeout", "5s"])
        .assert()
        .code(3);
}

#[test]
fn get_watch_and_search_no_prompt_reach_the_daemon_check() {
    let dir = config_dir();
    dman(&dir).args(["get", "1", "--watch"]).assert().code(3);
    #[cfg(feature = "search")]
    dman(&dir)
        .args(["search", "ubuntu", "--no-prompt"])
        .assert()
        .code(3);
}

#[test]
fn help_documents_wait_and_the_timeout_code() {
    let dir = config_dir();
    dman(&dir)
        .args(["wait", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Examples:").and(predicate::str::contains("124")));
    dman(&dir)
        .arg("--help")
        .assert()
        .success()
        .stdout(predicate::str::contains("  124  "));
}

#[test]
fn set_needs_ids_and_a_change_and_then_a_daemon() {
    let dir = config_dir();
    dman(&dir).args(["set", "3"]).assert().code(2);
    dman(&dir)
        .args(["set", "--max-download-limit", "1M"])
        .assert()
        .code(2);
    dman(&dir)
        .args(["set", "3", "--select", "0"])
        .assert()
        .code(2);
    dman(&dir)
        .args([
            "set",
            "3",
            "4",
            "--max-download-limit",
            "1MiB",
            "--select",
            "1,3-5",
        ])
        .assert()
        .code(3);
    dman(&dir)
        .args(["set", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Examples:"))
        .stdout(predicate::str::contains("dman set 12 --select 1,3-5"));
}

/// A PATH with no programs at all, so no clipboard or desktop tool is found
/// (and a developer's real desktop settings are never changed by a test).
fn no_tools() -> TempDir {
    tempfile::tempdir().unwrap()
}

#[test]
fn add_clipboard_without_a_clipboard_tool_explains_what_to_install() {
    let dir = config_dir();
    let empty = no_tools();
    let expected = if cfg!(target_os = "macos") {
        "pbpaste"
    } else {
        "xclip"
    };
    dman(&dir)
        .env("PATH", empty.path())
        .args(["add", "--clipboard"])
        .assert()
        .code(6)
        .stderr(predicate::str::contains(expected));
    // Without arguments and without a terminal nothing is offered.
    dman(&dir)
        .env("PATH", empty.path())
        .arg("add")
        .assert()
        .code(2)
        .stderr(predicate::str::contains("--clipboard"));
}

#[test]
fn handle_reads_file_urls_before_connecting() {
    let dir = config_dir();
    dman(&dir)
        .env("DBUS_SESSION_BUS_ADDRESS", "unix:path=/nonexistent")
        .args(["handle", "file:///nonexistent/dir/x.torrent"])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("/nonexistent/dir/x.torrent"));
    dman(&dir).arg("handle").assert().code(2);
}

#[test]
#[cfg(all(unix, not(target_os = "macos")))]
fn integrate_installs_status_and_uninstalls_only_its_file() {
    let dir = config_dir();
    let home = tempfile::tempdir().unwrap();
    let empty = no_tools();
    let run = |args: &[&str]| {
        let mut c = dman(&dir);
        c.env("PATH", empty.path())
            .env("HOME", home.path())
            .env("XDG_DATA_HOME", home.path().join("data"))
            .args(args);
        c
    };
    let file = home.path().join("data/applications/dman-handler.desktop");
    run(&["integrate", "status"])
        .assert()
        .success()
        .stdout(predicate::str::contains("not installed"));
    run(&["integrate", "install"])
        .assert()
        .success()
        .stdout(predicate::str::contains("xdg-mime is not available"));
    let entry = std::fs::read_to_string(&file).unwrap();
    assert!(entry.contains("x-scheme-handler/magnet"), "{entry}");
    assert!(entry.contains(" handle -- %u"), "{entry}");
    let out = run(&["--json", "integrate", "status"]).output().unwrap();
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["installed"], true, "{v}");
    run(&["integrate", "uninstall"])
        .assert()
        .success()
        .stdout(predicate::str::contains("removed"));
    assert!(!file.exists());
    // A file of that name that dman did not write is left alone.
    std::fs::write(&file, "[Desktop Entry]\nName=Mine\n").unwrap();
    run(&["integrate", "uninstall"]).assert().code(6);
    run(&["integrate", "install"]).assert().code(6);
    assert!(file.exists());
}

#[test]
fn new_commands_have_examples() {
    let dir = config_dir();
    for (args, needle) in [
        (&["handle", "--help"][..], "dman handle"),
        (&["integrate", "--help"], "dman integrate install"),
        (&["add", "--help"], "dman add --clipboard"),
    ] {
        dman(&dir)
            .args(args)
            .assert()
            .success()
            .stdout(predicate::str::contains("Examples:"))
            .stdout(predicate::str::contains(needle));
    }
}
