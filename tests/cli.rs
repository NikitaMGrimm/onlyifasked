use std::process::Command;
use tempfile::tempdir;

fn binary() -> Command {
    Command::new(env!("CARGO_BIN_EXE_onlyifasked"))
}

#[test]
fn init_and_offline_check_create_the_mountable_layout() {
    let dir = tempdir().unwrap();
    let init = binary().arg("init").arg(dir.path()).output().unwrap();
    assert!(
        init.status.success(),
        "{}",
        String::from_utf8_lossy(&init.stderr)
    );
    assert!(dir.path().join("data/.gitignore").is_file());
    assert!(dir.path().join("knowledge/faq.md").is_file());
    assert!(dir.path().join("sources").is_dir());
    let check = binary()
        .args(["check", "--offline"])
        .arg(dir.path())
        .output()
        .unwrap();
    assert!(
        check.status.success(),
        "{}",
        String::from_utf8_lossy(&check.stderr)
    );
    let output = String::from_utf8(check.stdout).unwrap();
    assert!(output.contains("discord.guild"));
    assert!(output.contains("FILTER_API_KEY"));
}

#[test]
fn log_is_a_table_by_default_and_help_warns_about_private_replies() {
    let dir = tempdir().unwrap();
    let init = binary().arg("init").arg(dir.path()).output().unwrap();
    assert!(init.status.success());
    let log = binary()
        .args(["log", "--limit", "3"])
        .arg(dir.path())
        .output()
        .unwrap();
    assert!(log.status.success());
    assert!(String::from_utf8(log.stdout).unwrap().contains("OUTCOME"));
    let help = binary().args(["log", "--help"]).output().unwrap();
    assert!(String::from_utf8(help.stdout).unwrap().contains("private"));
}

#[test]
fn run_reports_a_broken_database_before_contacting_discord() {
    let dir = tempdir().unwrap();
    assert!(
        binary()
            .arg("init")
            .arg(dir.path())
            .output()
            .unwrap()
            .status
            .success()
    );
    std::fs::write(
        dir.path().join("data/onlyifasked.db"),
        "damaged private data",
    )
    .unwrap();
    let result = binary()
        .arg("run")
        .arg(dir.path())
        .env_clear()
        .output()
        .unwrap();
    assert!(!result.status.success());
    let text = String::from_utf8(result.stderr).unwrap();
    assert!(text.contains("database"), "{text}");
    assert!(!text.contains("private data") && !text.contains("Reconnecting"));
}
