//! A plugin that offers language servers, in the folder its `folder` setting names.

use mmte::api::{Command, Host, LanguageServer, Plugin, PluginSpec, Program, Servers, toml};

pub static PLUGIN: PluginSpec = PluginSpec {
    name: "servers",
    new,
    commands: &["TestInstall"],
    servers: Some(servers),
    ..PluginSpec::NONE
};

fn servers(cfg: &toml::Table) -> Result<Servers, String> {
    let folder = cfg.get("folder").and_then(|v| v.as_str()).ok_or("no folder")?;
    let server = |language, command, files| LanguageServer {
        language,
        files,
        command,
        args: &[],
        roots: &["project.test"],
        config: None,
        hint: format!("get {command}"),
    };
    Ok(Servers {
        folders: vec![folder.into()],
        list: vec![
            server("toml", "mmte-test-first", &[]),
            server("toml", "mmte-test-second", &[]),
            server("c", "mmte-test-c", &[]),
            server("cpp", "mmte-test-c", &[]),
            server("svelte", "mmte-test-new", &["*.svelte", "Sveltefile"]),
        ],
    })
}

struct Installer {
    folder: std::path::PathBuf,
    pending: Option<u32>,
}

fn new(cfg: &toml::Table) -> Result<Box<dyn Plugin>, String> {
    let folder = cfg.get("folder").and_then(|v| v.as_str()).ok_or("no folder")?;
    Ok(Box::new(Installer {
        folder: folder.into(),
        pending: None,
    }))
}

impl Plugin for Installer {
    fn command(&mut self, cmd: &Command, h: &mut dyn Host) {
        let source = self.folder.join("replacement");
        let destination = self.folder.join("mmte-test-first");
        let args = if cmd.args == "fail" {
            vec!["/bin/sh".into(), "-c".into(), "exit 17".into()]
        } else {
            vec![
                "/bin/cp".into(),
                source.display().to_string(),
                destination.display().to_string(),
            ]
        };
        let p = Program {
            name: "test install".into(),
            args,
            dir: self.folder.clone(),
            env: Vec::new(),
        };
        self.pending = Some(h.terminal(p).unwrap());
    }

    fn program_finished(&mut self, pid: u32, status: i32, h: &mut dyn Host) {
        // None when its settings changed since, as then this is a new one.
        if self.pending.is_none_or(|p| p == pid) {
            self.pending = None;
            h.message(&format!("installer exit {status}"));
            if status == 0 {
                h.refresh_lsp();
            }
        }
    }
}
