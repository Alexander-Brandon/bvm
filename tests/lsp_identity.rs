//! Exercise protocol identities through the editor and a real framed server process.
use std::fs;
use std::path::Path;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use mmte::{config::Config, document::Document, editor::Editor};

fn probe(name: &str, file: &str, text: &str, lang: &str, extra: &str, identity: Option<&str>) {
    if !std::process::Command::new("python3")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
    {
        eprintln!("skipping: python3 not found");
        return;
    }
    let dir = std::env::temp_dir().join(format!("mmte-identity-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join(".git")).unwrap();
    let path = dir.join(file);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, text).unwrap();
    let fake = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fake_lsp.py");
    fs::write(
        dir.join("languages.toml"),
        format!(
            "[[language]]\nname={lang:?}\nserver={{command=\"python3\",args=[\"-I\",{:?}]}}\n{extra}\n",
            fake.display().to_string()
        ),
    )
    .unwrap();
    let cfg = Config::load(&dir);
    assert!(cfg.errors.is_empty(), "{:?}", cfg.errors);
    let mut ed = Editor::new(Document::open(&path, None).unwrap());
    let (tx, rx) = mpsc::channel();
    ed.lsp.set_notify(Arc::new(move |m| drop(tx.send(m))));
    ed.lsp.log_dir = Some(dir.join("logs"));
    ed.lsp.trust.grant(&dir.canonicalize().unwrap()).unwrap();
    ed.apply_config(&cfg);
    assert_eq!(ed.language.as_deref(), Some(lang), "grammar preserved for {file}");
    if let Some(identity) = identity {
        let until = Instant::now() + Duration::from_secs(10);
        while !ed.doc.diagnostics.iter().any(|d| d.source.as_deref() == Some("mirror")) {
            assert!(
                Instant::now() < until,
                "timed out opening {file}: {:?}",
                ed.message.as_ref().map(|m| &m.text)
            );
            if let Ok(incoming) = rx.recv_timeout(Duration::from_millis(50)) {
                ed.handle_lsp(incoming);
            }
            ed.lsp_sync();
        }
        let log = fs::read_to_string(dir.join("logs").join(format!("{lang}.log"))).unwrap();
        assert!(
            log.lines().any(|line| line == format!("opened languageId {identity}")),
            "{file}: {log}"
        );
    } else {
        assert!(ed.lsp.running().next().is_none(), "unexpected server for {file}");
        assert!(ed.doc.lsp_encoding.is_none());
    }
    ed.lsp.shutdown_all();
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn grammar_dialect_does_not_control_json_protocol_identity() {
    for (name, file, extra, id) in [
        ("jsonc", "settings.jsonc", "", "jsonc"),
        ("tsconfig", "tsconfig.json", "", "jsonc"),
        ("strict", "strict.json", "", "json"),
        ("vscode", ".vscode/settings.json", "", "jsonc"),
        (
            "override",
            "custom.json",
            "lsp_ids={\"custom.json\"=\"jsonc\"}",
            "jsonc",
        ),
    ] {
        probe(name, file, "{}\n", "json", extra, Some(id));
    }
}

#[test]
fn zsh_requires_explicit_lsp_opt_in() {
    for (name, file, shebang) in [
        ("zsh-extension", "script.zsh", ""),
        ("zsh-dotfile", ".zshrc", ""),
        ("zsh-shebang", "script.sh", "#!/usr/bin/env zsh\n"),
        ("zsh-noextension", "script", "#!/bin/zsh\n"),
    ] {
        probe(name, file, shebang, "bash", "", None);
    }
    probe("bash", "script.sh", "#!/bin/bash\n", "bash", "", Some("shellscript"));
    probe(
        "zsh-optin",
        "script.zsh",
        "#!/bin/zsh\n",
        "bash",
        "lsp_zsh=true",
        Some("shellscript"),
    );
}
